//! Managed APEX application identity and narrowly admitted prototype resources.
use crate::{
    crypto::aes::EncryptionKeys,
    errors::{AppError, AppResult},
    models::{
        provider_config::{ApexEnvironment, ApexProfile, COLLECTION_NAME, ProviderConfig},
        user_api_key::{OAuthIssuingApp, UserApiKey},
    },
};
use chrono::Utc;
use mongodb::{
    Database,
    bson::{self, doc},
};
use p256::{
    SecretKey,
    pkcs8::{EncodePrivateKey, LineEnding},
};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

pub(crate) const API_KEY_HEADER: &str = "x-apex-apikey";
fn invalid() -> AppError {
    AppError::ValidationError("Invalid managed APEX application configuration".into())
}
pub(crate) fn reconnect() -> AppError {
    AppError::CredentialUnavailable(
        "APEX authorization is unavailable or expired; reconnect this connection".into(),
    )
}

/// The generic signed-auth config owns the sole application-bundle revision.
pub(crate) fn revision(provider: &ProviderConfig) -> i64 {
    provider.client_assertion.as_ref().map_or(0, |c| c.revision)
}

#[derive(Debug, serde::Serialize)]
pub struct ApexSetup {
    environment: crate::models::provider_config::ApexEnvironment,
    current_kid: Option<String>,
    published_kids: Vec<String>,
    jwks_published: bool,
    client_id_present: bool,
    app_api_key_present: bool,
    audience_set: bool,
    resource_count: usize,
    oauth_ready: bool,
    resource_dispatch_state: &'static str,
    sandbox_get_count: usize,
}
pub(crate) fn setup(provider: &ProviderConfig) -> Option<ApexSetup> {
    let profile = provider.apex_profile.as_ref()?;
    let assertion = provider.client_assertion.as_ref();
    let published = provider.is_active
        && provider.client_signing_key_encrypted.is_some()
        && assertion.is_some_and(|c| !c.public_jwks.is_empty());
    Some(ApexSetup {
        environment: profile.environment.clone(),
        current_kid: assertion
            .filter(|c| !c.signing_kid.is_empty())
            .map(|c| c.signing_kid.clone()),
        published_kids: assertion
            .into_iter()
            .flat_map(|c| &c.public_jwks)
            .filter_map(|j| j["kid"].as_str().map(str::to_owned))
            .collect(),
        jwks_published: published,
        client_id_present: provider.client_id_encrypted.is_some(),
        app_api_key_present: provider.apex_api_key_encrypted.is_some(),
        audience_set: assertion.is_some_and(|c| c.audience.is_some()),
        resource_count: profile.resources.len(),
        oauth_ready: provider.is_active
            && provider.authorization_url.is_some()
            && provider.token_url.is_some()
            && super::user_credentials_service::provider_has_admin_oauth_credentials(provider),
        resource_dispatch_state: if profile.environment == ApexEnvironment::Production {
            "production_closed"
        } else if !provider.is_active {
            "disabled"
        } else {
            "sandbox_allowlist"
        },
        sandbox_get_count: if profile.environment == ApexEnvironment::Sandbox {
            profile
                .resources
                .iter()
                .map(|r| r.sandbox_get_paths.len())
                .sum()
        } else {
            0
        },
    })
}

pub(crate) fn validate_profile(profile: &ApexProfile) -> AppResult<()> {
    if profile.revocation_supported {
        return Err(AppError::ValidationError(
            "Remote APEX revocation is unsupported in this prototype".into(),
        ));
    }
    if profile.resource_origin.as_deref().is_some_and(|value| {
        !super::client_assertion_service::https_url(value)
            || url::Url::parse(value).is_ok_and(|url| url.path() != "/" || url.query().is_some())
    }) || !profile.resources.is_empty() && profile.resource_origin.is_none()
        || profile
            .token_lifetime_secs
            .is_some_and(|s| !(1..=86400).contains(&s))
        || profile.resources.len() > 16
    {
        return Err(invalid());
    }
    let mut catalog_ids = std::collections::HashSet::new();
    for resource in &profile.resources {
        if !catalog_ids.insert(&resource.catalog_service_id)
            || resource.sandbox_get_paths.len() > 32
            || resource.allowed_scopes.len() > 64
        {
            return Err(invalid());
        }
        for path in &resource.sandbox_get_paths {
            if !path.starts_with('/')
                || path.contains(['?', '#', '%', '\\', '{', '}'])
                || path.contains("//")
                || path.split('/').any(|s| s == "." || s == "..")
                || path.len() > 1024
            {
                return Err(invalid());
            }
        }
        if resource
            .default_scopes
            .iter()
            .any(|s| !resource.allowed_scopes.contains(s))
        {
            return Err(invalid());
        }
        if resource
            .allowed_scopes
            .iter()
            .any(|s| s.is_empty() || s.len() > 256 || s.chars().any(char::is_whitespace))
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(crate) fn issuing_app(
    provider: &ProviderConfig,
    client_id: &str,
) -> AppResult<Option<OAuthIssuingApp>> {
    Ok(provider
        .apex_profile
        .as_ref()
        .map(|profile| OAuthIssuingApp {
            configuration_revision: revision(provider),
            catalog_service_id: None,
            provider_config_id: provider.id.clone(),
            client_fingerprint: hex::encode(Sha256::digest(
                [
                    b"nyxid:apex:issuing-client:v1\0".as_slice(),
                    client_id.as_bytes(),
                ]
                .concat(),
            )),
            environment: profile.environment.clone(),
        }))
}

pub(crate) fn validate_method(provider: &ProviderConfig) -> AppResult<()> {
    if let Some(profile) = &provider.apex_profile {
        if provider.provider_type != "oauth2"
            || provider.credential_mode != "admin"
            || !provider.supports_pkce
            || !provider.supports_oauth_scopes
            || provider
                .token_request_encoding
                .as_deref()
                .is_some_and(|encoding| encoding != "form")
            || provider.token_endpoint_auth_method != "private_key_jwt"
            || provider.requires_gateway_url
            || provider.client_secret_encrypted.is_some()
            || provider.client_id_param_name.is_some()
        {
            return Err(invalid());
        }
        for value in [&provider.authorization_url, &provider.token_url]
            .into_iter()
            .flatten()
        {
            if !super::client_assertion_service::https_url(value) {
                return Err(invalid());
            }
        }
        let assertion = provider.client_assertion.as_ref().ok_or_else(invalid)?;
        super::client_assertion_service::validate(assertion)?;
        validate_profile(profile)?;
    } else if provider.token_endpoint_auth_method == "private_key_jwt"
        || provider.client_assertion.is_some()
    {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) async fn configure_update(
    db: &Database,
    keys: &EncryptionKeys,
    existing: &ProviderConfig,
    updates: &super::provider_service::ProviderUpdateInput,
    set: &mut bson::Document,
    unset: &mut bson::Document,
) -> AppResult<()> {
    if updates.token_endpoint_auth_method.as_deref() == Some("private_key_jwt")
        && existing.apex_profile.is_none()
        && updates.apex_profile.is_none()
    {
        return Err(invalid());
    }
    if existing.apex_profile.is_some() && updates.clear_client_credentials == Some(true) {
        return Err(AppError::ValidationError("Disable the managed APEX provider to remove access; shared credential clearing is unsupported".into()));
    }
    if updates.client_signing_key_pem.is_some() != updates.expected_signing_kid.is_some() {
        return Err(invalid());
    }
    let has_update = updates.client_assertion.is_some()
        || updates.client_signing_key_pem.is_some()
        || updates.apex_profile.is_some()
        || updates.apex_api_key.is_some()
        || updates.rotate_apex_signing_key == Some(true)
        || updates.retire_apex_previous_keys == Some(true);
    let auth_edit = updates.client_id.is_some()
        || updates.client_secret.is_some()
        || updates
            .credential_mode
            .as_ref()
            .is_some_and(|v| v != &existing.credential_mode)
        || updates
            .token_endpoint_auth_method
            .as_ref()
            .is_some_and(|v| v != &existing.token_endpoint_auth_method)
        || updates
            .supports_pkce
            .is_some_and(|v| v != existing.supports_pkce)
        || updates
            .authorization_url
            .as_ref()
            .is_some_and(|v| Some(v) != existing.authorization_url.as_ref())
        || updates
            .token_url
            .as_ref()
            .is_some_and(|v| Some(v) != existing.token_url.as_ref())
        || updates.revocation.is_some()
        || updates.revocation_url.is_some()
        || updates
            .default_scopes
            .as_ref()
            .is_some_and(|v| Some(v) != existing.default_scopes.as_ref())
        || updates
            .extra_auth_params
            .as_ref()
            .is_some_and(|v| Some(v) != existing.extra_auth_params.as_ref())
        || updates
            .oauth_request_headers
            .as_ref()
            .is_some_and(|v| v != &existing.oauth_request_headers)
        || updates
            .token_request_encoding
            .as_ref()
            .is_some_and(|v| Some(v) != existing.token_request_encoding.as_ref())
        || updates
            .authorization_nonce_required
            .is_some_and(|v| v != existing.authorization_nonce_required)
        || updates
            .client_id_param_name
            .as_ref()
            .is_some_and(|v| Some(v) != existing.client_id_param_name.as_ref())
        || updates
            .hosted_callback_url
            .as_ref()
            .is_some_and(|v| Some(v) != existing.hosted_callback_url.as_ref())
        || updates
            .supports_oauth_scopes
            .is_some_and(|v| v != existing.supports_oauth_scopes)
        || updates.clear_client_credentials == Some(true);
    if !has_update && (!auth_edit || existing.apex_profile.is_none()) {
        return Ok(());
    }
    if !keys.contextual_record_writes() {
        return Err(AppError::ValidationError(
            "Managed APEX requires contextual encrypted record writes".into(),
        ));
    }
    let mut next = existing.clone();
    next.credential_mode = updates
        .credential_mode
        .clone()
        .unwrap_or(next.credential_mode);
    next.token_endpoint_auth_method = updates
        .token_endpoint_auth_method
        .clone()
        .unwrap_or(next.token_endpoint_auth_method);
    if let Some(url) = &updates.authorization_url {
        next.authorization_url = Some(url.clone());
    }
    if let Some(url) = &updates.token_url {
        next.token_url = Some(url.clone());
    }
    next.supports_pkce = updates.supports_pkce.unwrap_or(next.supports_pkce);
    next.supports_oauth_scopes = updates
        .supports_oauth_scopes
        .unwrap_or(next.supports_oauth_scopes);
    if let Some(name) = &updates.client_id_param_name {
        next.client_id_param_name = (!name.trim().is_empty()).then(|| name.trim().to_owned());
    }
    if updates.client_secret.is_some() {
        next.client_secret_encrypted = Some(vec![1]);
    }
    if let Some(encoding) = &updates.token_request_encoding {
        next.token_request_encoding = Some(encoding.clone());
    }

    let profile = updates
        .apex_profile
        .clone()
        .or_else(|| existing.apex_profile.clone())
        .ok_or_else(invalid)?;
    let mut assertion = updates
        .client_assertion
        .clone()
        .or_else(|| existing.client_assertion.clone())
        .unwrap_or_else(|| crate::models::provider_config::ClientAssertionConfig {
            lifetime_secs: 120,
            ..Default::default()
        });
    // Clients cannot author publication metadata or the one auth-bundle revision.
    assertion.public_jwks = existing
        .client_assertion
        .as_ref()
        .map(|c| c.public_jwks.clone())
        .unwrap_or_default();
    assertion.signing_kid = existing
        .client_assertion
        .as_ref()
        .map(|c| c.signing_kid.clone())
        .unwrap_or_default();
    assertion.revision = revision(existing);
    next.apex_profile = Some(profile.clone());
    next.client_assertion = Some(assertion.clone());
    validate_method(&next)?;
    for resource in &profile.resources {
        let catalog = db
            .collection::<crate::models::downstream_service::DownstreamService>(
                crate::models::downstream_service::COLLECTION_NAME,
            )
            .find_one(
                doc! {"_id": &resource.catalog_service_id, "provider_config_id": &existing.id},
            )
            .await?
            .ok_or_else(invalid)?;
        validate_catalog(&next, &catalog)?;
    }
    let mut key_changed = false;
    let private = if let Some(pem) = &updates.client_signing_key_pem {
        let key = super::client_assertion_service::import(
            pem,
            updates
                .expected_signing_kid
                .as_deref()
                .ok_or_else(invalid)?,
        )?;
        let jwk = super::client_assertion_service::public_jwk(&key);
        let same = existing.client_signing_key_encrypted.is_some()
            && jwk["kid"].as_str() == Some(&assertion.signing_kid);
        if same {
            None
        } else {
            if existing.client_signing_key_encrypted.is_some()
                && updates.rotate_apex_signing_key != Some(true)
            {
                return Err(AppError::ValidationError(
                    "A different signing key requires explicit rotation".into(),
                ));
            }
            Some(key)
        }
    } else if updates.rotate_apex_signing_key == Some(true) {
        Some(SecretKey::random(
            &mut p256::elliptic_curve::rand_core::OsRng,
        ))
    } else {
        None
    };
    if let Some(private) = private {
        let jwk = super::client_assertion_service::public_jwk(&private);
        let pem = private
            .to_pkcs8_pem(LineEnding::LF)
            .map_err(|_| invalid())?;
        let enc = super::credential_record_service::encrypt(
            keys,
            COLLECTION_NAME,
            &existing.id,
            super::credential_record_service::PLATFORM_OWNER,
            "client_signing_key_encrypted",
            pem.as_bytes(),
        )
        .await?;
        set.insert(
            "client_signing_key_encrypted",
            bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: enc,
            },
        );
        super::credential_record_service::mark_classic_update(
            set,
            unset,
            keys,
            "client_signing_key_encrypted",
        );
        assertion.signing_kid = jwk["kid"].as_str().ok_or_else(invalid)?.to_owned();
        assertion.public_jwks.retain(|old| old["kid"] != jwk["kid"]);
        assertion.public_jwks.push(jwk);
        key_changed = true;
    }
    if updates.retire_apex_previous_keys == Some(true) {
        assertion
            .public_jwks
            .retain(|j| j["kid"].as_str() == Some(&assertion.signing_kid));
    }
    super::client_assertion_service::validate(&assertion)?;
    let changed = auth_edit
        || updates.apex_api_key.is_some()
        || key_changed
        || existing.apex_profile.as_ref() != Some(&profile)
        || existing.client_assertion.as_ref() != Some(&assertion);
    if changed {
        assertion.revision = revision(existing).checked_add(1).ok_or_else(invalid)?;
    }
    set.insert(
        "client_assertion",
        bson::to_bson(&assertion).map_err(|_| invalid())?,
    );
    if let Some(api_key) = &updates.apex_api_key {
        if api_key.trim().is_empty()
            || api_key.len() > 8192
            || reqwest::header::HeaderValue::from_str(api_key).is_err()
        {
            return Err(invalid());
        }
        let enc = super::credential_record_service::encrypt(
            keys,
            COLLECTION_NAME,
            &existing.id,
            super::credential_record_service::PLATFORM_OWNER,
            "apex_api_key_encrypted",
            api_key.as_bytes(),
        )
        .await?;
        set.insert(
            "apex_api_key_encrypted",
            bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: enc,
            },
        );
        super::credential_record_service::mark_classic_update(
            set,
            unset,
            keys,
            "apex_api_key_encrypted",
        );
    }
    set.insert(
        "apex_profile",
        bson::to_bson(&profile).map_err(|_| invalid())?,
    );
    Ok(())
}

pub(crate) fn validate_catalog(
    provider: &ProviderConfig,
    catalog: &crate::models::downstream_service::DownstreamService,
) -> AppResult<()> {
    let Some(profile) = &provider.apex_profile else {
        return Ok(());
    };
    let url = url::Url::parse(&catalog.base_url).map_err(|_| invalid())?;
    let origin = profile
        .resource_origin
        .as_deref()
        .map(url::Url::parse)
        .transpose()
        .map_err(|_| invalid())?;
    if origin.is_none() && !profile.resources.is_empty() {
        return Err(invalid());
    }
    if catalog.auth_method != "bearer"
        || !catalog.auth_key_name.eq_ignore_ascii_case("authorization")
        || catalog.service_type != "http"
        || catalog.forward_access_token
        || catalog.inject_delegation_token
        || catalog.identity_propagation_mode != "none"
        || catalog.token_exchange_config.is_some()
        || !catalog.ws_frame_injections.is_empty()
        || catalog.auth_scheme.is_some()
        || catalog.inference.is_some()
        || catalog.proxy_operation_policy.is_none()
    {
        return Err(invalid());
    }
    if catalog.provider_config_id.as_deref() != Some(&provider.id)
        || origin
            .as_ref()
            .is_some_and(|origin| url.origin() != origin.origin())
        || catalog.platform_key.is_some()
        || !catalog.credential_encrypted.is_empty()
        || !catalog.destination_targets.is_empty()
        || catalog
            .default_request_headers
            .as_ref()
            .is_some_and(|headers| {
                headers
                    .iter()
                    .any(|h| h.name.eq_ignore_ascii_case(API_KEY_HEADER))
            })
    {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) async fn validate_token(
    db: &Database,
    keys: Option<&EncryptionKeys>,
    provider: &ProviderConfig,
    key: &UserApiKey,
) -> AppResult<()> {
    let Some(profile) = &provider.apex_profile else {
        if key
            .oauth_app_observation
            .as_ref()
            .and_then(|o| o.issuing_app.as_ref())
            .is_some()
        {
            return Err(reconnect());
        }
        return Ok(());
    };
    if !provider.is_active {
        return Err(reconnect());
    }
    validate_method(provider)?;
    if key.connection_id.is_none()
        || key.credential_type != "oauth2"
        || key.credential_source.as_deref() != Some("platform")
        || key.user_oauth_client_id_encrypted.is_some()
    {
        return Err(reconnect());
    }
    let observed = key
        .oauth_app_observation
        .as_ref()
        .filter(|o| o.source == "platform" && o.credential_epoch == key.credential_epoch)
        .and_then(|o| o.issuing_app.as_ref())
        .ok_or_else(reconnect)?;
    if observed.provider_config_id != provider.id || observed.environment != profile.environment {
        return Err(reconnect());
    }
    if let Some(keys) = keys {
        let id = provider
            .client_id_encrypted
            .as_deref()
            .ok_or_else(reconnect)?;
        let client_id = super::credential_record_service::CredentialRecord::provider(provider)
            .text(keys, "client_id_encrypted", id)
            .await?;
        let mut expected = issuing_app(provider, &client_id)?.ok_or_else(reconnect)?;
        expected.catalog_service_id = observed.catalog_service_id.clone();
        expected.configuration_revision = observed.configuration_revision;
        if &expected != observed {
            return Err(reconnect());
        }
    }
    if key.expires_at.is_none_or(|exp| exp <= Utc::now())
        && (!profile.refresh_supported || key.refresh_token_encrypted.is_none())
    {
        db.collection::<UserApiKey>(crate::models::user_api_key::COLLECTION_NAME).update_one(doc! {"_id": &key.id, "credential_epoch": key.credential_epoch, "status":"active"}, doc! {"$set":{"status":"expired","error_message":"APEX authorization expired; reconnect"}}).await?;
        return Err(reconnect());
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct ApexBinding {
    key_id: String,
    credential_epoch: i64,
    user_service_id: String,
    owner_id: String,
    pub(crate) provider_id: String,
    pub(crate) profile: ApexProfile,
    auth_revision: i64,
    pub(crate) api_key: Zeroizing<String>,
}
impl std::fmt::Debug for ApexBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApexBinding([REDACTED])")
    }
}

pub(crate) fn pool_refused() -> AppError {
    AppError::Forbidden("Managed APEX connections do not support connection pools".into())
}

/// Missing ordinary providers retain legacy behavior; only a stored managed
/// profile closes credential extraction and pool transports.
pub(crate) async fn provider_is_managed(db: &Database, provider_id: &str) -> AppResult<bool> {
    Ok(db
        .collection::<bson::Document>(COLLECTION_NAME)
        .find_one(doc! {"_id":provider_id})
        .projection(doc! {"_id":0,"apex_profile":1})
        .await?
        .is_some_and(|row| {
            row.get("apex_profile")
                .is_some_and(|v| v != &bson::Bson::Null)
        }))
}

/// Metadata-only check, repeated by the shared resolver before credential effects.
pub(crate) async fn refuse_pool_service(
    db: &Database,
    service: &crate::models::user_service::UserService,
) -> AppResult<()> {
    refuse_pool_service_with_rows(db, service, None, None).await
}

pub(crate) async fn refuse_pool_service_with_rows(
    db: &Database,
    service: &crate::models::user_service::UserService,
    catalog: Option<&crate::models::downstream_service::DownstreamService>,
    key: Option<&UserApiKey>,
) -> AppResult<()> {
    let mut providers = Vec::new();
    let loaded_catalog = if catalog.is_none()
        && let Some(id) = &service.catalog_service_id
    {
        db.collection::<crate::models::downstream_service::DownstreamService>(
            crate::models::downstream_service::COLLECTION_NAME,
        )
        .find_one(doc! {"_id":id})
        .await?
    } else {
        None
    };
    if let Some(catalog) = catalog.or(loaded_catalog.as_ref()) {
        providers.extend(catalog.provider_config_id.clone());
    }
    let loaded_key = if key.is_none()
        && let Some(id) = &service.api_key_id
    {
        db.collection::<UserApiKey>(crate::models::user_api_key::COLLECTION_NAME)
            .find_one(doc! {"_id":id})
            .await?
    } else {
        None
    };
    if let Some(key) = key.or(loaded_key.as_ref()) {
        if key
            .oauth_app_observation
            .as_ref()
            .and_then(|o| o.issuing_app.as_ref())
            .is_some()
        {
            return Err(pool_refused());
        }
        providers.extend(key.provider_config_id.clone());
    }
    providers.sort();
    providers.dedup();
    for id in providers {
        if provider_is_managed(db, &id).await? {
            return Err(pool_refused());
        }
    }
    Ok(())
}

pub(crate) async fn resource_binding(
    db: &Database,
    keys: Option<&EncryptionKeys>,
    key: &UserApiKey,
    service: &crate::models::user_service::UserService,
    catalog: &crate::models::downstream_service::DownstreamService,
    endpoint: &str,
) -> AppResult<Option<ApexBinding>> {
    if let Some(catalog_provider_id) = &catalog.provider_config_id
        && provider_is_managed(db, catalog_provider_id).await?
        && key.provider_config_id.as_deref() != Some(catalog_provider_id)
    {
        return Err(reconnect());
    }
    let Some(id) = key.provider_config_id.as_deref() else {
        if key
            .oauth_app_observation
            .as_ref()
            .and_then(|o| o.issuing_app.as_ref())
            .is_some()
        {
            return Err(reconnect());
        }
        return Ok(None);
    };
    let provider = db
        .collection::<ProviderConfig>(COLLECTION_NAME)
        .find_one(doc! {"_id":id})
        .await?;
    let Some(provider) = provider else {
        if key
            .oauth_app_observation
            .as_ref()
            .and_then(|o| o.issuing_app.as_ref())
            .is_some()
        {
            return Err(reconnect());
        }
        return Ok(None);
    };
    resource_binding_for_provider(db, keys, key, service, catalog, endpoint, &provider).await
}

pub(super) async fn resource_binding_for_provider(
    db: &Database,
    keys: Option<&EncryptionKeys>,
    key: &UserApiKey,
    service: &crate::models::user_service::UserService,
    catalog: &crate::models::downstream_service::DownstreamService,
    endpoint: &str,
    provider: &ProviderConfig,
) -> AppResult<Option<ApexBinding>> {
    if key.provider_config_id.as_deref() != Some(provider.id.as_str()) {
        return Err(reconnect());
    }
    let Some(profile) = &provider.apex_profile else {
        if key
            .oauth_app_observation
            .as_ref()
            .and_then(|o| o.issuing_app.as_ref())
            .is_some()
        {
            return Err(reconnect());
        }
        return Ok(None);
    };
    if key.status != "active" {
        return Err(reconnect());
    }
    if service.forward_access_token
        || service.inject_delegation_token
        || service.identity_propagation_mode != "none"
        || !service.ws_frame_injections.is_empty()
    {
        return Err(invalid());
    }
    if profile.environment != ApexEnvironment::Sandbox {
        return Err(AppError::Forbidden(
            "Production APEX resource dispatch is unavailable in this prototype".into(),
        ));
    }
    if !provider.is_active
        || service.node_id.is_some()
        || service.credential_binding.as_deref() == Some("platform")
        || !profile
            .resources
            .iter()
            .any(|r| r.catalog_service_id == catalog.id)
        || service.catalog_service_id.as_deref() != Some(&catalog.id)
        || endpoint != catalog.base_url
        || service.auth_method != "bearer"
        || !service.auth_key_name.eq_ignore_ascii_case("authorization")
        || service.default_request_headers.as_ref().is_some_and(|h| {
            h.iter()
                .any(|h| h.name.eq_ignore_ascii_case(API_KEY_HEADER))
        })
    {
        return Err(invalid());
    }
    validate_catalog(provider, catalog)?;
    validate_token(db, keys, provider, key).await?;
    if key.user_id != service.user_id
        || key
            .oauth_app_observation
            .as_ref()
            .and_then(|o| o.issuing_app.as_ref())
            .and_then(|a| a.catalog_service_id.as_deref())
            != Some(&catalog.id)
    {
        return Err(reconnect());
    }
    let api_key = if let Some(keys) = keys {
        let encrypted = provider
            .apex_api_key_encrypted
            .as_deref()
            .ok_or_else(reconnect)?;
        super::credential_record_service::CredentialRecord::provider(provider)
            .text(keys, "apex_api_key_encrypted", encrypted)
            .await?
    } else {
        Zeroizing::default()
    };
    Ok(Some(ApexBinding {
        key_id: key.id.clone(),
        credential_epoch: key.credential_epoch,
        user_service_id: service.id.clone(),
        owner_id: service.user_id.clone(),
        provider_id: provider.id.clone(),
        profile: profile.clone(),
        auth_revision: revision(provider),
        api_key,
    }))
}

pub(crate) async fn connection_resource(
    db: &Database,
    provider: &ProviderConfig,
    connection_id: Option<&str>,
) -> AppResult<Option<crate::models::provider_config::ApexResource>> {
    let Some(profile) = &provider.apex_profile else {
        return Ok(None);
    };
    let connection_id = connection_id.ok_or_else(reconnect)?;
    let key = db
        .collection::<UserApiKey>(crate::models::user_api_key::COLLECTION_NAME)
        .find_one(doc! {"connection_id":connection_id,"provider_config_id":&provider.id})
        .await?
        .ok_or_else(reconnect)?;
    if key.user_oauth_client_id_encrypted.is_some()
        || key.credential_source.as_deref() != Some("platform")
    {
        return Err(reconnect());
    }
    let service = db
        .collection::<crate::models::user_service::UserService>(
            crate::models::user_service::COLLECTION_NAME,
        )
        .find_one(doc! {"api_key_id":&key.id,"is_active":true})
        .await?
        .ok_or_else(reconnect)?;
    if service.node_id.is_some() || service.credential_binding.as_deref() == Some("platform") {
        return Err(reconnect());
    }
    let resource = profile
        .resources
        .iter()
        .find(|r| Some(r.catalog_service_id.as_str()) == service.catalog_service_id.as_deref())
        .cloned()
        .ok_or_else(reconnect)?;
    if key
        .oauth_app_observation
        .as_ref()
        .and_then(|o| o.issuing_app.as_ref())
        .is_some_and(|app| app.catalog_service_id.as_deref() != Some(&resource.catalog_service_id))
    {
        return Err(reconnect());
    }
    Ok(Some(resource))
}
pub(crate) fn validate_scopes(
    resource: Option<&crate::models::provider_config::ApexResource>,
    scopes: Option<&str>,
) -> AppResult<()> {
    if let Some(resource) = resource
        && scopes
            .into_iter()
            .flat_map(str::split_whitespace)
            .any(|s| !resource.allowed_scopes.iter().any(|a| a == s))
    {
        return Err(AppError::ValidationError(
            "Scopes exceed the approved APEX catalog application contract".into(),
        ));
    }
    Ok(())
}
pub(crate) async fn fence_completion(
    db: &Database,
    provider: &ProviderConfig,
    state: &crate::models::oauth_state::OAuthState,
    client_id: &str,
) -> AppResult<()> {
    if provider.apex_profile.is_some() {
        let resource = connection_resource(db, provider, state.connection_id.as_deref())
            .await?
            .ok_or_else(reconnect)?;
        let mut expected = issuing_app(provider, client_id)?.ok_or_else(reconnect)?;
        expected.catalog_service_id = Some(resource.catalog_service_id);
        if state.apex_revision != Some(revision(provider))
            || state.apex_issuing_app.as_ref() != Some(&expected)
        {
            return Err(reconnect());
        }
        if db
            .collection::<ProviderConfig>(COLLECTION_NAME)
            .count_documents(
                doc! {"_id":&provider.id,"is_active":true,"client_assertion.revision":revision(provider)},
            )
            .await?
            != 1
        {
            return Err(reconnect());
        }
    } else if state.apex_revision.is_some() {
        return Err(reconnect());
    }
    Ok(())
}

pub(crate) struct ApexDispatchGuard {
    db: Database,
    binding: ApexBinding,
    catalog_id: String,
    auth_revision: i64,
    base_url: String,
    bearer_digest: Vec<u8>,
}
impl ApexDispatchGuard {
    pub(crate) fn new(
        db: &Database,
        target: &super::proxy_service::ProxyTarget,
        method: &str,
        query: Option<&str>,
        body: &[u8],
        unsupported: bool,
    ) -> AppResult<Self> {
        let binding = target.apex_binding.clone().ok_or_else(reconnect)?;
        if unsupported
            || method != "GET"
            || query.is_some_and(|q| !q.is_empty())
            || !body.is_empty()
            || binding.profile.environment != ApexEnvironment::Sandbox
            || target.connection_id.is_none()
            || target.auth_method != "bearer"
        {
            return Err(AppError::Forbidden(
                "APEX prototype permits only reviewed harmless sandbox GET requests".into(),
            ));
        }
        let catalog_id = binding
            .profile
            .resources
            .iter()
            .find(|r| r.catalog_service_id == target.service.id)
            .map(|r| r.catalog_service_id.clone())
            .ok_or_else(reconnect)?;
        Ok(Self {
            db: db.clone(),
            binding,
            catalog_id,
            auth_revision: target
                .apex_binding
                .as_ref()
                .ok_or_else(reconnect)?
                .auth_revision,
            base_url: target.base_url.clone(),
            bearer_digest: Sha256::digest(target.credential.as_bytes()).to_vec(),
        })
    }
}
#[async_trait::async_trait]
impl super::service_dispatch_guard::ServiceDispatchGuard for ApexDispatchGuard {
    fn requires_single_attempt(&self) -> bool {
        true
    }
    async fn before_send(&self, request: &reqwest::Request) -> AppResult<()> {
        let url = request.url();
        let origin = url::Url::parse(
            self.binding
                .profile
                .resource_origin
                .as_deref()
                .ok_or_else(invalid)?,
        )
        .map_err(|_| invalid())?;
        let resource = self
            .binding
            .profile
            .resources
            .iter()
            .find(|r| r.catalog_service_id == self.catalog_id)
            .ok_or_else(reconnect)?;
        if request.method() != reqwest::Method::GET
            || url.origin() != origin.origin()
            || url.query().is_some()
            || !resource.sandbox_get_paths.iter().any(|p| p == url.path())
            || request
                .body()
                .is_some_and(|b| b.as_bytes().is_none_or(|b| !b.is_empty()))
        {
            return Err(AppError::Forbidden(
                "APEX resource operation is not enabled in this prototype".into(),
            ));
        }
        let api_values = request
            .headers()
            .get_all(API_KEY_HEADER)
            .iter()
            .collect::<Vec<_>>();
        let auth_values = request
            .headers()
            .get_all(reqwest::header::AUTHORIZATION)
            .iter()
            .collect::<Vec<_>>();
        if api_values.len() != 1
            || api_values[0].as_bytes() != self.binding.api_key.as_bytes()
            || auth_values.len() != 1
        {
            return Err(reconnect());
        }
        let bearer = auth_values[0]
            .to_str()
            .ok()
            .and_then(|s| s.strip_prefix("Bearer "))
            .ok_or_else(reconnect)?;
        if Sha256::digest(bearer.as_bytes()).as_slice() != self.bearer_digest {
            return Err(reconnect());
        }
        let provider =
            super::provider_service::get_provider(&self.db, &self.binding.provider_id).await?;
        if !provider.is_active || revision(&provider) != self.auth_revision {
            return Err(reconnect());
        }
        if self.db.collection::<crate::models::user_service::UserService>(crate::models::user_service::COLLECTION_NAME).count_documents(doc!{"_id":&self.binding.user_service_id,"user_id":&self.binding.owner_id,"api_key_id":&self.binding.key_id,"catalog_service_id":&self.catalog_id,"is_active":true,"node_id":bson::Bson::Null}).await?!=1 {return Err(reconnect());}
        let key=self.db.collection::<UserApiKey>(crate::models::user_api_key::COLLECTION_NAME).find_one(doc!{"_id":&self.binding.key_id,"user_id":&self.binding.owner_id,"credential_epoch":self.binding.credential_epoch,"status":"active"}).await?.ok_or_else(reconnect)?;
        if key.expires_at.is_none_or(|expiry| expiry <= Utc::now()) {
            return Err(reconnect());
        }
        validate_token(&self.db, None, &provider, &key).await?;
        let catalog = self
            .db
            .collection::<crate::models::downstream_service::DownstreamService>(
                crate::models::downstream_service::COLLECTION_NAME,
            )
            .find_one(doc! {"_id":&self.catalog_id,"is_active":true})
            .await?
            .ok_or_else(reconnect)?;
        validate_catalog(&provider, &catalog)?;
        if catalog.base_url != self.base_url {
            return Err(reconnect());
        }
        let base = url::Url::parse(&catalog.base_url).map_err(|_| invalid())?;
        if base.origin() != url.origin() {
            return Err(reconnect());
        }
        let prefix = format!("{}/", base.path().trim_end_matches('/'));
        let relative = url.path().strip_prefix(&prefix).ok_or_else(reconnect)?;
        let path = super::proxy_authorization::CanonicalPath::from_rest_decoded(relative)?;
        if catalog.proxy_operation_policy.is_none() {
            return Err(invalid());
        }
        super::proxy_authorization::authorize_proxy_operation(&catalog, "GET", &path)?;
        Ok(())
    }
    async fn observe_response(&self, response: reqwest::Response) -> AppResult<reqwest::Response> {
        Ok(response)
    }
}

/// Runs in the existing token-installation transaction, alongside its erasure receipt.
/// The provider write conflicts with concurrent rotations; a snapshot read alone cannot fence them.
pub(crate) async fn fence_installation_in_session(
    db: &Database,
    row: &bson::Document,
    tx: &mut mongodb::ClientSession,
) -> AppResult<()> {
    let Some(app) = row
        .get_document("oauth_app_observation")
        .ok()
        .and_then(|o| o.get_document("issuing_app").ok())
    else {
        return Ok(());
    };
    let app: OAuthIssuingApp = bson::from_document(app.clone()).map_err(|_| reconnect())?;
    if row.get_str("provider_config_id") != Ok(app.provider_config_id.as_str()) {
        return Err(reconnect());
    }
    let changed=db.collection::<ProviderConfig>(COLLECTION_NAME).update_one(doc!{"_id":&app.provider_config_id,"is_active":true,"client_assertion.revision":app.configuration_revision},doc!{"$inc":{"apex_completion_fence":1i64}}).session(&mut *tx).await?;
    if changed.matched_count != 1 {
        return Err(reconnect());
    }
    let catalog = app.catalog_service_id.ok_or_else(reconnect)?;
    let key_id = row.get_str("_id").map_err(|_| reconnect())?;
    let owner = row.get_str("user_id").map_err(|_| reconnect())?;
    let changed=db.collection::<crate::models::user_service::UserService>(crate::models::user_service::COLLECTION_NAME).update_one(doc!{"api_key_id":key_id,"user_id":owner,"catalog_service_id":catalog,"is_active":true},doc!{"$inc":{"apex_completion_fence":1i64}}).session(tx).await?;
    if changed.matched_count != 1 {
        return Err(reconnect());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn managed_profile_rejects_unbounded_and_ambiguous_contracts() {
        let profile:ApexProfile=serde_json::from_value(serde_json::json!({"environment":"sandbox","resource_origin":"https://fixture.example","resources":[{"catalog_service_id":"fixture-cpf","sandbox_get_paths":["/cpf/validate"],"default_scopes":["cpf.read"],"allowed_scopes":["cpf.read"]}],"token_lifetime_secs":300})).unwrap();
        assert!(validate_profile(&profile).is_ok());
        for mutate in [0, 1, 2, 3, 4, 5, 6] {
            let mut invalid_profile = profile.clone();
            match mutate {
                0 => invalid_profile.token_lifetime_secs = Some(0),
                1 => invalid_profile.resource_origin = Some("http://fixture.example".into()),
                2 => invalid_profile.resources[0].sandbox_get_paths = vec!["/cpf/%2fsubmit".into()],
                3 => invalid_profile.resources[0].default_scopes = vec!["iras.read".into()],
                4 => invalid_profile.resource_origin = Some("https://fixture.example/other".into()),
                5 => invalid_profile.revocation_supported = true,
                _ => invalid_profile
                    .resources
                    .push(invalid_profile.resources[0].clone()),
            }
            assert!(validate_profile(&invalid_profile).is_err());
        }
    }
}
