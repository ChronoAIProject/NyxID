//! First-party Workspaces authority. No OAuth grant, credential store or worker identity.
use std::time::Duration;

use bson::doc;
use chrono::Utc;
use guild_client::contract::ids::RuntimeId;
use jsonwebtoken::{Algorithm, Header, Validation};
use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    feature_flag_service, oauth_token_authority_service::AUTHORITY_READ_BUDGET, session_authority,
};
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{oauth_client::OauthClient, session, user},
    mw::auth::{AuthUser, require_first_party_human},
};

const PREFIX: &str = "nyxid-workspaces-";
pub(crate) const TOKEN_TYPE: &str = "nyxid-workspaces+jwt";
const PURPOSE: &str = "assistant_workspaces";
const LIFETIME: i64 = 300;

pub fn reserved(id: &str) -> bool {
    id.starts_with(PREFIX)
}

pub fn ordinary_client(id: &str) -> AppResult<()> {
    if reserved(id) {
        return Err(AppError::AuthenticationFailed(
            "Invalid client credentials".into(),
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct Config {
    base: String,
    client_id: String,
    introspector: String,
    answer_client: Option<String>,
    request_client: Option<String>,
    request_operator_role: Option<String>,
    operator_role: Option<String>,
    cma_runtime: Option<RuntimeId>,
    http: reqwest::Client,
    // Per configured address. A version never conveys user authority.
    contract: std::sync::Arc<
        tokio::sync::Mutex<Option<(std::time::Instant, operations::contract::Support)>>,
    >,
}

impl Config {
    pub fn from_env(worker: Option<&super::guild::Config>) -> Option<Self> {
        let worker = worker?;
        let mut config = Self::new(
            worker.url.as_str(),
            std::env::var("GUILD_WORKSPACES_CLIENT_ID").ok()?,
            std::env::var("GUILD_INTROSPECTION_CLIENT_ID").ok()?,
        )?;
        let confirmation_client = |name| {
            std::env::var(name).ok().filter(|id| {
                id != &config.client_id
                    && id.strip_prefix(PREFIX).is_some_and(|s| {
                        (1..=64).contains(&s.len())
                            && s.bytes()
                                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
                    })
            })
        };
        config.answer_client = confirmation_client("GUILD_ANSWER_CLIENT_ID");
        config.request_client = confirmation_client("GUILD_REQUEST_CLIENT_ID")
            .filter(|id| Some(id) != config.answer_client.as_ref());
        config.request_operator_role = Self::role("GUILD_REQUEST_OPERATOR_ROLE");
        config.operator_role = Self::erasure_operator_role();
        config.cma_runtime = std::env::var("GUILD_CMA_RUNTIME_ID")
            .ok()
            .filter(|id| id != &worker.runtime_id)
            .and_then(|id| RuntimeId::try_from(id).ok());
        Some(config)
    }

    pub(super) fn erasure_operator_role() -> Option<String> {
        Self::role("GUILD_ERASURE_OPERATOR_ROLE")
    }

    fn role(name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|role| {
            (1..=64).contains(&role.len())
                && role
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
    }

    #[cfg(test)]
    pub(crate) fn for_test(base: &str) -> Self {
        Self::new(base, "nyxid-workspaces-web".into(), "receiver".into()).unwrap()
    }

    #[cfg(test)]
    pub(crate) fn with_answers(mut self) -> Self {
        self.answer_client = Some("nyxid-workspaces-answers".into());
        self
    }

    fn new(base: &str, client_id: String, introspector: String) -> Option<Self> {
        let valid = |id: &str| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        };
        let suffix = client_id.strip_prefix(PREFIX)?;
        if !valid(suffix) || suffix.len() > 64 || !valid(&introspector) || reserved(&introspector) {
            return None;
        }
        Some(Self {
            base: base.trim_end_matches('/').to_owned(),
            client_id,
            introspector,
            answer_client: None,
            request_client: None,
            request_operator_role: None,
            operator_role: None,
            cma_runtime: None,
            contract: Default::default(),
            http: Self::http_client().ok()?,
        })
    }

    fn http_client() -> reqwest::Result<reqwest::Client> {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(3))
            .read_timeout(Duration::from_secs(45))
            .build()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Confirmation {
    Answer(setup::answer::Details),
    Request(#[serde(deserialize_with = "setup::requests::read_details")] setup::requests::Details),
}

// Deliberately lacks scope. Even an older ordinary Claims reader fails closed.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Claims {
    iss: String,
    aud: String,
    pub sub: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sid: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delegated: Option<bool>,
    pub client_id: String,
    pub iat: i64,
    pub exp: i64,
    jti: Uuid,
    pub token_type: String,
    purpose: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) roles: Option<[String; 1]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) authorization_details: Option<[Confirmation; 1]>,
}

#[derive(Clone, Copy)]
pub(crate) struct Person {
    user: Uuid,
    sid: Uuid,
}

fn refused() -> AppError {
    AppError::Forbidden("Workspaces access requires a live personal session".into())
}

struct DisplayName(Option<String>);

impl Person {
    pub(crate) fn authenticated(auth: &AuthUser) -> AppResult<Self> {
        require_first_party_human(auth)?;
        Ok(Self {
            user: auth.user_id,
            sid: auth.session_id.ok_or_else(refused)?,
        })
    }

    // Only check drain at the start of an operation. Already admitted
    // directory batches must still be able to revalidate the session.
    async fn admit(self, state: &AppState) -> AppResult<()> {
        if state.shutdown.is_draining() {
            // Preserve a real denial even when this replica is draining.
            self.check(state).await?;
            return Err(AppError::OAuthAuthorityUnavailable);
        }
        Ok(())
    }

    async fn live(
        self,
        state: &AppState,
        require_workspaces: bool,
    ) -> AppResult<Option<DisplayName>> {
        use futures::TryStreamExt;
        use mongodb::options::{ReadConcern, ReadPreference, SelectionCriteria};
        #[derive(Deserialize)]
        struct Authority {
            person: user::User,
            session: session::Session,
            #[serde(default)]
            flags: Vec<feature_flag_service::ScopedOverride>,
        }

        if require_workspaces && state.workspaces.is_none() {
            return Ok(None);
        }
        let id = self.user.to_string();
        let session = session_authority::authenticated(doc! {
            "_id": self.sid.to_string(), "user_id": &id, "revoked": false,
            "expires_at": {"$gt": bson::DateTime::now()},
        });
        // Anchor the linearizable read on a unique person. Keep the session
        // purpose and assurance checks shared with browser authentication.
        let mut pipeline = vec![
            doc! {"$match":{"_id":&id,"is_active":true,"platform_personal_deleting":{"$ne":true}}},
            doc! {"$project":{"person":"$$ROOT"}},
            doc! {"$lookup":{"from":session::COLLECTION_NAME,"pipeline":[{"$match":session}],"as":"session"}},
            doc! {"$unwind":"$session"},
        ];
        let keys = &[feature_flag_service::WORKSPACES_FLAG_KEY];
        if require_workspaces {
            pipeline.push(doc! {"$lookup":{
                "from":crate::models::feature_flag_override::COLLECTION_NAME,
                "pipeline":feature_flag_service::scoped_overrides(&id,keys)?,
                "as":"flags"
            }});
        }
        let read = async {
            state
                .db
                .collection::<user::User>(user::COLLECTION_NAME)
                .aggregate(pipeline)
                .read_concern(ReadConcern::linearizable())
                .selection_criteria(SelectionCriteria::ReadPreference(ReadPreference::Primary))
                .max_time(AUTHORITY_READ_BUDGET)
                .with_type::<Authority>()
                .await?
                .try_next()
                .await
        };
        let Some(Authority {
            person,
            session,
            flags,
        }) = tokio::time::timeout(AUTHORITY_READ_BUDGET + Duration::from_millis(250), read)
            .await
            .map_err(|_| {
                tracing::warn!(reason = "timeout", "Workspaces sign-in check failed");
                AppError::OAuthAuthorityUnavailable
            })?
            .map_err(|_| {
                tracing::warn!(reason = "read_failed", "Workspaces sign-in check failed");
                AppError::OAuthAuthorityUnavailable
            })?
        else {
            return Ok(None);
        };
        if !person.user_type.is_person()
            || session.expires_at <= Utc::now()
            || (person.mfa_enabled && !session_authority::satisfies_mfa(&session))
            || (require_workspaces
                && feature_flag_service::resolve_scoped_overrides(&id, keys, flags).is_empty())
        {
            return Ok(None);
        }
        Ok(Some(DisplayName(
            person.display_name.filter(|name| !name.trim().is_empty()),
        )))
    }

    async fn check(self, state: &AppState) -> AppResult<DisplayName> {
        tokio::time::timeout(Duration::from_secs(5), self.live(state, true))
            .await
            .map_err(|_| AppError::OAuthAuthorityUnavailable)??
            .ok_or_else(refused)
    }

    pub(super) fn is_subject(self, id: &str) -> bool {
        self.user.to_string() == id
    }

    pub(super) async fn revalidate(self, state: &AppState) -> AppResult<()> {
        self.check(state).await.map(|_| ())
    }

    async fn mint(self, state: &AppState) -> AppResult<Zeroizing<String>> {
        let DisplayName(name) = self.check(state).await?;
        let config = state.workspaces.as_ref().ok_or_else(refused)?;
        let iat = Utc::now().timestamp();
        let claims = Claims {
            iss: state.config.jwt_issuer.clone(),
            aud: state.config.jwt_audience().to_owned(),
            sub: self.user.to_string(),
            name,
            sid: Some(self.sid),
            delegated: None,
            client_id: config.client_id.clone(),
            iat,
            exp: iat + LIFETIME,
            jti: Uuid::new_v4(),
            token_type: "access".into(),
            purpose: PURPOSE.into(),
            roles: None,
            authorization_details: None,
        };
        sign(state, &claims)
    }

    async fn bearer(self, state: &AppState) -> AppResult<HeaderValue> {
        secret_header(self.mint(state).await?)
    }
}

fn confirmation_claims(
    state: &AppState,
    owner: &str,
    client: String,
    purpose: &str,
    detail: Confirmation,
) -> Claims {
    let iat = Utc::now().timestamp();
    Claims {
        iss: state.config.jwt_issuer.clone(),
        aud: state.config.jwt_audience().to_owned(),
        sub: owner.to_owned(),
        name: None,
        sid: None,
        delegated: Some(true),
        client_id: client,
        iat,
        exp: iat + 60,
        jti: Uuid::new_v4(),
        token_type: "access".into(),
        purpose: purpose.into(),
        roles: None,
        authorization_details: Some([detail]),
    }
}

fn sign(state: &AppState, claims: &Claims) -> AppResult<Zeroizing<String>> {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(state.jwt_keys.kid.clone());
    header.typ = Some(TOKEN_TYPE.into());
    jsonwebtoken::encode(&header, claims, &state.jwt_keys.encoding)
        .map(Zeroizing::new)
        .map_err(|_| AppError::OAuthAuthorityUnavailable)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ShareReturn {
    client_id: String,
    return_to: String,
}

#[derive(Serialize)]
pub(crate) struct ReturnLink {
    client_name: String,
    return_to: String,
}

// This local read works even when the person cannot use Workspaces. It
// grants no workspace authority and never follows the supplied address.
pub(crate) async fn share_return(
    state: &AppState,
    person: Person,
    request: Option<ShareReturn>,
) -> Result<Option<ReturnLink>, operations::Error> {
    use super::oauth_service;
    use operations::Error;
    if state.shutdown.is_draining() {
        return Err(Error::Unavailable);
    }
    let limit = crate::mw::rate_limit::PerKeyRateLimiter::with_db(
        state.db.clone(),
        "workspace_share_return",
        30,
        60,
    );
    if !limit.check_shared(&person.user.to_string()).await? {
        return Err(Error::Busy);
    }
    if person.live(state, false).await?.is_none() {
        return Err(Error::Refused);
    }
    let Some(ShareReturn {
        client_id,
        return_to,
    }) = request
    else {
        return Ok(None);
    };
    // Reject unsafe input before the OAuth rejection logger sees a caller-supplied ID.
    if client_id.is_empty() || oauth_service::validate_redirect_uri_scheme(&return_to).is_err() {
        return Ok(None);
    }
    let Ok(client) = oauth_service::validate_client(&state.db, &client_id, &return_to).await else {
        return Ok(None);
    };
    // OAuth permits some public clients to vary loopback ports. Sharing
    // only offers an address copied verbatim from the active registration.
    Ok(client
        .redirect_uris
        .into_iter()
        .find(|uri| uri == &return_to)
        .map(|return_to| ReturnLink {
            client_name: client.client_name,
            return_to,
        }))
}

fn secret_header(token: Zeroizing<String>) -> AppResult<HeaderValue> {
    // Header clones share one allocation, cleared when the transport drops it.
    struct Secret(Zeroizing<Vec<u8>>);
    impl AsRef<[u8]> for Secret {
        fn as_ref(&self) -> &[u8] {
            self.0.as_slice()
        }
    }
    let mut buf = Zeroizing::new(Vec::with_capacity(7 + token.len()));
    buf.extend_from_slice(b"Bearer ");
    buf.extend_from_slice(token.as_bytes());
    let mut header = HeaderValue::from_maybe_shared(bytes::Bytes::from_owner(Secret(buf)))
        .map_err(|_| AppError::OAuthAuthorityUnavailable)?;
    header.set_sensitive(true);
    Ok(header)
}

pub(crate) fn is_profile(token: &str) -> bool {
    jsonwebtoken::decode_header(token).is_ok_and(|h| h.typ.as_deref() == Some(TOKEN_TYPE))
}

pub(crate) async fn introspect(
    state: &AppState,
    caller: &OauthClient,
    token: &str,
) -> AppResult<Option<Claims>> {
    let Some(config) = &state.workspaces else {
        return Ok(None);
    };
    if caller.id != config.introspector || caller.client_type != "confidential" || !caller.is_active
    {
        return Ok(None);
    }
    let Ok(key) = state.jwt_keys.decoding_key(token) else {
        return Ok(None);
    };
    let mut policy = Validation::new(Algorithm::RS256);
    policy.set_issuer(&[&state.config.jwt_issuer]);
    policy.set_audience(&[state.config.jwt_audience()]);
    policy.leeway = 0;
    let Ok(data) = jsonwebtoken::decode::<Claims>(token, key, &policy) else {
        return Ok(None);
    };
    let c = data.claims;
    let Ok(user) = Uuid::parse_str(&c.sub) else {
        return Ok(None);
    };
    let now = Utc::now().timestamp();
    if data.header.typ.as_deref() != Some(TOKEN_TYPE)
        || c.token_type != "access"
        || c.iat > now
        || c.exp <= now
        || c.exp.saturating_sub(c.iat) > LIFETIME
    {
        return Ok(None);
    }
    if c.roles.is_some() {
        if c.client_id != config.client_id
            || c.authorization_details.is_some()
            || !Box::pin(operations::erasure::introspect(state, &c, user)).await?
        {
            return Ok(None);
        }
        if state.shutdown.is_draining() {
            return Err(AppError::OAuthAuthorityUnavailable);
        }
        return Ok((c.exp > Utc::now().timestamp()).then_some(c));
    }
    if let Some([detail]) = &c.authorization_details {
        if c.delegated != Some(true)
            || c.sid.is_some()
            || c.name.is_some()
            || c.exp.saturating_sub(c.iat) > 60
        {
            return Ok(None);
        }
        match detail {
            Confirmation::Answer(_)
                if c.purpose == setup::answer::PURPOSE
                    && config.answer_client.as_ref() == Some(&c.client_id)
                    && Box::pin(setup::answer::confirmed(state, &c)).await? => {}
            Confirmation::Request(request)
                if c.purpose == setup::requests::PURPOSE
                    && config.request_client.as_ref() == Some(&c.client_id)
                    && Box::pin(setup::requests::confirmed(state, &c.sub, request)).await? => {}
            _ => return Ok(None),
        }
        if state.shutdown.is_draining() {
            return Err(AppError::OAuthAuthorityUnavailable);
        }
        return Ok((c.exp > Utc::now().timestamp()).then_some(c));
    }
    if c.client_id != config.client_id {
        return Ok(None);
    }
    // A delegated read has no human session. Never accept a delegated profile
    // with a missing or contradictory marker.
    if matches!(
        c.purpose.as_str(),
        operations::delegated::RECURRING
            | operations::delegated::FACTS
            | operations::delegated::ASK_NOTICE
    ) {
        if c.sid.is_some()
            || c.delegated != Some(true)
            || c.name.is_some()
            || c.exp.saturating_sub(c.iat) > operations::delegated::TTL
        {
            return Ok(None);
        }
        let active = if c.purpose == operations::delegated::ASK_NOTICE {
            super::guild::notices::enabled(&state.db, &c.sub).await?
        } else {
            operations::delegated::active(&state.db, &c.sub).await?
        };
        if !active {
            return Ok(None);
        }
        if state.shutdown.is_draining() {
            return Err(AppError::OAuthAuthorityUnavailable);
        }
        return Ok((c.exp > Utc::now().timestamp()).then_some(c));
    }
    let (PURPOSE, None, Some(sid)) = (c.purpose.as_str(), c.delegated, c.sid) else {
        return Ok(None);
    };
    let person = Person { user, sid };
    let draining = state.shutdown.is_draining();
    match person.check(state).await {
        Ok(_) if c.exp <= Utc::now().timestamp() => Ok(None),
        Ok(_) if draining => Err(AppError::OAuthAuthorityUnavailable),
        Ok(_) => Ok(Some(c)),
        Err(AppError::Forbidden(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) mod operations;
#[cfg(test)]
pub(crate) async fn supports_current_contract(state: &AppState) -> bool {
    operations::contract::available(state).await
}
pub(crate) mod setup;
mod spending;
pub(crate) mod stream;

#[cfg(test)]
mod tests;
