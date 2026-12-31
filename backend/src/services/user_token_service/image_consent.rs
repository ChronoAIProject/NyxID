use super::*;
use crate::crypto::token::hash_token;
use crate::models::oauth_state::ImageConsent;
use crate::models::user_api_key::default_credential_epoch;
use crate::services::channel_adapters::x;
use crate::services::credential_record_service::{CredentialRecord, exact_source_filter};
use crate::services::scope_catalog::{canonical_scope, granted_scopes};
use std::collections::BTreeSet;

pub(super) const PREFIX: &str = "2cc_";

pub(super) fn changed() -> AppError {
    AppError::BadRequest(
        "Image consent could not be verified. Please reconnect the same account.".into(),
    )
}

fn required(key: &UserApiKey) -> AppResult<BTreeSet<&str>> {
    let mut grants = granted_scopes("twitter", key.token_scopes.as_deref().unwrap_or_default());
    if !["tweet.read", "users.read", "tweet.write"]
        .iter()
        .all(|s| grants.contains(s))
    {
        return Err(AppError::BadRequest(
            "Text permissions are missing or unknown. Use the regular reconnect option first."
                .into(),
        ));
    }
    if !grants.insert(canonical_scope("twitter", "media")) {
        return Err(changed());
    }
    Ok(grants)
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

async fn refresh(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    key: &UserApiKey,
    app: &user_credentials_service::ResolvedOAuthCredentials,
) -> AppResult<UserApiKey> {
    let refresh = key.refresh_token_encrypted.as_deref().ok_or_else(changed)?;
    // A legacy refresh token can be shared. Rotate under the provider lease
    // in that case, but copy the result only to this connection.
    if key.connection_id.is_none()
        && let Some(token) = db
            .collection::<UserProviderToken>(COLLECTION_NAME)
            .find_one(
                doc! {"user_id":&key.user_id, "provider_config_id":&key.provider_config_id,
                "connection_id":null, "token_type":"oauth2", "status":{"$in":["active","expired"]}},
            )
            .await?
        && let Some(shared) = token.refresh_token_encrypted.as_deref()
        && CredentialRecord::token(&token)
            .text(keys, "refresh_token_encrypted", shared)
            .await?
            == CredentialRecord::key(key)
                .text(keys, "refresh_token_encrypted", refresh)
                .await?
    {
        if token.credential_user_id != app.credential_user_id {
            return Err(changed());
        }
        refresh_provider_token_with_runtime(
            db,
            keys,
            &token,
            coordination_service::cluster_lease_runtime(),
            true,
        )
        .await?;
        let current = load_provider_token(db, &token.id).await?;
        if current.state_version != token.state_version
            || current.status != "active"
            || current.token_type != "oauth2"
            || current.connection_id.is_some()
            || current.user_id != key.user_id
            || current.provider_config_id != token.provider_config_id
            || current.credential_user_id != token.credential_user_id
            || current
                .expires_at
                .is_some_and(|expiry| expiry <= Utc::now())
        {
            return Err(changed());
        }
        let mut set =
            crate::services::user_api_key_service::rebound_provider_fields(keys, &current, key)
                .await?;
        set.insert(
            "expires_at",
            current.expires_at.map(bson::DateTime::from_chrono),
        );
        set.insert("updated_at", bson::DateTime::now());
        return crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
            .find_one_and_update(
                doc! {
                    "_id": &key.id, "user_id": &key.user_id, "provider_config_id": &key.provider_config_id,
                    "connection_id": null, "status": "active", "credential_type": "oauth2",
                    "updated_at": bson::DateTime::from_chrono(key.updated_at),
                    "$expr": { "$eq": [{"$ifNull": ["$credential_epoch", default_credential_epoch()]}, key.credential_epoch] },
                },
                doc! {"$set": set},
            )
            .routine_refresh()
            .return_document(ReturnDocument::After)
            .await?
            .ok_or_else(changed);
    }
    if app.credential_user_id.is_some() && key.user_oauth_client_id_encrypted.is_none() {
        return Err(changed());
    }
    refresh_user_api_key_in_place(db, keys, key, None).await
}

pub(super) async fn prepare(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    provider: &ProviderConfig,
    service_id: &str,
    key: &UserApiKey,
    app: &user_credentials_service::ResolvedOAuthCredentials,
    requested: &mut Option<String>,
) -> AppResult<ImageConsent> {
    let mut expected = required(key)?;
    if !provider.supports_pkce
        || key.status != "active"
        || key.credential_type != "oauth2"
        || key.id == service_id
        || (key.credential_source.as_deref() == Some("platform")
            && key.user_oauth_client_id_encrypted.is_some())
        || granted_scopes("twitter", requested.as_deref().unwrap_or_default()) != expected
    {
        return Err(changed());
    }
    let renewed;
    let key = if key.expires_at.is_some_and(|expiry| expiry <= Utc::now()) {
        renewed = refresh(db, keys, key, app).await?;
        if renewed.user_id != key.user_id
            || renewed.provider_config_id != key.provider_config_id
            || renewed.credential_epoch != key.credential_epoch
            || renewed.connection_id != key.connection_id
            || renewed.status != "active"
            || renewed.credential_type != "oauth2"
            || renewed
                .expires_at
                .is_some_and(|expiry| expiry <= Utc::now())
            || required(&renewed)? != expected
        {
            return Err(changed());
        }
        &renewed
    } else {
        key
    };
    expected.remove(canonical_scope("twitter", "media"));
    expected.insert("media");
    *requested = Some(expected.into_iter().collect::<Vec<_>>().join(" "));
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
        client_fingerprint: hash_token(&app.client_id),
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
    if granted_scopes("twitter", scope.ok_or_else(changed)?) != required(key)?
        || account(provider, token).await? != consent.account_fingerprint
    {
        return Err(changed());
    }
    Ok(())
}
