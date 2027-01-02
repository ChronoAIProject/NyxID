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

fn reconnect() -> AppError {
    AppError::BadRequest(
        "The shared connection has expired. Choose Reconnect first, then allow images.".into(),
    )
}

async fn refresh(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    key: &UserApiKey,
    app: &user_credentials_service::ResolvedOAuthCredentials,
) -> AppResult<UserApiKey> {
    if key.connection_id.is_none()
        && let Some(token) = db
            .collection::<UserProviderToken>(COLLECTION_NAME)
            .find_one(doc! {
                "user_id": &key.user_id, "provider_config_id": &key.provider_config_id,
                "connection_id": null, "token_type": "oauth2",
            })
            .await?
    {
        let expired = token.status == "expired"
            || token.expires_at.is_some_and(|expiry| expiry <= Utc::now());
        if !matches!(token.status.as_str(), "active" | "expired")
            || (expired && token.refresh_token_encrypted.is_none())
        {
            transition_legacy_keys_from_stored_token_state(db, &token, None).await?;
            return Err(reconnect());
        }
        if token.credential_user_id != app.credential_user_id {
            return Err(changed());
        }
        // Delegation can rotate the shared token without updating the key copies.
        match refresh_provider_token_with_runtime(
            db,
            keys,
            &token,
            coordination_service::cluster_lease_runtime(),
            true,
        )
        .await
        {
            Err(AppError::ProviderConnection {
                reason: ProviderConnectionFailure::Ended,
                ..
            }) => {
                // As in the proxy, every older copy of an ended grant shows Reconnect.
                transition_legacy_keys_from_stored_token_state(db, &token, None).await?;
                return Err(reconnect());
            }
            other => other?,
        };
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
        crate::services::user_api_key_service::sync_refreshed_provider_token_to_api_keys(
            db,
            keys,
            &key.user_id,
            &token.provider_config_id,
        )
        .await?;
        return load_user_api_key(db, &key.id).await;
    }
    if key.refresh_token_encrypted.is_none()
        || (app.credential_user_id.is_some() && key.user_oauth_client_id_encrypted.is_none())
    {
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
) -> AppResult<Option<(UserApiKey, bson::Document, bool)>> {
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
    let mut raw = db
        .collection::<bson::Document>(USER_API_KEYS)
        .aggregate([
            doc! {"$match": filter},
            doc! {"$lookup": {
                "from": COLLECTION_NAME,
                "localField": "connection_id",
                "foreignField": "connection_id",
                "pipeline": [
                    {"$match": {
                        "user_id": &state.user_id,
                        "provider_config_id": &state.provider_config_id,
                        "connection_id": null, "token_type": "oauth2",
                    }},
                    {"$limit": 1},
                    {"$project": {"_id": 1}},
                ],
                "as": "shared",
            }},
        ])
        .await?
        .try_next()
        .await?
        .ok_or_else(changed)?;
    let Some(bson::Bson::Array(shared)) = raw.remove("shared") else {
        return Err(changed());
    };
    let predicate = exact_source_filter(USER_API_KEYS, &raw)?;
    let key = bson::from_document(raw).map_err(|_| changed())?;
    Ok(Some((key, predicate, !shared.is_empty())))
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
