use super::*;
use crate::crypto::token::hash_token;
use crate::models::oauth_state::ImageConsent;
use crate::models::user_api_key::default_credential_epoch;
use crate::services::channel_adapters::x;
use crate::services::credential_record_service::{CredentialRecord, exact_source_filter};
use std::collections::BTreeSet;

pub(super) const PREFIX: &str = "2cc_";

pub(super) fn changed() -> AppError {
    AppError::BadRequest(
        "Image consent could not be verified. Please reconnect the same account.".into(),
    )
}

fn scopes(raw: &str) -> BTreeSet<&str> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(|s| if s == "media.write" { "media" } else { s })
        .collect()
}

fn required(key: &UserApiKey) -> BTreeSet<&str> {
    let mut required = scopes(key.token_scopes.as_deref().unwrap_or_default());
    required.extend(["tweet.read", "users.read", "tweet.write", "media"]);
    required
}

async fn account(provider: &ProviderConfig, token: &str) -> AppResult<String> {
    #[cfg(not(test))]
    let base = x::X_API_BASE;
    #[cfg(test)]
    let base = provider
        .token_url
        .as_deref()
        .and_then(|s| s.strip_suffix("/token"))
        .filter(|s| s.starts_with("http://127.0.0.1:"))
        .ok_or_else(changed)?;
    if provider.slug != "twitter" || token.trim().is_empty() {
        return Err(changed());
    }
    let response = oauth_flow::token_exchange_client()
        .get(format!("{base}{}", x::X_ACCOUNT_PATH))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| changed())?;
    if !response.status().is_success() {
        return Err(changed());
    }
    let body: serde_json::Value = response.json().await.map_err(|_| changed())?;
    if body.get("error").is_some() || body.get("errors").is_some() {
        return Err(changed());
    }
    body["data"]["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_digit()))
        .map(hash_token)
        .ok_or_else(changed)
}

pub(super) async fn prepare(
    keys: &EncryptionKeys,
    provider: &ProviderConfig,
    service_id: &str,
    key: &UserApiKey,
    client_id: &str,
    requested: &mut Option<String>,
) -> AppResult<ImageConsent> {
    let required = required(key);
    if !provider.supports_pkce
        || key.status != "active"
        || key.credential_type != "oauth2"
        || key.id == service_id
        || (key.credential_source.as_deref() == Some("platform")
            && key.user_oauth_client_id_encrypted.is_some())
        || scopes(requested.as_deref().unwrap_or_default()) != required
    {
        return Err(changed());
    }
    *requested = Some(required.into_iter().collect::<Vec<_>>().join(" "));
    let token = CredentialRecord::key(key)
        .text(
            keys,
            "access_token_encrypted",
            key.access_token_encrypted.as_deref().ok_or_else(changed)?,
        )
        .await?;
    Ok(ImageConsent {
        service_id: service_id.to_owned(),
        key_id: key.id.clone(),
        credential_epoch: key.credential_epoch,
        key_updated_ms: key.updated_at.timestamp_millis(),
        client_fingerprint: hash_token(client_id),
        account_fingerprint: account(provider, &token).await?,
    })
}

pub(super) fn key_filter(state: &OAuthState, consent: &ImageConsent) -> bson::Document {
    doc! {
        "_id": &consent.key_id, "user_id": &state.user_id,
        "provider_config_id": &state.provider_config_id,
        "credential_type": "oauth2", "status": "active",
        "connection_id": { "$in": [null, &state.connection_id] },
        "updated_at": bson::DateTime::from_millis(consent.key_updated_ms),
        "$expr": { "$eq": [{"$ifNull": ["$credential_epoch", default_credential_epoch()]}, consent.credential_epoch] },
    }
}

pub(super) async fn load(
    db: &mongodb::Database,
    state: &OAuthState,
    provider: &ProviderConfig,
) -> AppResult<Option<(UserApiKey, bson::Document)>> {
    let Some(consent) = state.image_consent.as_ref() else {
        if state.id.starts_with(PREFIX) {
            return Err(changed());
        }
        return Ok(None);
    };
    if provider.slug != "twitter"
        || !provider.supports_pkce
        || state.code_verifier.is_none()
        || state.flow_kind.as_deref() != Some("cc")
        || state.target_user_id.is_some()
        || state.connection_id.is_none()
        || !state.id.starts_with(PREFIX)
        || chat_attempt_nonce_from_state(&state.id)
            .is_none_or(|n| Some(n) != state.attempt_nonce.as_deref())
    {
        return Err(changed());
    }
    let mut filter = key_filter(state, consent);
    filter.insert("oauth_attempt_nonce", &state.id);
    let raw = db
        .collection::<bson::Document>(USER_API_KEYS)
        .find_one(filter)
        .await?
        .ok_or_else(changed)?;
    let predicate = exact_source_filter(USER_API_KEYS, &raw)?;
    let key = bson::from_document(raw).map_err(|_| changed())?;
    Ok(Some((key, predicate)))
}

pub(super) async fn verify(
    consent: &ImageConsent,
    key: &UserApiKey,
    provider: &ProviderConfig,
    scope: Option<&str>,
    token: &str,
) -> AppResult<()> {
    if scopes(scope.ok_or_else(changed)?) != required(key)
        || account(provider, token).await? != consent.account_fingerprint
    {
        return Err(changed());
    }
    Ok(())
}
