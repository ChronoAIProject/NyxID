use chrono::{Duration, Utc};
use mongodb::bson::{self, doc};
use std::sync::LazyLock;
use zeroize::{Zeroize, Zeroizing};

use crate::crypto::aes::EncryptionKeys;
use crate::errors::{AppError, AppResult};
use crate::models::provider_config::{COLLECTION_NAME as PROVIDER_CONFIGS, ProviderConfig};
use crate::models::user_provider_token::{COLLECTION_NAME, UserProviderToken};
use crate::services::user_credentials_service;

/// A reqwest client that does NOT follow redirects, preventing `client_secret`
/// from being forwarded to redirect targets (SEC-H2).
static TOKEN_EXCHANGE_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .expect("Failed to create token exchange client")
});

/// Get the no-redirect HTTP client for OAuth token exchange operations.
pub fn token_exchange_client() -> &'static reqwest::Client {
    &TOKEN_EXCHANGE_CLIENT
}

/// Public authorization-code clients bind the code exchange with PKCE and
/// use no shared client secret. Confidential clients keep their
/// existing authentication method unless an operator explicitly opts in.
pub fn is_public_oauth_client(provider: &ProviderConfig) -> bool {
    provider.provider_type == "oauth2"
        && super::oauth_client_auth::ClientAuthMethod::parse(&provider.token_endpoint_auth_method)
            .ok()
            == Some(super::oauth_client_auth::ClientAuthMethod::PublicNone)
        && provider.supports_pkce
        && matches!(provider.credential_mode.as_str(), "admin" | "both")
        && provider.client_secret_encrypted.is_none()
}

pub fn validate_client_authentication(
    provider_type: &str,
    method: &str,
    supports_pkce: bool,
    has_secret: bool,
) -> AppResult<()> {
    super::oauth_client_auth::ClientAuthMethod::parse(method)?.validate_configuration(
        provider_type,
        supports_pkce,
        has_secret,
    )
}

/// Validate only the opt-in hosted authorization nonce contract. Legacy URLs
/// and parameter names keep their existing behavior while the flag is off.
pub fn validate_authorization_nonce_config(
    required: bool,
    authorization_url: Option<&str>,
    client_id_param_name: Option<&str>,
) -> AppResult<()> {
    if !required {
        return Ok(());
    }
    if client_id_param_name.is_some_and(|name| name.trim() == "nonce") {
        return Err(AppError::ValidationError(
            "client_id_param_name cannot be nonce when authorization_nonce_required is enabled"
                .to_string(),
        ));
    }
    let url = authorization_url
        .and_then(|value| url::Url::parse(value).ok())
        .ok_or_else(|| {
            AppError::ValidationError(
                "A valid authorization URL is required for authorization_nonce_required"
                    .to_string(),
            )
        })?;
    if url.fragment().is_some() {
        return Err(AppError::ValidationError(
            "authorization_url cannot contain a fragment when authorization_nonce_required is enabled".to_string(),
        ));
    }
    if url.query_pairs().any(|(key, _)| key == "nonce") {
        return Err(AppError::ValidationError(
            "authorization_url cannot contain nonce when authorization_nonce_required is enabled"
                .to_string(),
        ));
    }
    Ok(())
}

/// Validate the opt-in RFC 8707 contract without changing legacy providers.
pub fn validate_oauth_resource_config(
    provider_type: &str,
    slug: &str,
    resource: Option<&str>,
    authorization_url: Option<&str>,
    extra_auth_params: Option<&std::collections::HashMap<String, String>>,
    client_id_param: Option<&str>,
) -> AppResult<()> {
    let Some(resource) = resource else {
        return Ok(());
    };
    let invalid = || {
        AppError::ValidationError("oauth_resource must be an absolute HTTPS resource URL without userinfo or fragment (HTTP loopback is allowed for development)".into())
    };
    if provider_type != "oauth2" {
        return Err(AppError::ValidationError(
            "oauth_resource is only supported for oauth2 providers".into(),
        ));
    }
    super::url_validation::validate_advisory_http_url(
        resource,
        "oauth_resource",
        super::url_validation::MAX_URL_LEN,
    )?;
    let url = url::Url::parse(resource).map_err(|_| invalid())?;
    if resource.is_empty()
        || resource.trim() != resource
        || url.fragment().is_some()
        || (url.scheme() != "https"
            && !(url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))))
    {
        return Err(invalid());
    }
    if slug == super::ifttt_oauth_service::PROVIDER_SLUG
        && resource != nyxid_service_adapters::ifttt_mcp::BASE_URL
    {
        return Err(AppError::ValidationError(
            "IFTTT requires its fixed MCP oauth_resource".into(),
        ));
    }
    let authorization = authorization_url
        .and_then(|value| url::Url::parse(value).ok())
        .ok_or_else(|| {
            AppError::ValidationError(
                "A valid authorization_url is required for oauth_resource".into(),
            )
        })?;
    if authorization.fragment().is_some()
        || authorization
            .query_pairs()
            .any(|(key, _)| key == "resource")
        || extra_auth_params.is_some_and(|params| params.contains_key("resource"))
        || client_id_param.is_some_and(|name| name.trim() == "resource")
    {
        return Err(AppError::ValidationError("oauth_resource conflicts with a static resource parameter, URL fragment or client-ID parameter named resource".into()));
    }
    Ok(())
}

/// IFTTT retains its fixed destination even for legacy rows without metadata.
pub fn effective_oauth_resource(provider: &ProviderConfig) -> Option<&str> {
    if provider.slug == super::ifttt_oauth_service::PROVIDER_SLUG {
        Some(nyxid_service_adapters::ifttt_mcp::BASE_URL)
    } else {
        provider.oauth_resource.as_deref()
    }
}

pub fn expect_json_response(request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    request.header(reqwest::header::ACCEPT, "application/json")
}

pub fn token_request_encoding(provider: &ProviderConfig) -> &str {
    provider
        .token_request_encoding
        .as_deref()
        .unwrap_or_else(|| {
            // Stored rows predating the encoding field must keep their wire format.
            if matches!(provider.slug.as_str(), "lark" | "feishu")
                || provider.token_url.as_deref().is_some_and(|url| {
                    url.contains("/open-apis/authen/v2/oauth/token")
                        && (url.contains("open.larksuite.com") || url.contains("open.feishu.cn"))
                })
            {
                "json"
            } else {
                "form"
            }
        })
}

pub fn encode_oauth_request(
    mut request: reqwest::RequestBuilder,
    provider: &ProviderConfig,
    encoding: &str,
    params: &[(String, String)],
) -> AppResult<reqwest::RequestBuilder> {
    // Writes and model deserialization enforce the public-header contract.
    // Fail closed for in-memory configs too, without propagating a validator's
    // provider-derived result into request errors that callers may log.
    if provider.oauth_request_headers.len() > 20
        || provider.oauth_request_headers.iter().any(|(name, value)| {
            !crate::models::provider_config::is_public_oauth_header(name, value)
        })
    {
        return Err(AppError::ValidationError(
            "Invalid OAuth request headers".to_string(),
        ));
    }
    for (name, value) in &provider.oauth_request_headers {
        request = request.header(name, value);
    }
    match encoding {
        "json" => Ok(request.json(
            &params
                .iter()
                .map(|(key, value)| (key, value))
                .collect::<std::collections::BTreeMap<_, _>>(),
        )),
        "form" => Ok(request.form(&params)),
        _ => Err(AppError::ValidationError(
            "OAuth request encoding must be one of: form, json".to_string(),
        )),
    }
}

pub fn is_stripe_apps(provider: &ProviderConfig) -> bool {
    provider.slug == "stripe"
        && provider.authorization_url.as_deref().is_some_and(|url| {
            reqwest::Url::parse(url).is_ok_and(|url| {
                url.scheme() == "https"
                    && url.host_str() == Some("marketplace.stripe.com")
                    && url.path() == "/oauth/v2/authorize"
            })
        })
}

pub fn token_request(
    provider: &ProviderConfig,
    token_url: &str,
    params: &[(String, String)],
) -> AppResult<reqwest::RequestBuilder> {
    let mut params = Zeroizing::new(params.to_vec());
    if provider.token_endpoint_auth_method == "none" {
        validate_client_authentication(
            &provider.provider_type,
            &provider.token_endpoint_auth_method,
            provider.supports_pkce,
            provider.client_secret_encrypted.is_some(),
        )?;
        params.retain_mut(|(name, value)| {
            if name == "client_secret" {
                value.zeroize();
                false
            } else {
                true
            }
        });
    }
    apply_token_resource(provider, &mut params)?;
    if is_stripe_apps(provider) {
        params.retain_mut(|(name, value)| {
            let keep = !matches!(
                name.as_str(),
                "redirect_uri" | "client_id" | "client_secret" | "code_verifier"
            );
            if !keep {
                name.zeroize();
                value.zeroize();
            }
            keep
        });
    }
    encode_oauth_request(
        expect_json_response(token_exchange_client().post(token_url)),
        provider,
        token_request_encoding(provider),
        &params,
    )
}

/// Stripe Apps authenticates token requests with the developer API key as
/// the Basic username, rather than the OAuth client ID.
pub fn token_basic_auth_credentials<'a>(
    provider: &ProviderConfig,
    client_id: &'a str,
    client_secret: Option<&'a str>,
) -> AppResult<(&'a str, Option<&'a str>)> {
    if is_stripe_apps(provider) {
        let secret = client_secret
            .filter(|secret| !secret.is_empty())
            .ok_or_else(|| {
                AppError::ValidationError(
                    "Stripe OAuth requires the app developer secret API key".into(),
                )
            })?;
        Ok((secret, Some("")))
    } else {
        Ok((client_id, client_secret))
    }
}

/// Stripe Apps documents a one-hour lifetime but omits expires_in in its
/// example responses. Preserve explicit lifetimes from every provider.
pub fn token_expires_in(provider: &ProviderConfig, payload: &serde_json::Value) -> Option<i64> {
    payload["expires_in"]
        .as_i64()
        .or_else(|| is_stripe_apps(provider).then_some(3600))
}

fn apply_token_resource(
    provider: &ProviderConfig,
    params: &mut Vec<(String, String)>,
) -> AppResult<()> {
    validate_oauth_resource_config(
        &provider.provider_type,
        &provider.slug,
        provider.oauth_resource.as_deref(),
        provider.authorization_url.as_deref(),
        provider.extra_auth_params.as_ref(),
        provider.client_id_param_name.as_deref(),
    )?;
    if let Some(resource) = effective_oauth_resource(provider) {
        params.retain(|(name, _)| name != "resource");
        params.push(("resource".into(), resource.into()));
    }
    Ok(())
}

pub fn client_id_param_name(provider: &ProviderConfig) -> &str {
    provider
        .client_id_param_name
        .as_deref()
        .unwrap_or("client_id")
}

pub fn client_id_form_field(provider: &ProviderConfig, client_id: &str) -> (String, String) {
    (
        client_id_param_name(provider).to_string(),
        client_id.to_string(),
    )
}

/// Generate a PKCE code verifier (43-128 characters, URL-safe).
pub fn generate_code_verifier() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, bytes)
}

/// Generate a PKCE S256 code challenge from a verifier.
pub fn generate_code_challenge(verifier: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    let hash = hasher.finalize();
    base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, hash)
}

fn provider_token_refresh_revision_filter(token: &UserProviderToken) -> bson::Document {
    let mut filter = doc! {
        "_id": &token.id,
        "updated_at": bson::DateTime::from_chrono(token.updated_at),
        "status": { "$in": ["active", "expired"] },
        "$expr": {
            "$eq": [
                { "$ifNull": ["$state_version", 0_i64] },
                token.state_version,
            ]
        },
    };
    if let Some(refresh_token) = &token.refresh_token_encrypted {
        filter.insert(
            "refresh_token_encrypted",
            bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: refresh_token.clone(),
            },
        );
    }
    filter
}

/// Refresh an OAuth2 access token using the stored refresh token.
///
/// Uses a dedicated no-redirect HTTP client (SEC-H2) and truncates error
/// bodies before storing (SEC-M5).
pub async fn refresh_oauth_token(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    token: &UserProviderToken,
) -> AppResult<zeroize::Zeroizing<String>> {
    use super::credential_record_service as records;
    let raw = db
        .collection::<bson::Document>(COLLECTION_NAME)
        .find_one(doc! {"_id":&token.id})
        .await?
        .ok_or_else(|| AppError::Conflict("Credential disappeared before refresh".into()))?;
    let stored: UserProviderToken = bson::from_document(raw.clone())
        .map_err(|_| AppError::Internal("Invalid credential storage".into()))?;
    if stored.user_id != token.user_id
        || stored.state_version != token.state_version
        || stored.secret_context_versions != token.secret_context_versions
        || stored.updated_at.timestamp_millis() != token.updated_at.timestamp_millis()
        || stored.refresh_token_encrypted != token.refresh_token_encrypted
    {
        return Err(AppError::Conflict(
            "Credential changed before refresh".into(),
        ));
    }
    let predicate = records::exact_source_filter(COLLECTION_NAME, &raw)?;
    let provider = db
        .collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .find_one(doc! { "_id": &token.provider_config_id })
        .await?
        .ok_or_else(|| AppError::Internal("Provider config not found for refresh".to_string()))?;

    let token_url = provider.token_url.as_ref().ok_or_else(|| {
        AppError::Internal("OAuth provider missing token_url for refresh".to_string())
    })?;

    let resolved = user_credentials_service::resolve_token_oauth_credentials(
        db,
        encryption_keys,
        &provider,
        token.credential_user_id.as_deref(),
    )
    .await?;

    let refresh_token = records::CredentialRecord::token(token)
        .text(
            encryption_keys,
            "refresh_token_encrypted",
            token
                .refresh_token_encrypted
                .as_deref()
                .ok_or_else(|| AppError::Internal("Token missing refresh token".into()))?,
        )
        .await?;

    let method =
        super::oauth_client_auth::ClientAuthMethod::parse(&provider.token_endpoint_auth_method)?;
    if provider.apex_profile.is_some() {
        return Err(super::apex_oauth_service::reconnect());
    }
    let mut params = zeroize::Zeroizing::new(vec![
        ("grant_type".to_string(), "refresh_token".to_string()),
        ("refresh_token".to_string(), refresh_token.to_string()),
    ]);
    method.append(&provider, &resolved, &mut params)?;
    // Legacy refresh preserves its historic form default.
    apply_token_resource(&provider, &mut params)?;
    let request = encode_oauth_request(
        expect_json_response(token_exchange_client().post(token_url)),
        &provider,
        provider.token_request_encoding.as_deref().unwrap_or("form"),
        &params,
    )?;
    let request = method.apply(
        &provider,
        &resolved,
        request,
        super::oauth_client_auth::AuthPurpose::Token,
    )?;
    let lifecycle_owner = super::erasure_admission::credential_owner(db, &token.user_id).await?;
    let attempt = super::personal_erasure_service::issuance::begin(
        db,
        &lifecycle_owner,
        &token.user_id,
        &token.id,
        &provider.id,
    )
    .await?;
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
    super::personal_erasure_service::issuance::observe_body(
        db,
        encryption_keys,
        &attempt,
        &lifecycle_owner,
        &provider,
        &resolved,
        &response_body,
    )
    .await?;

    if !status.is_success() {
        let now = Utc::now();
        let body = response_body.as_str();

        let diagnostic = super::provider_diagnostics::refresh_failure(status, body);

        let update = db
            .collection::<UserProviderToken>(COLLECTION_NAME)
            .update_one(
                provider_token_refresh_revision_filter(token),
                doc! { "$set": {
                    "status": "refresh_failed",
                    "error_message": diagnostic,
                    "updated_at": bson::DateTime::from_chrono(now),
                }},
            )
            .await?;

        if update.modified_count == 0 {
            tracing::info!(
                token_id = %token.id,
                "OAuth refresh failure discarded because the provider-token revision changed"
            );
            return Err(AppError::Conflict(
                "OAuth credential changed while it was being refreshed".to_string(),
            ));
        }

        return Err(AppError::Internal(format!(
            "Token refresh failed with status {status}"
        )));
    }

    let token_data: crate::crypto::secret_json::SecretJson =
        serde_json::from_str(&response_body)
            .map_err(|_| AppError::Internal("Invalid token refresh response".into()))?;
    let token_data = &token_data.0;

    super::personal_erasure_service::issuance::received(
        db,
        encryption_keys,
        &attempt,
        &lifecycle_owner,
        &provider,
        &resolved,
        crate::services::personal_erasure_service::issuance::IssuedTokens {
            access: token_data["access_token"].as_str(),
            refresh: token_data["refresh_token"].as_str(),
        },
    )
    .await?;
    let new_access_token = token_data["access_token"].as_str().ok_or_else(|| {
        AppError::Internal("Missing access_token in refresh response".to_string())
    })?;

    let new_refresh_token = token_data["refresh_token"].as_str();
    let expires_in = token_expires_in(&provider, token_data);
    let now = Utc::now();

    let mut versions = token.secret_context_versions.clone();
    let access_enc = records::encrypt(
        encryption_keys,
        COLLECTION_NAME,
        &token.id,
        &token.user_id,
        "access_token_encrypted",
        new_access_token.as_bytes(),
    )
    .await?;
    records::mark_version(&mut versions, encryption_keys, "access_token_encrypted");

    let mut set_doc = doc! {
        "access_token_encrypted": bson::Binary {
            subtype: bson::spec::BinarySubtype::Generic,
            bytes: access_enc,
        },
        "status": "active",
        "error_message": bson::Bson::Null,
        "last_refreshed_at": bson::DateTime::from_chrono(now),
        "updated_at": bson::DateTime::from_chrono(now),
    };

    if let Some(exp) = expires_in {
        let new_expires = now + Duration::seconds(exp);
        set_doc.insert("expires_at", bson::DateTime::from_chrono(new_expires));
    }

    if let Some(rt) = new_refresh_token {
        let rt_enc = records::encrypt(
            encryption_keys,
            COLLECTION_NAME,
            &token.id,
            &token.user_id,
            "refresh_token_encrypted",
            rt.as_bytes(),
        )
        .await?;
        records::mark_version(&mut versions, encryption_keys, "refresh_token_encrypted");
        set_doc.insert(
            "refresh_token_encrypted",
            bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: rt_enc,
            },
        );
    }

    set_doc.insert(
        records::VERSIONS,
        bson::to_bson(&versions)
            .map_err(|_| AppError::Internal("Invalid credential version map".into()))?,
    );
    let mut tx = db.client().start_session().await?;
    tx.start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .write_concern(mongodb::options::WriteConcern::majority())
        .await?;
    let result: AppResult<()> = async {
        super::erasure_admission::fence_credential_target_in_session(
            db,
            &token.user_id,
            &lifecycle_owner,
            &mut tx,
        )
        .await?;
        let update = db
            .collection::<UserProviderToken>(COLLECTION_NAME)
            .update_one(predicate, doc! {"$set":set_doc})
            .session(&mut tx)
            .await?;
        if update.matched_count != 1 {
            return Err(AppError::Conflict(
                "OAuth credential changed while it was being refreshed".into(),
            ));
        }
        super::personal_erasure_service::issuance::installed_in_session(
            db,
            &attempt,
            crate::services::personal_erasure_service::issuance::InstallationTarget {
                owner: &token.user_id,
                provider: &token.provider_config_id,
                collection: COLLECTION_NAME,
                record_id: &token.id,
            },
            super::personal_erasure_service::issuance::installation_tokens(
                Some(new_access_token),
                new_refresh_token,
            )?,
            &mut tx,
        )
        .await?;
        Ok(())
    }
    .await;
    super::org_membership_authority::finish(tx, result).await?;
    super::personal_erasure_service::issuance::settled(db, &attempt, true).await?;

    tracing::info!(
        user_id = %token.user_id,
        provider_id = %token.provider_config_id,
        "OAuth token refreshed"
    );

    Ok(zeroize::Zeroizing::new(new_access_token.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_oauth_requires_explicit_pkce_and_no_secret() {
        assert!(validate_client_authentication("oauth2", "none", true, false).is_ok());
        for (kind, pkce, secret) in [
            ("oauth2", false, false),
            ("oauth2", true, true),
            ("device_code", true, false),
        ] {
            assert!(validate_client_authentication(kind, "none", pkce, secret).is_err());
        }
        assert!(
            validate_client_authentication("oauth2", "client_secret_basic", false, true).is_ok()
        );
    }

    #[test]
    fn public_oauth_token_requests_omit_secret_and_authentication_header() {
        let mut provider = test_provider();
        provider.supports_pkce = true;
        provider.token_endpoint_auth_method = "none".into();
        for grant in ["authorization_code", "refresh_token"] {
            let params = vec![
                ("grant_type".into(), grant.into()),
                ("client_id".into(), "public-client".into()),
                ("code_verifier".into(), "one-time-verifier".into()),
                ("client_secret".into(), "must-not-be-sent".into()),
            ];
            let request = token_request(&provider, "https://example.com/token", &params)
                .unwrap()
                .build()
                .unwrap();
            assert!(
                !request
                    .headers()
                    .contains_key(reqwest::header::AUTHORIZATION)
            );
            let body = std::str::from_utf8(request.body().unwrap().as_bytes().unwrap()).unwrap();
            let fields: std::collections::HashMap<_, _> =
                url::form_urlencoded::parse(body.as_bytes())
                    .into_owned()
                    .collect();
            assert_eq!(fields.get("client_id").unwrap(), "public-client");
            assert!(!fields.contains_key("client_secret"));
            assert_eq!(fields.get("code_verifier").unwrap(), "one-time-verifier");
        }
    }

    fn test_provider() -> ProviderConfig {
        ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: "provider-id".to_string(),
            slug: "provider".to_string(),
            name: "Provider".to_string(),
            description: None,
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://example.com/oauth/authorize".to_string()),
            token_url: Some("https://example.com/oauth/token".to_string()),
            revocation_url: None,
            revocation: None,
            default_scopes: None,
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: false,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: None,
            is_active: true,
            credential_mode: "admin".to_string(),
            token_endpoint_auth_method: "client_secret_post".to_string(),
            token_request_encoding: None,
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: true,
            extra_auth_params: None,
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: None,
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "test".to_string(),
            revocation_seed_version: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn stripe_token_request_uses_developer_key_and_only_grant_parameters() {
        let mut provider = test_provider();
        provider.slug = "stripe".into();
        provider.authorization_url =
            Some("https://marketplace.stripe.com/oauth/v2/authorize".into());
        provider.token_endpoint_auth_method = "client_secret_basic".into();
        let params = zeroize::Zeroizing::new(vec![
            ("grant_type".into(), "authorization_code".into()),
            ("code".into(), "ac_fixture".into()),
            ("redirect_uri".into(), "https://nyx.example/callback".into()),
            ("client_id".into(), "ca_fixture".into()),
            ("client_secret".into(), "sk_fixture".into()),
        ]);
        for grant in ["authorization_code", "refresh_token"] {
            let mut params = params.clone();
            params[0].1 = grant.into();
            if grant == "refresh_token" {
                params[1] = ("refresh_token".into(), "rt_fixture".into());
            }
            let (username, password) =
                token_basic_auth_credentials(&provider, "ca_fixture", Some("sk_fixture")).unwrap();
            let request =
                token_request(&provider, "https://api.stripe.com/v1/oauth/token", &params)
                    .unwrap()
                    .basic_auth(username, password)
                    .build()
                    .unwrap();
            use base64::Engine;
            assert_eq!(
                request.headers()[reqwest::header::AUTHORIZATION],
                format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode("sk_fixture:")
                )
            );
            let body = String::from_utf8_lossy(request.body().unwrap().as_bytes().unwrap());
            assert!(body.contains(grant));
            assert!(!body.contains("client_id"));
            assert!(!body.contains("client_secret"));
            assert!(!body.contains("redirect_uri"));
        }
        assert!(token_basic_auth_credentials(&provider, "ca_fixture", None).is_err());
    }

    #[test]
    fn stripe_expiry_defaults_to_one_hour_and_respects_explicit_expiry() {
        let mut provider = test_provider();
        assert_eq!(token_expires_in(&provider, &serde_json::json!({})), None);
        provider.slug = "stripe".into();
        provider.authorization_url =
            Some("https://marketplace.stripe.com/oauth/v2/authorize".into());
        assert_eq!(
            token_expires_in(&provider, &serde_json::json!({})),
            Some(3600)
        );
        assert_eq!(
            token_expires_in(&provider, &serde_json::json!({"expires_in": 1800})),
            Some(1800)
        );
    }

    #[test]
    fn existing_stripe_connect_preserves_generic_oauth_contract() {
        let mut provider = test_provider();
        provider.slug = "stripe".into();
        provider.authorization_url = Some("https://connect.stripe.com/oauth/authorize".into());
        assert!(!is_stripe_apps(&provider));
        let params = zeroize::Zeroizing::new(vec![
            ("redirect_uri".into(), "https://nyx.example/callback".into()),
            ("client_id".into(), "client".into()),
            ("code_verifier".into(), "verifier".into()),
        ]);
        let (username, password) =
            token_basic_auth_credentials(&provider, "client", Some("secret")).unwrap();
        let request = token_request(&provider, "https://example.com/token", &params)
            .unwrap()
            .basic_auth(username, password)
            .build()
            .unwrap();
        assert_eq!(
            request.headers()[reqwest::header::AUTHORIZATION],
            "Basic Y2xpZW50OnNlY3JldA=="
        );
        let body = String::from_utf8_lossy(request.body().unwrap().as_bytes().unwrap());
        for field in ["redirect_uri", "client_id", "code_verifier"] {
            assert!(body.contains(field));
        }
        assert_eq!(token_expires_in(&provider, &serde_json::json!({})), None);
        assert_eq!(
            token_expires_in(&provider, &serde_json::json!({"expires_in": 1800})),
            Some(1800)
        );
    }

    #[test]
    fn basic_auth_for_other_providers_preserves_client_credentials() {
        let provider = test_provider();
        let (username, password) =
            token_basic_auth_credentials(&provider, "client", Some("secret")).unwrap();
        let request = reqwest::Client::new()
            .post("https://example.com")
            .basic_auth(username, password)
            .build()
            .unwrap();
        assert_eq!(
            request.headers()[reqwest::header::AUTHORIZATION],
            "Basic Y2xpZW50OnNlY3JldA=="
        );
    }

    #[test]
    fn oauth_resource_uri_and_cross_field_validation() {
        let validate = |kind, slug, resource, authorize, extra, client_param| {
            validate_oauth_resource_config(
                kind,
                slug,
                Some(resource),
                Some(authorize),
                extra,
                client_param,
            )
        };
        for resource in [
            "https://aspire-mcp.aspireapp.com/mcp",
            "http://127.0.0.1:1234/mcp",
            "http://localhost/mcp",
            "http://[::1]/mcp",
        ] {
            assert!(
                validate(
                    "oauth2",
                    "aspire",
                    resource,
                    "https://example.com/auth?prompt=consent",
                    None,
                    None
                )
                .is_ok()
            );
        }
        for resource in [
            "relative",
            "http://example.com/mcp",
            "https://example.com/#",
            "https://user:pass@example.com",
            "https://metadata.google.internal",
            "https://169.254.169.254",
            " https://example.com",
        ] {
            assert!(
                validate(
                    "oauth2",
                    "aspire",
                    resource,
                    "https://example.com/auth",
                    None,
                    None
                )
                .is_err(),
                "{resource}"
            );
        }
        assert!(
            validate(
                "api_key",
                "aspire",
                "https://example.com",
                "https://example.com/auth",
                None,
                None
            )
            .is_err()
        );
        assert!(
            validate(
                "oauth2",
                "aspire",
                "https://example.com",
                "https://example.com/auth?resource=other",
                None,
                None
            )
            .is_err()
        );
        assert!(
            validate(
                "oauth2",
                "aspire",
                "https://example.com",
                "https://example.com/auth",
                None,
                Some("resource")
            )
            .is_err()
        );
        let extra = std::collections::HashMap::from([("resource".into(), "other".into())]);
        assert!(
            validate(
                "oauth2",
                "aspire",
                "https://example.com",
                "https://example.com/auth",
                Some(&extra),
                None
            )
            .is_err()
        );
        assert!(
            validate(
                "oauth2",
                "ifttt-mcp",
                "https://other.example",
                "https://ifttt.com/oauth/authorize",
                None,
                None
            )
            .is_err()
        );
        assert!(
            validate_oauth_resource_config(
                "oauth2",
                "ifttt-mcp",
                None,
                Some("https://ifttt.com/oauth/authorize"),
                Some(&extra),
                None
            )
            .is_ok()
        );
    }

    #[test]
    fn oauth_resource_token_grants_encoding_public_and_revocation() {
        let mut provider = test_provider();
        provider.oauth_resource = Some("https://aspire-mcp.aspireapp.com/mcp".into());
        for auth in ["none", "client_secret_post", "client_secret_basic"] {
            provider.token_endpoint_auth_method = auth.into();
            provider.supports_pkce = auth == "none";
            for encoding in ["form", "json"] {
                provider.token_request_encoding = Some(encoding.into());
                for grant in ["authorization_code", "refresh_token"] {
                    let request = token_request(
                        &provider,
                        "https://example.com/token",
                        &[
                            ("grant_type".into(), grant.into()),
                            ("resource".into(), "https://wrong.example".into()),
                            ("client_id".into(), "fixture".into()),
                            ("client_secret".into(), "fixture".into()),
                        ],
                    )
                    .unwrap()
                    .build()
                    .unwrap();
                    let bytes = request.body().unwrap().as_bytes().unwrap();
                    let fields: std::collections::HashMap<String, String> = if encoding == "json" {
                        serde_json::from_slice(bytes).unwrap()
                    } else {
                        url::form_urlencoded::parse(bytes).into_owned().collect()
                    };
                    assert_eq!(
                        fields["resource"],
                        provider.oauth_resource.as_deref().unwrap()
                    );
                    assert_eq!(fields["grant_type"], grant);
                    if auth == "none" {
                        assert!(!fields.contains_key("client_secret"));
                    }
                }
                let revoke = encode_oauth_request(
                    reqwest::Client::new().post("https://example.com/revoke"),
                    &provider,
                    encoding,
                    &[("token".into(), "fixture".into())],
                )
                .unwrap()
                .build()
                .unwrap();
                assert!(
                    !String::from_utf8_lossy(revoke.body().unwrap().as_bytes().unwrap())
                        .contains("resource")
                );
            }
        }
        provider.oauth_resource = Some("https://example.com/#fragment".into());
        assert!(token_request(&provider, "https://example.com/token", &[]).is_err());
    }

    #[test]
    fn oauth_resource_legacy_bson_roundtrip_and_xero_default() {
        let mut provider = test_provider();
        provider.slug = "xero".into();
        let mut document = bson::to_document(&provider).unwrap();
        document.remove("oauth_resource");
        let mut restored: ProviderConfig = bson::from_document(document).unwrap();
        assert!(restored.oauth_resource.is_none());
        assert!(effective_oauth_resource(&restored).is_none());
        restored.oauth_resource = Some("https://example.com/mcp".into());
        let roundtrip: ProviderConfig =
            bson::from_document(bson::to_document(&restored).unwrap()).unwrap();
        assert_eq!(roundtrip.oauth_resource, restored.oauth_resource);
        assert_eq!(
            super::super::scope_catalog::platform_scope_allowlist("aspire").unwrap(),
            &["openid", "profile", "email", "offline_access"]
        );
    }

    #[test]
    fn ifttt_resource_is_pinned_for_tokens_but_not_revocation() {
        let mut provider = test_provider();
        provider.slug = "ifttt-mcp".into();
        for encoding in ["form", "json"] {
            provider.token_request_encoding = Some(encoding.into());
            let request = token_request(
                &provider,
                "https://ifttt.com/oauth/token",
                &[
                    ("grant_type".into(), "authorization_code".into()),
                    ("resource".into(), "https://wrong.example".into()),
                ],
            )
            .unwrap()
            .build()
            .unwrap();
            let bytes = request.body().unwrap().as_bytes().unwrap();
            let fields: std::collections::HashMap<String, String> = if encoding == "json" {
                serde_json::from_slice(bytes).unwrap()
            } else {
                url::form_urlencoded::parse(bytes).into_owned().collect()
            };
            assert_eq!(
                fields["resource"],
                nyxid_service_adapters::ifttt_mcp::BASE_URL
            );
            let revoke = encode_oauth_request(
                reqwest::Client::new().post("https://ifttt.com/oauth/revoke"),
                &provider,
                encoding,
                &[("token".into(), "fixture".into())],
            )
            .unwrap()
            .build()
            .unwrap();
            assert!(
                !String::from_utf8_lossy(revoke.body().unwrap().as_bytes().unwrap())
                    .contains("resource")
            );
        }
    }

    #[test]
    fn token_exchange_client_requests_json_responses() {
        let request =
            expect_json_response(token_exchange_client().post("https://example.com/oauth/token"))
                .build()
                .expect("request should build");

        assert_eq!(
            request
                .headers()
                .get(reqwest::header::ACCEPT)
                .expect("accept header should be set"),
            "application/json"
        );
    }

    #[test]
    fn explicit_encoding_overrides_legacy_provider_detection() {
        let mut provider = test_provider();
        provider.slug = "lark".into();
        assert_eq!(token_request_encoding(&provider), "json");
        provider.token_request_encoding = Some("form".into());
        assert_eq!(token_request_encoding(&provider), "form");
        provider.slug = "custom-json-provider".into();
        provider.token_request_encoding = Some("json".into());
        assert_eq!(token_request_encoding(&provider), "json");
        provider.token_request_encoding = Some("unsupported".into());
        assert!(token_request(&provider, "https://example.com/token", &[]).is_err());
    }

    #[test]
    fn invalid_request_options_fail_with_fixed_errors() {
        for (name, value) in [
            ("X-API-Key", "credential-sentinel"),
            ("Notion-Version", "credential-sentinel"),
        ] {
            let mut provider = test_provider();
            provider
                .oauth_request_headers
                .insert(name.into(), value.into());
            let error = token_request(&provider, "https://example.com/token", &[]).unwrap_err();
            let AppError::ValidationError(message) = &error else {
                panic!("expected validation failure");
            };
            assert_eq!(message, "Invalid OAuth request headers");
            assert!(!format!("{error:?}").contains(value));
        }
        let mut provider = test_provider();
        provider.token_request_encoding = Some("credential-sentinel".into());
        let error = token_request(&provider, "https://example.com/token", &[]).unwrap_err();
        let AppError::ValidationError(message) = &error else {
            panic!("expected validation failure");
        };
        assert_eq!(message, "OAuth request encoding must be one of: form, json");
        assert!(!format!("{error:?}").contains("credential-sentinel"));
    }

    #[test]
    fn client_id_form_field_defaults_to_client_id() {
        let provider = test_provider();
        assert_eq!(
            client_id_form_field(&provider, "client-123"),
            ("client_id".to_string(), "client-123".to_string())
        );
    }

    #[test]
    fn client_id_form_field_uses_provider_override() {
        let mut provider = test_provider();
        provider.client_id_param_name = Some("client_key".to_string());

        assert_eq!(
            client_id_form_field(&provider, "client-123"),
            ("client_key".to_string(), "client-123".to_string())
        );
    }

    /// Verify that when a provider rotates the refresh token (like Lark),
    /// the new refresh_token is parsed from the response JSON.
    #[test]
    fn refresh_response_with_rotated_refresh_token_is_parsed() {
        let response_json: serde_json::Value = serde_json::json!({
            "access_token": "new-access-token",
            "refresh_token": "rotated-refresh-token",
            "expires_in": 3600,
            "token_type": "bearer"
        });

        let new_access = response_json["access_token"].as_str();
        let new_refresh = response_json["refresh_token"].as_str();
        let expires_in = response_json["expires_in"].as_i64();

        assert_eq!(new_access, Some("new-access-token"));
        assert_eq!(
            new_refresh,
            Some("rotated-refresh-token"),
            "Rotated refresh_token must be captured from response"
        );
        assert_eq!(expires_in, Some(3600));
    }

    /// Verify that when a provider does NOT rotate the refresh token,
    /// the field is absent (None) and only the access token is updated.
    #[test]
    fn refresh_response_without_refresh_token_returns_none() {
        let response_json: serde_json::Value = serde_json::json!({
            "access_token": "new-access-token",
            "expires_in": 3600,
            "token_type": "bearer"
        });

        let new_access = response_json["access_token"].as_str();
        let new_refresh = response_json["refresh_token"].as_str();

        assert_eq!(new_access, Some("new-access-token"));
        assert!(
            new_refresh.is_none(),
            "Should be None when provider does not rotate refresh tokens"
        );
    }
}
