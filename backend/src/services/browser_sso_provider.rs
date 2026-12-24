use base64::Engine as _;
use chrono::{Duration, Utc};
use mongodb::{
    Collection, Database,
    bson::{Document, doc},
    options::{ReturnDocument, WriteConcern},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    AppState,
    config::{
        AppConfig,
        browser_sso::{CALLBACK_PATH, https_url},
    },
    crypto::token::{generate_random_token, hash_token},
    errors::{AppError, AppResult},
    models::{
        consent::{COLLECTION_NAME as CONSENTS, Consent, ProtectedConsentRef},
        oauth_client::COLLECTION_NAME as OAUTH_CLIENTS,
        session::{COLLECTION_NAME as SESSIONS, Session},
        user::COLLECTION_NAME as USERS,
    },
    mw::auth::{AuthMethod, AuthUser},
};

pub(crate) const CLIENTS: &str = "browser_sso_clients";
pub(super) const CODES: &str = "browser_sso_codes";
pub(crate) const GRANTS: &str = "browser_sso_grants";
const USERINFO_PREFIX: &str = "nyx_sso_ui_";
const TOKEN_TTL: i64 = 120;
pub const STATUS_PATH: &str = "/oauth/browser-sso/status";
pub const DISPLAY_NAME: &str = "NyxID staging";

#[derive(Serialize, Deserialize)]
pub struct Registration {
    #[serde(rename = "_id")]
    id: String,
    pub redirect_uri: String,
    #[serde(default)]
    secret_hash: String,
    revision: String,
    active: bool,
}

#[derive(Serialize, Deserialize)]
struct Code {
    #[serde(rename = "_id")]
    hash: String,
    client_id: String,
    client_revision: String,
    redirect_uri: String,
    source_session_id: String,
    user_id: String,
    generation: i64,
    challenge: String,
    nonce: String,
    #[serde(default)]
    protected_consent: Option<ProtectedConsentRef>,
    expires_at: bson::DateTime,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Grant {
    #[serde(rename = "_id")]
    hash: String,
    client_id: String,
    client_revision: String,
    source_session_id: String,
    user_id: String,
    generation: i64,
    #[serde(default)]
    protected_consent: Option<ProtectedConsentRef>,
    userinfo_hash: String,
    userinfo_expires_at: bson::DateTime,
    expires_at: bson::DateTime,
    revoked: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestrictedTokens {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: i64,
    pub id_token: String,
    pub scope: String,
    pub federation_grant: String,
}

pub(crate) fn denied() -> AppError {
    AppError::Unauthorized("Browser sign-in is unavailable".into())
}

pub(crate) fn invalid_grant() -> AppError {
    AppError::ExternalTokenInvalid("Invalid browser sign-in grant".into())
}

pub fn is_configured(config: &AppConfig, client_id: &str) -> bool {
    config.browser_sso.restricted_client_id.as_deref() == Some(client_id)
}

fn clients(db: &Database) -> Collection<Registration> {
    db.collection(CLIENTS)
}

fn valid_callback(config: &AppConfig, raw: &str) -> bool {
    let Some(callback) =
        https_url(raw).filter(|url| url.as_str() == raw && url.path() == CALLBACK_PATH)
    else {
        return false;
    };
    let issuer_origins = [&config.frontend_url, &config.base_url, &config.jwt_issuer]
        .into_iter()
        .chain(config.domain_aliases.base_urls.iter())
        .chain(config.domain_aliases.frontend_urls.iter());
    let own_host = issuer_origins
        .filter_map(|value| url::Url::parse(value).ok())
        .any(|url| url.host_str() == callback.host_str());
    let trusted_origin = config
        .cors_allowed_origins
        .iter()
        .chain(&config.csrf_trusted_origins)
        .filter_map(|value| url::Url::parse(value).ok())
        .any(|url| url.origin() == callback.origin());
    !own_host && !trusted_origin
}

pub async fn registration(db: &Database, config: &AppConfig, id: &str) -> AppResult<Registration> {
    super::assistant_workspaces::ordinary_client(id)?;
    if !is_configured(config, id) {
        return Err(denied());
    }
    clients(db)
        .find_one(doc! {"_id": id, "active": true})
        .await?
        .filter(|client| {
            valid_callback(config, &client.redirect_uri) && !client.secret_hash.is_empty()
        })
        .ok_or_else(denied)
}

pub async fn initialize(db: &Database, config: &AppConfig) -> AppResult<()> {
    if let Some(id) = config.browser_sso.restricted_client_id.as_deref() {
        registration(db, config, id).await?;
        super::browser_sso_rp::ttl_index(db, CODES).await?;
        super::browser_sso_rp::ttl_index(db, GRANTS).await?;
        let grants = db.collection::<Grant>(GRANTS);
        for keys in [
            doc! {"userinfo_hash": 1},
            doc! {"source_session_id": 1, "user_id": 1},
        ] {
            grants
                .create_index(mongodb::IndexModel::builder().keys(keys).build())
                .await?;
        }
    }
    Ok(())
}

/// Keep restricted registrations outside the ordinary OAuth client store.
pub async fn provision(db: &Database, config: &AppConfig, disable: bool) -> AppResult<()> {
    let id = config
        .browser_sso
        .restricted_client_id
        .as_deref()
        .ok_or_else(denied)?;
    let revision = Uuid::new_v4().to_string();
    super::assistant_workspaces::ordinary_client(id)?;
    if disable {
        let result = clients(db)
            .update_one(
                doc! {"_id": id},
                doc! {
                    "$set": {"active": false, "revision": revision}, "$unset": {"secret_hash": ""}
                },
            )
            .write_concern(WriteConcern::majority())
            .await?;
        return if result.matched_count == 1 {
            Ok(())
        } else {
            Err(denied())
        };
    }
    let redirect_uri = std::env::var("SSO_PROVISION_REDIRECT_URI")
        .ok()
        .filter(|raw| valid_callback(config, raw))
        .ok_or_else(|| {
            AppError::ValidationError(
                "Set SSO_PROVISION_REDIRECT_URI to the exact relying-party HTTPS callback".into(),
            )
        })?;
    let secret = Zeroizing::new(
        std::env::var("SSO_PROVISION_CLIENT_SECRET")
            .ok()
            .filter(|secret| secret.len() >= 32)
            .ok_or_else(|| {
                AppError::ValidationError("Set a strong SSO_PROVISION_CLIENT_SECRET".into())
            })?,
    );
    if db
        .collection::<Document>(OAUTH_CLIENTS)
        .find_one(doc! {"_id": id})
        .await?
        .is_some()
    {
        return Err(AppError::Conflict(
            "An ordinary OAuth client already uses this ID".into(),
        ));
    }
    let secret_hash = hash_token(&secret);
    if clients(db)
        .find_one(doc! {"_id": id, "redirect_uri": &redirect_uri,
        "secret_hash": &secret_hash, "active": true})
        .await?
        .is_some()
    {
        return Ok(());
    }
    clients(db)
        .update_one(
            doc! {"_id": id},
            doc! {
                "$set": {"redirect_uri": redirect_uri, "secret_hash": secret_hash,
                         "revision": revision, "active": true}
            },
        )
        .upsert(true)
        .write_concern(WriteConcern::majority())
        .await?;
    Ok(())
}

async fn authenticate(
    db: &Database,
    config: &AppConfig,
    id: &str,
    secret: &str,
) -> AppResult<Registration> {
    let client = registration(db, config, id).await?;
    if !bool::from(
        hash_token(secret)
            .as_bytes()
            .ct_eq(client.secret_hash.as_bytes()),
    ) {
        return Err(denied());
    }
    Ok(client)
}

pub fn pkce(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn account_generation(user: &Document) -> AppResult<i64> {
    match user.get("browser_sso_generation") {
        None => Ok(0),
        Some(bson::Bson::Int64(value)) if *value >= 0 => Ok(*value),
        _ => Err(denied()),
    }
}

pub(super) fn active_person(id: &str) -> Document {
    doc! {
        "_id": id, "is_active": true, "platform_personal_deleting": {"$ne": true},
        "$or": [{"user_type": "person"}, {"user_type": {"$exists": false}}]
    }
}

fn source_filter(id: &str, user: &str) -> Document {
    super::session_authority::authenticated(doc! {
        "_id": id, "user_id": user, "revoked": false,
        "token_hash": {"$regex": "^browser-v1:"},
        "expires_at": {"$gt": bson::DateTime::now()},
        "federation": null,
    })
}

fn require_assurance(user: &Document, source: &Session) -> AppResult<()> {
    match user.get("mfa_enabled") {
        None | Some(bson::Bson::Boolean(false)) => Ok(()),
        Some(bson::Bson::Boolean(true)) if source.mfa_assured == Some(true) => Ok(()),
        _ => Err(denied()),
    }
}

pub async fn issue_code(
    state: &AppState,
    client: &Registration,
    auth: &AuthUser,
    challenge: &str,
    nonce: &str,
    consent: &ProtectedConsentRef,
) -> AppResult<String> {
    if auth.auth_method != AuthMethod::Session {
        return Err(denied());
    }
    let source_id = auth.session_id.ok_or_else(denied)?.to_string();
    let user_id = auth.user_id.to_string();
    super::transaction_service::run_db_only(
        &state.db,
        &(state, client, source_id, user_id, challenge, nonce, consent),
        |tx, context| {
            Box::pin(async move {
                let (state, client, source_id, user_id, challenge, nonce, consent) = context;
                super::erasure_admission::fence_in_session(&state.db, user_id, tx).await?;
                fence_registration(&state.db, tx, client).await?;
                fence_consent(&state.db, tx, user_id, &client.id, Some(consent)).await?;
                let user = state
                    .db
                    .collection::<Document>(USERS)
                    .find_one_and_update(
                        active_person(user_id),
                        doc! {"$inc": {"browser_sso_issuance_fence": 1_i64}},
                    )
                    .session(&mut *tx)
                    .await?
                    .ok_or_else(denied)?;
                let source = state
                    .db
                    .collection::<Session>(SESSIONS)
                    .find_one_and_update(
                        source_filter(source_id, user_id),
                        doc! {"$inc": {"browser_sso_issuance_fence": 1_i64}},
                    )
                    .session(&mut *tx)
                    .await?
                    .ok_or_else(denied)?;
                require_assurance(&user, &source)?;
                let code = generate_random_token();
                state
                    .db
                    .collection::<Code>(CODES)
                    .insert_one(Code {
                        hash: hash_token(&code),
                        client_id: client.id.clone(),
                        client_revision: client.revision.clone(),
                        redirect_uri: client.redirect_uri.clone(),
                        source_session_id: source_id.clone(),
                        user_id: user_id.clone(),
                        generation: account_generation(&user)?,
                        challenge: (*challenge).to_owned(),
                        nonce: (*nonce).to_owned(),
                        protected_consent: Some((*consent).clone()),
                        expires_at: bson::DateTime::from_chrono(Utc::now() + Duration::minutes(2)),
                    })
                    .session(tx)
                    .await?;
                Ok(code)
            })
        },
    )
    .await
}

async fn fence_registration(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    client: &Registration,
) -> AppResult<()> {
    if clients(db)
        .update_one(
            doc! {"_id": &client.id, "revision": &client.revision, "active": true},
            doc! {"$inc": {"issuance_fence": 1_i64}},
        )
        .session(tx)
        .await?
        .matched_count
        != 1
    {
        return Err(invalid_grant());
    }
    Ok(())
}

async fn fence_consent(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    user: &str,
    client: &str,
    reference: Option<&ProtectedConsentRef>,
) -> AppResult<()> {
    let reference = reference
        .filter(|r| !r.consent_id.is_empty() && !r.consent_revision.is_empty())
        .ok_or_else(invalid_grant)?;
    let consent = db
        .collection::<Consent>(CONSENTS)
        .find_one(doc! {
            "_id": &reference.consent_id, "user_id": user, "client_id": client,
            "revision": &reference.consent_revision,
        })
        .session(&mut *tx)
        .await?
        .ok_or_else(invalid_grant)?;
    if consent.expires_at.is_some_and(|t| t <= Utc::now())
        || !consent.scopes.split_whitespace().any(|s| s == "openid")
    {
        return Err(invalid_grant());
    }
    if db
        .collection::<Consent>(CONSENTS)
        .update_one(
            super::consent_service::version_filter(&consent),
            doc! {"$set": {"issuance_fence": Uuid::new_v4().to_string()}},
        )
        .session(tx)
        .await?
        .matched_count
        != 1
    {
        return Err(invalid_grant());
    }
    Ok(())
}

pub async fn redeem(
    state: &AppState,
    id: &str,
    secret: &str,
    code: &str,
    redirect: &str,
    verifier: &str,
) -> AppResult<RestrictedTokens> {
    let client = authenticate(&state.db, &state.config, id, secret).await?;
    if client.redirect_uri != redirect
        || !(43..=128).contains(&verifier.len())
        || !verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
    {
        return Err(invalid_grant());
    }
    super::transaction_service::run_db_only(
        &state.db,
        &(state, client, id, code, redirect, verifier),
        |tx, context| {
            Box::pin(async move {
                let (state, client, id, code, redirect, verifier) = context;
                // All three fences are writes. Secret rotation, security revocation,
                // and account security transitions conflict with a concurrent issue.
                fence_registration(&state.db, tx, client).await?;
                let code = state
            .db
            .collection::<Code>(CODES)
            .find_one_and_delete(doc! {
                "_id": hash_token(code), "client_id": *id, "client_revision": &client.revision,
                "redirect_uri": *redirect, "challenge": pkce(verifier),
                "expires_at": {"$gt": bson::DateTime::now()},
            })
            .session(&mut *tx)
            .await?
            .ok_or_else(invalid_grant)?;
                super::erasure_admission::fence_in_session(&state.db, &code.user_id, tx).await?;
                fence_consent(
                    &state.db,
                    tx,
                    &code.user_id,
                    id,
                    code.protected_consent.as_ref(),
                )
                .await?;
                let user = state
                    .db
                    .collection::<Document>(USERS)
                    .find_one_and_update(
                        active_person(&code.user_id),
                        doc! {"$inc": {"browser_sso_issuance_fence": 1_i64}},
                    )
                    .session(&mut *tx)
                    .return_document(ReturnDocument::After)
                    .await?
                    .ok_or_else(invalid_grant)?;
                let source = state
                    .db
                    .collection::<Session>(SESSIONS)
                    .find_one_and_update(
                        source_filter(&code.source_session_id, &code.user_id),
                        doc! {"$inc": {"browser_sso_issuance_fence": 1_i64}},
                    )
                    .session(&mut *tx)
                    .await?
                    .ok_or_else(invalid_grant)?;
                if account_generation(&user)? != code.generation {
                    return Err(invalid_grant());
                }
                require_assurance(&user, &source)?;
                let subject = Uuid::parse_str(&code.user_id).map_err(|_| invalid_grant())?;
                let access_token = format!("{USERINFO_PREFIX}{}", generate_random_token());
                let federation_grant = generate_random_token();
                let now = Utc::now();
                let id_token = crate::crypto::jwt::generate_browser_sso_id_token(
                    &state.jwt_keys,
                    &state.config.jwt_issuer,
                    &subject,
                    id,
                    &code.nonce,
                    &access_token,
                    TOKEN_TTL,
                )?;
                state
                    .db
                    .collection::<Grant>(GRANTS)
                    .insert_one(Grant {
                        hash: hash_token(&federation_grant),
                        client_id: (*id).to_owned(),
                        client_revision: client.revision.clone(),
                        source_session_id: code.source_session_id,
                        user_id: code.user_id,
                        generation: code.generation,
                        protected_consent: code.protected_consent,
                        userinfo_hash: hash_token(&access_token),
                        userinfo_expires_at: bson::DateTime::from_chrono(
                            now + Duration::seconds(TOKEN_TTL),
                        ),
                        expires_at: bson::DateTime::from_chrono(
                            now + Duration::seconds(super::token_service::SESSION_TTL_SECS + 600),
                        ),
                        revoked: false,
                    })
                    .session(&mut *tx)
                    .await?;
                Ok(RestrictedTokens {
                    access_token,
                    token_type: "Bearer".into(),
                    expires_in: TOKEN_TTL,
                    id_token,
                    scope: "openid".into(),
                    federation_grant,
                })
            })
        },
    )
    .await
}

async fn grant_is_live(db: &Database, client: &Registration, grant: &Grant) -> AppResult<bool> {
    if grant.revoked
        || grant.client_revision != client.revision
        || grant.expires_at <= bson::DateTime::now()
    {
        return Ok(false);
    }
    match super::consent_service::validate_protected_reference(
        db,
        &grant.user_id,
        &grant.client_id,
        "openid",
        grant.protected_consent.as_ref(),
    )
    .await
    {
        Ok(Some(_)) => {}
        Ok(None) | Err(AppError::Conflict(_)) => return Ok(false),
        Err(error) => return Err(error),
    }
    let user = db
        .collection::<Document>(USERS)
        .find_one(active_person(&grant.user_id))
        .await?;
    Ok(user.is_some_and(|user| {
        account_generation(&user).is_ok_and(|generation| generation == grant.generation)
    }))
}

pub async fn status(state: &AppState, id: &str, secret: &str, reference: &str) -> AppResult<bool> {
    let db = super::transaction_service::durable_database(&state.db);
    let client = authenticate(&db, &state.config, id, secret).await?;
    let grant = db
        .collection::<Grant>(GRANTS)
        .find_one(doc! {"_id": hash_token(reference), "client_id": id})
        .await?;
    match grant {
        Some(grant) => grant_is_live(&db, &client, &grant).await,
        None => Ok(false),
    }
}

pub fn is_userinfo_token(token: &str) -> bool {
    token.starts_with(USERINFO_PREFIX)
}

pub async fn subject(state: &AppState, token: &str) -> AppResult<String> {
    let id = state
        .config
        .browser_sso
        .restricted_client_id
        .as_deref()
        .ok_or_else(denied)?;
    let db = super::transaction_service::durable_database(&state.db);
    let client = registration(&db, &state.config, id).await?;
    let grant = db
        .collection::<Grant>(GRANTS)
        .find_one(doc! {
            "userinfo_hash": hash_token(token), "client_id": id,
            "userinfo_expires_at": {"$gt": bson::DateTime::now()},
        })
        .await?
        .ok_or_else(denied)?;
    if !grant_is_live(&db, &client, &grant).await? {
        return Err(denied());
    }
    Ok(grant.user_id)
}

pub async fn source_owned_by(db: &Database, source: &str, user: &str) -> AppResult<bool> {
    Ok(db.collection::<Grant>(GRANTS).find_one(doc! {
        "source_session_id": source, "user_id": user, "expires_at": {"$gt": bson::DateTime::now()},
    }).await?.is_some())
}

pub async fn revoke_source(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    source: &str,
) -> AppResult<()> {
    // Keep the denial on grants after the source session is gone.
    db.collection::<Grant>(GRANTS)
        .update_many(
            doc! {"source_session_id": source, "revoked": false},
            doc! {"$set": {"revoked": true}},
        )
        .session(tx)
        .await?;
    Ok(())
}

#[cfg(test)]
#[path = "browser_sso_provider_tests.rs"]
mod regression_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_uses_exact_https_path_and_stays_outside_issuer_hosts() {
        let mut c = crate::test_utils::test_app_config();
        c.frontend_url = "https://issuer.example.test".into();
        c.base_url = "https://api.example.test".into();
        c.jwt_issuer = "https://discovery.example.test".into();
        c.domain_aliases.base_urls = vec!["https://alternate.example.test".into()];
        let staging = format!("https://staging.example.test{CALLBACK_PATH}");
        assert!(valid_callback(&c, &staging));
        for bad in [
            format!("http://staging.example.test{CALLBACK_PATH}"),
            format!("https://staging.example.test{CALLBACK_PATH}?extra=1"),
            format!("https://issuer.example.test:8443{CALLBACK_PATH}"),
            format!("https://api.example.test{CALLBACK_PATH}"),
            format!("https://discovery.example.test{CALLBACK_PATH}"),
            format!("https://alternate.example.test{CALLBACK_PATH}"),
        ] {
            assert!(!valid_callback(&c, &bad));
        }
        c.cors_allowed_origins = vec!["https://staging.example.test".into()];
        assert!(!valid_callback(&c, &staging));
    }
}
