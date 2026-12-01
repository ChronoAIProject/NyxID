use std::{str::FromStr, time::Duration as StdDuration};

use chrono::{Duration, Utc};
use mongodb::{
    Collection, Database, IndexModel,
    bson::{Document, doc},
    options::{IndexOptions, WriteConcern},
};
use openidconnect::{
    AccessToken, AccessTokenHash, ClientId, IssuerUrl, Nonce,
    core::{CoreIdToken, CoreIdTokenVerifier, CoreJsonWebKeySet, CoreJwsSigningAlgorithm},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    AppState,
    config::{
        AppConfig,
        browser_sso::{CALLBACK_PATH, Upstream, https_url},
    },
    crypto::token::{generate_random_token, hash_token},
    errors::{AppError, AppResult},
    models::{
        session::{COLLECTION_NAME as SESSIONS, Federation, Session},
        user::{COLLECTION_NAME as USERS, User},
    },
};

use super::{browser_sso_provider as provider, token_service};

pub(crate) const TRANSACTIONS: &str = "browser_sso_transactions";
pub(crate) const ENROLLMENTS: &str = "browser_sso_enrollments";
const MAX_RESPONSE_BYTES: usize = 128 * 1024;
pub const TRANSACTION_TTL: i64 = 300;
pub const METHOD: &str = "browser_sso";

#[derive(Serialize, Deserialize)]
pub struct LoginTransaction {
    #[serde(rename = "_id")]
    state_hash: String,
    browser_hash: String,
    pub issuer: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub nonce: String,
    pub verifier: Zeroizing<String>,
    pub destination: String,
    expires_at: bson::DateTime,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Enrollment {
    #[serde(rename = "_id")]
    id: String,
    issuer: String,
    subject: String,
    user_id: String,
    revision: String,
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    id_token_signing_alg_values_supported: Vec<String>,
}

async fn bounded_json<T: DeserializeOwned>(response: reqwest::Response) -> AppResult<T> {
    let mut response = response
        .error_for_status()
        .map_err(|_| AppError::OAuthAuthorityUnavailable)?;
    if !response.status().is_success() {
        return Err(AppError::OAuthAuthorityUnavailable);
    }
    let mut bytes = Zeroizing::new(Vec::new());
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| AppError::OAuthAuthorityUnavailable)?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(AppError::OAuthAuthorityUnavailable);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| AppError::OAuthAuthorityUnavailable)
}

async fn metadata(upstream: &Upstream) -> AppResult<(Url, Url)> {
    let metadata: Discovery = bounded_json(
        upstream
            .http
            .get(format!(
                "{}/.well-known/openid-configuration",
                upstream.issuer.trim_end_matches('/')
            ))
            .send()
            .await
            .map_err(|_| AppError::OAuthAuthorityUnavailable)?,
    )
    .await?;
    let authorize = upstream
        .browser_origin
        .join("/oauth/authorize")
        .expect("valid origin");
    if metadata.issuer != upstream.issuer
        || metadata.authorization_endpoint != authorize.as_str()
        || !metadata
            .id_token_signing_alg_values_supported
            .iter()
            .any(|alg| alg == "RS256")
    {
        return Err(AppError::OAuthAuthorityUnavailable);
    }
    let token = https_url(&metadata.token_endpoint)
        .filter(|url| url.path() == "/oauth/token")
        .ok_or(AppError::OAuthAuthorityUnavailable)?;
    let jwks = https_url(&metadata.jwks_uri).ok_or(AppError::OAuthAuthorityUnavailable)?;
    Ok((token, jwks))
}

pub async fn ttl_index(db: &Database, name: &str) -> AppResult<()> {
    db.collection::<Document>(name)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"expires_at": 1})
                .options(
                    IndexOptions::builder()
                        .expire_after(StdDuration::ZERO)
                        .build(),
                )
                .build(),
        )
        .await?;
    Ok(())
}

pub async fn initialize(db: &Database, config: &AppConfig) -> AppResult<()> {
    if config.browser_sso.upstream.is_some() {
        ttl_index(db, TRANSACTIONS).await?;
        db.collection::<Enrollment>(ENROLLMENTS)
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"issuer": 1, "user_id": 1})
                    .options(IndexOptions::builder().unique(true).build())
                    .build(),
            )
            .await?;
    }
    Ok(())
}

fn enrollment_key(issuer: &str, subject: &str) -> String {
    hash_token(&format!("{issuer}\0{subject}"))
}

fn enrollments(db: &Database) -> Collection<Enrollment> {
    db.collection(ENROLLMENTS)
}

pub async fn enroll(
    db: &Database,
    config: &AppConfig,
    subject: Uuid,
    user: Uuid,
    remove: bool,
) -> AppResult<()> {
    let upstream = config
        .browser_sso
        .upstream
        .as_ref()
        .ok_or_else(provider::denied)?;
    let subject = subject.to_string();
    let user_id = user.to_string();
    let id = enrollment_key(&upstream.issuer, &subject);
    if remove {
        let result = enrollments(db)
            .delete_one(doc! {"_id": id, "user_id": user_id})
            .write_concern(WriteConcern::majority())
            .await?;
        return if result.deleted_count == 1 {
            Ok(())
        } else {
            Err(provider::denied())
        };
    }
    super::transaction_service::run_db_only(db, &(db, upstream, id, user_id, subject), |tx, context| Box::pin(async move {
        let (db, upstream, id, user_id, subject) = context;
        super::erasure_admission::fence_in_session(db, user_id, tx).await?;
        if db.collection::<Document>(USERS).update_one(
            provider::active_person(user_id), doc! {"$inc": {"browser_sso_issuance_fence": 1_i64}},
        ).session(&mut *tx).await?.matched_count != 1 {
            return Err(provider::denied());
        }
        // Repeating the same pair preserves its revision. Reassignment requires removal.
        enrollments(db).update_one(doc! {"_id": id, "user_id": user_id}, doc! {
            "$setOnInsert": {"issuer": &upstream.issuer, "subject": subject, "revision": Uuid::new_v4().to_string()}
        }).upsert(true).session(tx).await?;
        Ok(())
    })).await
}

fn safe_destination(origin: &str, destination: Option<&str>) -> Option<String> {
    let path = destination?;
    if path.starts_with("//")
        || path.len() > 2048
        || path
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte == b'\\')
    {
        return None;
    }
    let base = Url::parse(origin).ok()?;
    let url = base.join(path).ok()?;
    if url.origin() != base.origin()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path().starts_with("//")
        || ["/api/", "/oauth/", "/login", "/.well-known/"]
            .iter()
            .any(|prefix| url.path().starts_with(prefix))
    {
        return None;
    }
    Some(url[url::Position::BeforePath..].to_owned())
}

pub async fn start(
    state: &AppState,
    destination: Option<&str>,
) -> AppResult<(Url, Zeroizing<String>)> {
    let upstream = state
        .config
        .browser_sso
        .upstream
        .as_ref()
        .ok_or_else(provider::denied)?;
    let mut authorize = upstream
        .browser_origin
        .join("/oauth/authorize")
        .expect("valid origin");
    let csrf = generate_random_token();
    let binding = Zeroizing::new(generate_random_token());
    let row = LoginTransaction {
        state_hash: hash_token(&csrf),
        browser_hash: hash_token(&binding),
        issuer: upstream.issuer.clone(),
        client_id: upstream.client_id.clone(),
        redirect_uri: format!(
            "{}{CALLBACK_PATH}",
            state.config.frontend_url.trim_end_matches('/')
        ),
        nonce: generate_random_token(),
        verifier: Zeroizing::new(generate_random_token()),
        destination: safe_destination(&state.config.frontend_url, destination)
            .unwrap_or_else(|| "/services".into()),
        expires_at: bson::DateTime::from_chrono(Utc::now() + Duration::seconds(TRANSACTION_TTL)),
    };
    authorize.query_pairs_mut().extend_pairs([
        ("client_id", upstream.client_id.as_str()),
        ("response_type", "code"),
        ("scope", "openid"),
        ("redirect_uri", row.redirect_uri.as_str()),
        ("state", csrf.as_str()),
        ("nonce", row.nonce.as_str()),
        ("code_challenge", provider::pkce(&row.verifier).as_str()),
        ("code_challenge_method", "S256"),
    ]);
    state
        .db
        .collection::<LoginTransaction>(TRANSACTIONS)
        .insert_one(row)
        .write_concern(WriteConcern::majority())
        .await?;
    Ok((authorize, binding))
}

pub async fn consume(state: &AppState, csrf: &str, binding: &str) -> AppResult<LoginTransaction> {
    let upstream = state
        .config
        .browser_sso
        .upstream
        .as_ref()
        .ok_or_else(provider::denied)?;
    state.db.collection::<LoginTransaction>(TRANSACTIONS).find_one_and_delete(doc! {
        "_id": hash_token(csrf), "browser_hash": hash_token(binding), "issuer": &upstream.issuer,
        "client_id": &upstream.client_id,
        "redirect_uri": format!("{}{CALLBACK_PATH}", state.config.frontend_url.trim_end_matches('/')),
        "expires_at": {"$gt": bson::DateTime::now()},
    }).write_concern(WriteConcern::majority()).await?.ok_or_else(provider::denied)
}

fn verify_id_token(
    tokens: &provider::RestrictedTokens,
    keys: CoreJsonWebKeySet,
    issuer: &str,
    audience: &str,
    nonce: &str,
) -> AppResult<String> {
    let issuer = IssuerUrl::new(issuer.to_owned()).map_err(|_| provider::invalid_grant())?;
    let verifier =
        CoreIdTokenVerifier::new_public_client(ClientId::new(audience.to_owned()), issuer, keys)
            .set_allowed_algs([CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256]);
    let token = CoreIdToken::from_str(&tokens.id_token).map_err(|_| provider::invalid_grant())?;
    let claims = token
        .claims(&verifier, &Nonce::new(nonce.to_owned()))
        .map_err(|_| provider::invalid_grant())?;
    if claims.audiences().len() != 1
        || claims.audiences()[0].as_str() != audience
        || claims.issue_time() > Utc::now() + Duration::seconds(10)
        || claims.expiration() - claims.issue_time() > Duration::seconds(120)
    {
        return Err(provider::invalid_grant());
    }
    let access_hash = AccessTokenHash::from_token(
        &AccessToken::new(tokens.access_token.clone()),
        token.signing_alg().map_err(|_| provider::invalid_grant())?,
        token
            .signing_key(&verifier)
            .map_err(|_| provider::invalid_grant())?,
    )
    .map_err(|_| provider::invalid_grant())?;
    if claims.access_token_hash() != Some(&access_hash) {
        return Err(provider::invalid_grant());
    }
    Uuid::parse_str(claims.subject().as_str())
        .map(|id| id.to_string())
        .map_err(|_| provider::invalid_grant())
}

pub async fn exchange(
    state: &AppState,
    row: &LoginTransaction,
    code: &str,
) -> AppResult<(User, Federation)> {
    let upstream = state
        .config
        .browser_sso
        .upstream
        .as_ref()
        .ok_or_else(provider::denied)?;
    let (token_endpoint, jwks_endpoint) = metadata(upstream).await?;
    let checked_at = bson::DateTime::now();
    let tokens: provider::RestrictedTokens = bounded_json(
        upstream
            .http
            .post(token_endpoint)
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", row.redirect_uri.as_str()),
                ("client_id", upstream.client_id.as_str()),
                ("client_secret", upstream.client_secret.as_str()),
                ("code_verifier", row.verifier.as_str()),
            ])
            .send()
            .await
            .map_err(|_| AppError::OAuthAuthorityUnavailable)?,
    )
    .await?;
    if tokens.token_type != "Bearer"
        || tokens.scope != "openid"
        || !provider::is_userinfo_token(&tokens.access_token)
        || tokens.federation_grant.len() != 64
    {
        return Err(provider::invalid_grant());
    }
    let keys = bounded_json(
        upstream
            .http
            .get(jwks_endpoint)
            .send()
            .await
            .map_err(|_| AppError::OAuthAuthorityUnavailable)?,
    )
    .await?;
    let subject = verify_id_token(
        &tokens,
        keys,
        &upstream.issuer,
        &upstream.client_id,
        &row.nonce,
    )?;
    let db = super::transaction_service::durable_database(&state.db);
    let enrollment = enrollments(&db)
        .find_one(doc! {"_id": enrollment_key(&upstream.issuer, &subject)})
        .await?
        .ok_or_else(provider::denied)?;
    let user = db
        .collection::<User>(USERS)
        .find_one(doc! {"_id": &enrollment.user_id, "is_active": true})
        .await?
        .filter(|user| user.user_type.is_person())
        .ok_or_else(provider::denied)?;
    Ok((
        user,
        Federation {
            issuer: upstream.issuer.clone(),
            client_id: upstream.client_id.clone(),
            subject,
            enrollment_revision: enrollment.revision,
            grant: Zeroizing::new(tokens.federation_grant),
            checked_at,
        },
    ))
}

fn enrollment_filter(binding: &Federation, user: &str) -> Document {
    doc! {"_id": enrollment_key(&binding.issuer, &binding.subject), "user_id": user,
    "revision": &binding.enrollment_revision, "issuer": &binding.issuer, "subject": &binding.subject}
}

pub async fn fence_local_admission(
    db: &Database,
    txn: &mut mongodb::ClientSession,
    user: &str,
    mfa_enabled: bool,
    binding: &Federation,
) -> AppResult<()> {
    super::erasure_admission::fence_in_session(db, user, txn).await?;
    if enrollments(db)
        .update_one(
            enrollment_filter(binding, user),
            doc! {"$inc": {"issuance_fence": 1_i64}},
        )
        .session(&mut *txn)
        .await?
        .matched_count
        != 1
    {
        return Err(provider::denied());
    }
    let mut filter = provider::active_person(user);
    filter.insert("mfa_enabled", mfa_enabled);
    if db
        .collection::<Document>(USERS)
        .update_one(filter, doc! {"$inc": {"browser_sso_issuance_fence": 1_i64}})
        .session(txn)
        .await?
        .matched_count
        != 1
    {
        return Err(provider::denied());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Status {
    active: bool,
}

pub async fn assure_grant(
    state: &AppState,
    user: &str,
    binding: &Federation,
    always: bool,
) -> AppResult<bson::DateTime> {
    let upstream = state
        .config
        .browser_sso
        .upstream
        .as_ref()
        .filter(|upstream| {
            upstream.issuer == binding.issuer && upstream.client_id == binding.client_id
        })
        .ok_or_else(provider::denied)?;
    let db = super::transaction_service::durable_database(&state.db);
    if enrollments(&db)
        .find_one(enrollment_filter(binding, user))
        .await?
        .is_none()
    {
        return Err(provider::denied());
    }
    let checked_at = bson::DateTime::now();
    if !always
        && binding.checked_at <= checked_at
        && checked_at.timestamp_millis() - binding.checked_at.timestamp_millis()
            < (upstream.status_max_age_secs as i64) * 1000
    {
        return Ok(binding.checked_at);
    }
    let (token_endpoint, _) = metadata(upstream).await?;
    let endpoint = token_endpoint
        .join(provider::STATUS_PATH)
        .map_err(|_| AppError::OAuthAuthorityUnavailable)?;
    let response = upstream
        .http
        .post(endpoint)
        .form(&[
            ("client_id", upstream.client_id.as_str()),
            ("client_secret", upstream.client_secret.as_str()),
            ("grant", binding.grant.as_str()),
        ])
        .send()
        .await
        .map_err(|_| AppError::OAuthAuthorityUnavailable)?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err(provider::denied());
    }
    if !bounded_json::<Status>(response).await?.active {
        return Err(provider::denied());
    }
    Ok(checked_at)
}

#[derive(Clone)]
pub(crate) struct FederatedBrowserSession;

pub async fn authorize_session(
    state: &AppState,
    session: &Session,
    binding: &Federation,
    method: &axum::http::Method,
    path: &str,
    upgrade: bool,
) -> AppResult<()> {
    use axum::http::Method;
    // Logout must continue to work when the issuer is unavailable.
    if *method == Method::POST && path == "/api/v1/auth/logout" {
        return Ok(());
    }
    // Opt in audited synchronous routes. An implicit allow on new routes
    // could create credentials, subscriptions or deferred work.
    if upgrade
        || *method != Method::GET
        || !matches!(
            path,
            "/api/v1/users/me"
                | "/api/v1/users/me/authorization"
                | "/api/v1/sessions"
                | "/api/v1/services"
                | "/api/v1/keys"
                | "/api/v1/user-services"
                | "/api/v1/catalog"
                | "/api/v1/nodes"
                | "/api/v1/orgs"
                | "/api/v1/users/me/preferences/analytics"
                | "/api/v1/assistant/conversations"
                | "/api/v1/assistant/connections"
                | "/api/v1/assistant/models"
                | "/api/v1/assistant/settings"
                | "/api/v1/users/me/consents"
                | "/api/v1/notifications/settings"
        )
    {
        return Err(AppError::Forbidden(
            "Sign in directly to use this operation".into(),
        ));
    }
    let checked = assure_grant(state, &session.user_id, binding, false).await?;
    if checked > binding.checked_at {
        let changed = state.db.collection::<Session>(SESSIONS).update_one(
            doc! {"_id": &session.id, "revoked": false, "expires_at": {"$gt": bson::DateTime::now()}},
            doc! {"$max": {"federation.checked_at": checked}},
        ).await?;
        if changed.matched_count != 1 {
            return Err(provider::denied());
        }
    }
    Ok(())
}

pub async fn create_session(
    state: &AppState,
    user: &str,
    ip: Option<&str>,
    agent: Option<&str>,
    transaction: &mut mongodb::ClientSession,
    mfa_assured: bool,
    binding: &Federation,
) -> AppResult<token_service::IssuedSession> {
    fence_local_admission(&state.db, transaction, user, mfa_assured, binding).await?;
    let session = token_service::create_browser_session(
        &state.db,
        user,
        ip,
        agent,
        Some(&mut *transaction),
        mfa_assured,
        None,
        true,
    )
    .await?;
    attach_binding(
        &state.db,
        SESSIONS,
        &session.session_id,
        binding,
        transaction,
    )
    .await?;
    Ok(session)
}

pub async fn attach_binding(
    db: &Database,
    collection: &str,
    id: &str,
    binding: &Federation,
    transaction: &mut mongodb::ClientSession,
) -> AppResult<()> {
    let binding = bson::to_document(binding)
        .map_err(|_| AppError::Internal("Invalid federation binding".into()))?;
    let result = db
        .collection::<Document>(collection)
        .update_one(doc! {"_id": id}, doc! {"$set": {"federation": binding}})
        .session(transaction)
        .await?;
    if result.matched_count != 1 {
        return Err(provider::denied());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_destination_canonicalizes_and_rejects_authority_and_auth_paths() {
        let base = "https://staging.example.test:8443";
        for allowed in [
            "/services?view=connected",
            "https://staging.example.test:8443/services?view=connected",
        ] {
            assert_eq!(
                safe_destination(base, Some(allowed)).as_deref(),
                Some("/services?view=connected")
            );
        }
        for rejected in [
            "//other.example.test/",
            "https://staging.example.test/services",
            "/%2e%2e/api/v1/auth/logout",
            "/oauth/authorize",
            "/login?return_to=/services",
        ] {
            assert!(safe_destination(base, Some(rejected)).is_none());
        }
    }

    #[test]
    fn signed_restricted_assertion_requires_issuer_audience_nonce_and_access_token() {
        let issuer = "https://issuer.example.test";
        let subject = Uuid::new_v4();
        let audience = Uuid::new_v4().to_string();
        let nonce = generate_random_token();
        let other_nonce = generate_random_token();
        let access = "nyx_sso_ui_opaque-credential";
        let signing_keys = crate::test_utils::cached_test_jwt_keys();
        let tokens = provider::RestrictedTokens {
            access_token: access.into(),
            token_type: "Bearer".into(),
            expires_in: 120,
            id_token: crate::crypto::jwt::generate_browser_sso_id_token(
                &signing_keys,
                issuer,
                &subject,
                &audience,
                &nonce,
                access,
                120,
            )
            .unwrap(),
            scope: "openid".into(),
            federation_grant: generate_random_token(),
        };
        let keys = || {
            serde_json::from_value::<CoreJsonWebKeySet>(serde_json::json!({
                "keys": [crate::test_utils::cached_test_jwk()],
            }))
            .unwrap()
        };
        assert_eq!(
            verify_id_token(&tokens, keys(), issuer, &audience, &nonce).unwrap(),
            subject.to_string()
        );
        assert!(
            verify_id_token(
                &tokens,
                keys(),
                "https://other.example.test",
                &audience,
                &nonce
            )
            .is_err()
        );
        assert!(verify_id_token(&tokens, keys(), issuer, "other-client", &nonce).is_err());
        assert!(verify_id_token(&tokens, keys(), issuer, &audience, &other_nonce).is_err());
        let tokens = provider::RestrictedTokens {
            access_token: "unbound-token".into(),
            ..tokens
        };
        assert!(verify_id_token(&tokens, keys(), issuer, &audience, &nonce).is_err());
    }
}
