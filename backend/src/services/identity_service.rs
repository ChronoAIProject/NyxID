use bson::{Document, doc};
use chrono::Utc;
use jsonwebtoken::{Algorithm, Header, encode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::models::default_request_header::SecretHeaders;

use crate::config::AppConfig;
use crate::crypto::jwt::JwtKeys;
use crate::errors::{AppError, AppResult};
use crate::models::downstream_service::{
    COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
};
use crate::models::oauth_client::COLLECTION_NAME as OAUTH_CLIENTS;
use crate::models::service_account::ServiceAccount;
use crate::models::user::User;
use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
use crate::mw::auth::{AuthMethod, AuthUser};
use crate::services::assistant_acknowledgement_service::ChatAuthority;
use crate::services::node_routing_service::NodeRoute;
use crate::services::org_agent_service::RequestAccess;
use crate::services::proxy_service::{self, ProxyTarget};

/// Sign the delegation token with the downstream's canonical catalog identity.
///
/// UserService slugs may be disambiguated aliases, while downstream services
/// validate `act.sub` against the catalog service they implement. Custom and
/// legacy services have no separate catalog identity and keep their own slug.
pub fn generate_proxy_delegation_token(
    keys: &crate::crypto::jwt::JwtKeys,
    config: &crate::config::AppConfig,
    user_id: &uuid::Uuid,
    scope: &str,
    service_slug: &str,
    catalog_service_slug: Option<&str>,
    restrictions: Option<&crate::crypto::jwt::TokenRestrictionClaims>,
) -> AppResult<Zeroizing<String>> {
    let acting_service_slug = catalog_service_slug.unwrap_or(service_slug);

    crate::crypto::jwt::generate_delegated_access_token(
        keys,
        config,
        user_id,
        scope,
        acting_service_slug,
        crate::crypto::jwt::MCP_DELEGATION_TOKEN_TTL_SECS,
        restrictions,
    )
    .map(Zeroizing::new)
}

/// A propagation principal — a human user OR a service account — reduced to the
/// fields the identity path needs (subject, optional email/name, and the role/
/// group ids used for RBAC). Lets identity headers and the identity assertion be
/// built for either principal type without assuming a `users` document exists.
pub struct Principal {
    is_org: bool,
    pub id: String,
    pub email: Option<String>,
    pub display_name: Option<String>,
    pub role_ids: Vec<String>,
    pub group_ids: Vec<String>,
}

impl From<&User> for Principal {
    fn from(u: &User) -> Self {
        Self {
            is_org: u.user_type.is_org(),
            id: u.id.clone(),
            email: Some(u.email.clone()),
            display_name: u.display_name.clone(),
            role_ids: u.role_ids.clone(),
            group_ids: u.group_ids.clone(),
        }
    }
}

impl From<&ServiceAccount> for Principal {
    fn from(sa: &ServiceAccount) -> Self {
        Self {
            is_org: false,
            id: sa.id.clone(),
            email: None, // service accounts have no email
            display_name: Some(sa.name.clone()),
            role_ids: sa.role_ids.clone(),
            group_ids: Vec::new(), // no group membership for service accounts
        }
    }
}

/// The caller is distinct from the existing subject whose profile and RBAC
/// are propagated. A delegation without a verified key carries no key facts.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "principal_kind", rename_all = "snake_case")]
pub enum PrincipalClaims {
    Person {
        #[serde(skip_serializing_if = "Option::is_none")]
        client_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_session: Option<String>,
    },
    ServiceAccount,
    Agent {
        #[serde(skip_serializing_if = "Option::is_none")]
        api_key_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        owner_sub: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        org_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
        // An ordinary key has no invocation context. Only a verified chat
        // may name a turn, which the issuer checks again at exchange.
        #[serde(skip_serializing_if = "Option::is_none")]
        owner_turn: Option<String>,
    },
}

pub(crate) struct RequestToken<'a> {
    pub jti: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub oauth_client_id: Option<&'a str>,
    pub acting_client_id: Option<&'a str>,
}

pub(super) fn session_reference(sid: &str) -> Option<String> {
    super::audit_service::keyed_fingerprint(
        super::audit_service::audit_chain_hmac_key(),
        b"caller-owner-session-v1",
        sid.as_bytes(),
    )
}

impl PrincipalClaims {
    pub fn person() -> Self {
        Self::Person {
            client_id: None,
            owner_session: None,
        }
    }

    pub fn from_auth(auth: &AuthUser) -> Self {
        Self::for_request(
            &auth.auth_method,
            &auth.user_id.to_string(),
            auth.api_key_id.as_deref(),
            auth.assistant_chat.as_deref(),
            auth.org_agent_access.as_deref(),
            RequestToken {
                jti: auth.token_jti.as_deref(),
                session_id: auth.session_id.map(|id| id.to_string()).as_deref(),
                oauth_client_id: auth.oauth_client_id.as_deref(),
                acting_client_id: auth.acting_client_id.as_deref(),
            },
        )
    }

    pub(crate) fn for_request(
        method: &AuthMethod,
        subject: &str,
        key_id: Option<&str>,
        chat: Option<&ChatAuthority>,
        access: Option<&RequestAccess>,
        token: RequestToken<'_>,
    ) -> Self {
        if token
            .jti
            .and_then(super::oauth_broker_service::caller::binding_hash)
            .is_some()
        {
            return Self::delegated();
        }
        let mut principal = Self::authenticated(method, subject, key_id, chat, access);
        if let Self::Person {
            client_id,
            owner_session,
        } = &mut principal
            && token.acting_client_id.is_none()
        {
            match token.oauth_client_id {
                Some(id) if *method == AuthMethod::AccessToken && !id.trim().is_empty() => {
                    *client_id = Some(id.to_owned());
                }
                None => *owner_session = token.session_id.and_then(session_reference),
                _ => {}
            }
        }
        principal
    }

    pub fn authenticated(
        method: &AuthMethod,
        subject: &str,
        key_id: Option<&str>,
        chat: Option<&ChatAuthority>,
        access: Option<&RequestAccess>,
    ) -> Self {
        match method {
            AuthMethod::ServiceAccount => Self::ServiceAccount,
            AuthMethod::Delegated => Self::delegated(),
            AuthMethod::Session | AuthMethod::AccessToken
                if chat.is_none() && key_id.is_none() && access.is_none() =>
            {
                Self::person()
            }
            _ => {
                let Some(key_id) = key_id.filter(|id| !id.is_empty()) else {
                    return Self::delegated();
                };
                if chat.is_some_and(|c| c.user_id != subject || c.api_key_id != key_id) {
                    return Self::delegated();
                }
                let binding = chat.and_then(|c| c.org_agent_access.as_deref()).or(access);
                if binding.is_some_and(|a| !a.matches(subject, a.owner())) {
                    return Self::delegated();
                }
                // A shared personal specialist also has an access snapshot.
                // Its owner is a person even when membership grants the share.
                let mut principal = Self::key(
                    key_id,
                    binding.map_or(subject, RequestAccess::owner),
                    binding
                        .filter(|a| a.shared().is_none())
                        .map(RequestAccess::owner),
                    chat.map(|c| c.agent_id.as_str()),
                );
                if matches!(method, AuthMethod::ApiKey)
                    && let Self::Agent { owner_turn, .. } = &mut principal
                    && let Some(chat) =
                        chat.filter(|c| super::assistant_workspaces::setup::private_owner(c))
                {
                    owner_turn.clone_from(&chat.turn_id);
                }
                principal
            }
        }
    }

    /// Internal model requests have already fenced this exact thread, key and turn.
    pub fn for_turn(
        row: &crate::models::assistant_conversation::AssistantConversation,
        access: Option<&RequestAccess>,
    ) -> Self {
        let org = access
            .filter(|a| a.shared().is_none())
            .map(RequestAccess::owner)
            .or_else(|| super::org_agent_service::ordinary_member_org(row));
        Self::key(
            &row.credential_api_key_id,
            org.or(row.agent_owner_id.as_deref())
                .unwrap_or(&row.user_id),
            org,
            row.agent_id.as_deref(),
        )
    }

    pub fn delegated() -> Self {
        Self::Agent {
            api_key_id: None,
            owner_sub: None,
            org_id: None,
            agent_id: None,
            owner_turn: None,
        }
    }

    pub fn key(key: &str, owner: &str, org: Option<&str>, agent: Option<&str>) -> Self {
        if key.is_empty() || owner.is_empty() {
            return Self::delegated();
        }
        Self::Agent {
            api_key_id: Some(key.into()),
            owner_sub: Some(owner.into()),
            org_id: org.map(Into::into),
            agent_id: agent.filter(|id| !id.is_empty()).map(Into::into),
            owner_turn: None,
        }
    }

    fn for_subject(&self, subject: &Principal, include_client: bool) -> Box<Self> {
        if let Self::Person {
            client_id: Some(id),
            ..
        } = self
        {
            return Box::new(Self::Person {
                client_id: include_client.then(|| id.clone()),
                owner_session: None,
            });
        }
        let mut claims = self.clone();
        if subject.is_org
            && let Self::Agent {
                owner_sub: Some(owner),
                org_id,
                ..
            } = &mut claims
            && owner == &subject.id
        {
            *org_id = Some(subject.id.clone());
        }
        Box::new(claims)
    }
}

/// Short-lived identity assertion JWT claims.
#[derive(Debug, Serialize, Deserialize)]
pub struct IdentityAssertionClaims {
    pub sub: String,
    pub iss: String,
    pub aud: String,
    pub exp: i64,
    pub iat: i64,
    pub jti: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub nyx_service_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roles: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Vec<String>>,
    #[serde(flatten)]
    pub principal: Option<Box<PrincipalClaims>>,
}

/// SEC-M1: Sanitize a string for use as an HTTP header value.
///
/// Drops CR, LF, and NUL bytes to prevent CRLF injection. Printable ASCII
/// bytes are passed through unchanged, except `%` is escaped as `%25` so
/// percent-decoding round-trips unambiguously. All other bytes are encoded as
/// uppercase `%XX`, including UTF-8 multibyte sequences byte by byte.
///
/// The output is pure printable ASCII and is therefore safe to feed into
/// `reqwest::header::HeaderValue::from_str` and any HTTP/2 HPACK or HTTP/3
/// QPACK encoder, and round-trips through `HeaderValue::to_str` -- the
/// stricter check that today fails the WS proxy path on non-ASCII bytes.
///
/// This is the contract for every value passed to it: any current or future
/// caller emitting an HTTP header should funnel through here so wire-safety
/// holds across all proxy paths (direct HTTP, direct WS, node HTTP, node WS).
/// Downstream services should percent-decode `X-NyxID-User-Id`,
/// `X-NyxID-User-Email`, and `X-NyxID-User-Name` to recover the original
/// UTF-8 values.
fn sanitize_header_value(val: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";

    let mut out = String::with_capacity(val.len());
    for b in val.bytes() {
        match b {
            b'\r' | b'\n' | 0 => {}
            b'%' => out.push_str("%25"),
            0x20..=0x7E => out.push(b as char),
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

/// Build identity headers for a proxied request based on service configuration.
pub fn build_identity_headers(principal: &Principal, service: &DownstreamService) -> SecretHeaders {
    let mode = service.identity_propagation_mode.as_str();

    if mode == "none" {
        return SecretHeaders::default();
    }

    if !service.identity_include_user_id
        && !service.identity_include_email
        && !service.identity_include_name
    {
        tracing::warn!(
            service_id = %service.id,
            mode = %mode,
            "identity_propagation_mode is '{}' but all identity_include_* flags are false; \
             no user identity headers will be sent. Enable at least one include flag.",
            mode,
        );
    }

    let mut headers = SecretHeaders::default();

    if service.identity_include_user_id {
        headers.push((
            "X-NyxID-User-Id".to_string(),
            sanitize_header_value(&principal.id),
        ));
    }

    // Email is optional on the principal (service accounts have none).
    if service.identity_include_email
        && let Some(ref email) = principal.email
    {
        headers.push((
            "X-NyxID-User-Email".to_string(),
            sanitize_header_value(email),
        ));
    }

    if service.identity_include_name
        && let Some(ref name) = principal.display_name
    {
        headers.push(("X-NyxID-User-Name".to_string(), sanitize_header_value(name)));
    }

    headers
}

/// Generate a short-lived signed JWT identity assertion.
/// Used when service.identity_propagation_mode is "jwt" or "both".
///
/// Resolves the user's RBAC data (roles, groups, permissions) from the
/// database and includes them in the assertion. This allows downstream
/// services to make authorization decisions without calling back to NyxID.
pub async fn generate_identity_assertion(
    jwt_keys: &JwtKeys,
    config: &AppConfig,
    principal: &Principal,
    caller: &PrincipalClaims,
    service: &DownstreamService,
    db: &mongodb::Database,
) -> AppResult<Zeroizing<String>> {
    sign_identity_assertion(
        jwt_keys,
        config,
        principal,
        caller,
        service,
        &service.id,
        effective_audience(service),
        db,
    )
    .await
}

pub(super) fn effective_audience(service: &DownstreamService) -> &str {
    service
        .identity_jwt_audience
        .as_deref()
        .unwrap_or(&service.base_url)
}

/// Sign an identity assertion for the resolved destination of a proxied request.
///
/// The assertion names a catalog service only when the request goes to that
/// service. See `docs/SECURITY.md` ("Identity assertion destination").
#[allow(clippy::too_many_arguments)]
pub async fn generate_destination_identity_assertion(
    jwt_keys: &JwtKeys,
    config: &AppConfig,
    principal: &Principal,
    caller: &PrincipalClaims,
    target: &ProxyTarget,
    connection_id: Option<&str>,
    route: Option<&NodeRoute>,
    db: &mongodb::Database,
) -> AppResult<Zeroizing<String>> {
    let (service_id, audience) =
        destination_binding(db, config, &principal.id, target, connection_id, route).await?;
    sign_identity_assertion(
        jwt_keys,
        config,
        principal,
        caller,
        &target.service,
        &service_id,
        &audience,
        db,
    )
    .await
}

/// The `(nyx_service_id, aud)` pair that this destination may receive.
async fn destination_binding(
    db: &mongodb::Database,
    config: &AppConfig,
    subject: &str,
    target: &ProxyTarget,
    connection_id: Option<&str>,
    route: Option<&NodeRoute>,
) -> AppResult<(String, String)> {
    let service = &target.service;
    let configured = effective_audience(service);
    let unavailable =
        || AppError::Forbidden("This destination cannot receive an identity assertion".into());
    let own_route = proxy_service::route_owned_by(db, subject, route).await?;
    let Some(connection_id) = connection_id else {
        // No connection: the target was resolved from the catalog row itself.
        return if own_route {
            Ok((service.id.clone(), configured.to_owned()))
        } else {
            Err(unavailable())
        };
    };
    let connection = super::service_history::collection::<UserService>(db, USER_SERVICES)
        .find_one(doc! {"_id": connection_id, "is_active": true, "deleted_at": null})
        .await?
        .ok_or_else(unavailable)?;
    if connection.user_id == subject && own_route {
        return Ok((service.id.clone(), configured.to_owned()));
    }

    if route.is_none()
        && let Some(catalog_id) = connection.catalog_service_id.as_deref()
        && let Some(catalog) = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! {"_id": catalog_id})
            .await?
        && std::iter::once(&catalog.base_url)
            .chain(catalog.destination_targets.values())
            .any(|base| url_is_within(base, &target.base_url))
    {
        let audience = if configured == effective_audience(&catalog)
            || !audience_is_reserved(db, config, configured).await?
        {
            configured.to_owned()
        } else {
            effective_audience(&catalog).to_owned()
        };
        return Ok((catalog.id, audience));
    }

    // Any other destination is known by its own connection.
    let own_audience = connection
        .identity_jwt_audience
        .as_deref()
        .filter(|audience| !audience.is_empty())
        .unwrap_or(&target.base_url);
    let direct_destination = route.is_none() && own_audience == target.base_url;
    let audience = if direct_destination || !audience_is_reserved(db, config, own_audience).await? {
        own_audience.to_owned()
    } else {
        connection.id.clone()
    };
    Ok((connection.id, audience))
}

/// Same origin, and the same path or one below it.
fn url_is_within(base: &str, url: &str) -> bool {
    let (Ok(base), Ok(url)) = (url::Url::parse(base), url::Url::parse(url)) else {
        return false;
    };
    let base_path = base.path().trim_end_matches('/');
    base.origin().is_tuple()
        && base.origin() == url.origin()
        && url
            .path()
            .strip_prefix(base_path)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Whether an audience already identifies NyxID, a catalog service or an OAuth client.
async fn audience_is_reserved(
    db: &mongodb::Database,
    config: &AppConfig,
    audience: &str,
) -> AppResult<bool> {
    if config.accepted_jwt_audiences().contains(&audience)
        || config
            .accepted_base_urls()
            .any(|own| own.trim_end_matches('/') == audience.trim_end_matches('/'))
    {
        return Ok(true);
    }
    let catalog = db
        .collection::<Document>(DOWNSTREAM_SERVICES)
        .find_one(doc! {"$or": [
            {"_id": audience},
            {"identity_jwt_audience": audience},
            {"identity_jwt_audience": null, "base_url": audience},
        ]})
        .projection(doc! {"_id": 1})
        .await?;
    if catalog.is_some() {
        return Ok(true);
    }
    Ok(db
        .collection::<Document>(OAUTH_CLIENTS)
        .find_one(doc! {"_id": audience})
        .projection(doc! {"_id": 1})
        .await?
        .is_some())
}

#[allow(clippy::too_many_arguments)]
async fn sign_identity_assertion(
    jwt_keys: &JwtKeys,
    config: &AppConfig,
    principal: &Principal,
    caller: &PrincipalClaims,
    service: &DownstreamService,
    service_id: &str,
    audience: &str,
    db: &mongodb::Database,
) -> AppResult<Zeroizing<String>> {
    let now = Utc::now().timestamp();

    // Resolve RBAC from the principal's own role/group ids — works for both a
    // human user and a service account (single source of truth).
    let rbac =
        super::rbac_helpers::resolve_rbac_from_ids(db, &principal.role_ids, &principal.group_ids)
            .await?;

    let mut signed_principal = (service.identity_include_principal && service_id == service.id)
        .then(|| caller.for_subject(principal, service.identity_include_client));
    // Only the selected destination receives live caller evidence.
    if let Some(
        PrincipalClaims::Agent {
            owner_turn: evidence,
            ..
        }
        | PrincipalClaims::Person {
            owner_session: evidence,
            ..
        },
    ) = signed_principal.as_deref_mut()
        && evidence.is_some()
        && db
            .collection::<Document>(OAUTH_CLIENTS)
            .find_one(
                doc! {"caller_service_id":service_id,"client_key_renewal_enabled":true,
                "client_type":"confidential","is_active":true},
            )
            .projection(doc! {"_id":1})
            .await?
            .is_none()
    {
        *evidence = None;
    }
    let claims = IdentityAssertionClaims {
        sub: principal.id.clone(),
        iss: config
            .token_issuer(
                "service",
                &service.id,
                service.identity_token_issuer.as_deref(),
            )
            .to_owned(),
        aud: audience.to_string(),
        exp: now + 60, // 60-second lifetime
        iat: now,
        jti: Uuid::new_v4().to_string(),
        email: if service.identity_include_email {
            principal.email.clone()
        } else {
            None
        },
        name: if service.identity_include_name {
            principal.display_name.clone()
        } else {
            None
        },
        nyx_service_id: service_id.to_owned(),
        roles: Some(rbac.role_slugs),
        groups: Some(rbac.group_slugs),
        permissions: Some(rbac.permissions),
        principal: signed_principal,
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(jwt_keys.kid.clone());

    encode(&header, &claims, &jwt_keys.encoding)
        .map(Zeroizing::new)
        .map_err(|e| AppError::Internal(format!("Failed to encode identity assertion: {e}")))
}

#[cfg(test)]
pub(crate) async fn signed_test_claims(
    state: &crate::AppState,
    subject: &str,
    caller: &PrincipalClaims,
) -> serde_json::Value {
    let mut service = crate::test_utils::test_auto_connected_catalog_service();
    service.identity_propagation_mode = "jwt".into();
    service.identity_include_principal = true;
    let user = state
        .db
        .collection::<User>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! {"_id": subject})
        .await
        .unwrap()
        .unwrap();
    let token = generate_identity_assertion(
        &state.jwt_keys,
        &state.config,
        &Principal::from(&user),
        caller,
        &service,
        &state.db,
    )
    .await
    .unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("x-nyxid-identity-token", token.as_str().parse().unwrap());
    verified_assertion(state, &headers, effective_audience(&service))
}

#[cfg(test)]
pub(crate) fn node_headers(frame: &serde_json::Value) -> axum::http::HeaderMap {
    let mut headers = axum::http::HeaderMap::new();
    for (name, value) in frame["headers"].as_object().unwrap() {
        headers.append(
            name.parse::<axum::http::HeaderName>().unwrap(),
            value.as_str().unwrap().parse().unwrap(),
        );
    }
    headers
}

#[cfg(test)]
pub(crate) fn verified_assertion(
    state: &crate::AppState,
    headers: &axum::http::HeaderMap,
    audience: &str,
) -> serde_json::Value {
    let mut values = headers.get_all("x-nyxid-identity-token").iter();
    let token = values.next().expect("signed assertion").to_str().unwrap();
    assert!(values.next().is_none());
    let mut validation = jsonwebtoken::Validation::new(Algorithm::RS256);
    validation.set_audience(&[audience]);
    validation.set_issuer(&state.config.accepted_jwt_issuers());
    let claims =
        jsonwebtoken::decode::<serde_json::Value>(token, &state.jwt_keys.decoding, &validation)
            .unwrap()
            .claims;
    assert_eq!(
        claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(),
        60
    );
    assert!(Uuid::parse_str(claims["jti"].as_str().unwrap()).is_ok());
    claims
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::downstream_service::test_helpers::dummy_service;
    use chrono::Utc;

    fn make_user() -> User {
        User {
            execution_permission_enrollment: None,
            id: "user-123".to_string(),
            email: "alice@example.com".to_string(),
            password_hash: None,
            display_name: Some("Alice".to_string()),
            slug: None,
            avatar_url: None,
            email_verified: true,
            email_verification_token: None,
            email_verification_expires_at: None,
            password_reset_token: None,
            password_reset_expires_at: None,
            is_active: true,
            is_admin: false,
            is_operator: false,
            role_ids: vec![],
            group_ids: vec![],
            invite_code_id: None,
            mfa_enabled: false,
            social_provider: None,
            social_provider_id: None,
            user_type: crate::models::user::UserType::Person,
            primary_org_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            last_login_at: None,
            profile_config: Default::default(),
        }
    }

    fn make_sa() -> crate::models::service_account::ServiceAccount {
        crate::models::service_account::ServiceAccount {
            id: "sa-123".to_string(),
            name: "CI Bot".to_string(),
            description: None,
            client_id: "sa_client".to_string(),
            client_secret_hash: "hash".to_string(),
            platform_protected: false,
            catalog_scope_authorized: false,
            purpose: crate::models::service_account::ServiceAccountPurpose::General,
            curation_grant: None,
            credential_generation: 0,
            secret_prefix: "sas_1234".to_string(),
            role_ids: vec!["role-1".to_string()],
            allowed_scopes: "openid profile".to_string(),
            is_active: true,
            rate_limit_override: None,
            created_by: "admin-1".to_string(),
            owner_user_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            last_authenticated_at: None,
        }
    }

    #[test]
    fn service_account_principal_shape() {
        let principal = Principal::from(&make_sa());
        assert_eq!(principal.id, "sa-123");
        assert_eq!(principal.email, None); // service accounts have no email
        assert_eq!(principal.display_name.as_deref(), Some("CI Bot"));
        assert_eq!(principal.role_ids, vec!["role-1".to_string()]);
        assert!(principal.group_ids.is_empty()); // no group membership for SAs
    }

    #[test]
    fn person_principal_names_the_oauth_client() {
        let mut auth = crate::test_utils::test_auth_user(&Uuid::new_v4().to_string());
        auth.auth_method = AuthMethod::AccessToken;
        auth.oauth_client_id = Some("client-alpha".to_string());

        let claims = serde_json::to_value(PrincipalClaims::from_auth(&auth)).unwrap();

        assert_eq!(
            claims,
            serde_json::json!({
                "principal_kind": "person",
                "client_id": "client-alpha",
            })
        );
    }

    #[test]
    fn only_an_oauth_person_principal_names_a_client() {
        for method in [
            AuthMethod::Session,
            AuthMethod::ApiKey,
            AuthMethod::Relay,
            AuthMethod::ServiceAccount,
            AuthMethod::Delegated,
        ] {
            let mut auth = crate::test_utils::test_auth_user(&Uuid::new_v4().to_string());
            auth.auth_method = method;
            auth.oauth_client_id = Some("client-alpha".to_string());

            let claims = serde_json::to_value(PrincipalClaims::from_auth(&auth)).unwrap();
            assert!(claims.get("client_id").is_none(), "{claims}");
        }
    }

    #[test]
    fn person_without_an_oauth_client_keeps_the_existing_shape() {
        let legacy = r#"{"principal_kind":"person"}"#;
        let caller: PrincipalClaims = serde_json::from_str(legacy).unwrap();
        assert_eq!(serde_json::to_string(&caller).unwrap(), legacy);

        let mut auth = crate::test_utils::test_auth_user(&Uuid::new_v4().to_string());
        auth.auth_method = AuthMethod::AccessToken;
        for client in [None, Some(""), Some("  ")] {
            auth.oauth_client_id = client.map(str::to_owned);
            assert_eq!(
                serde_json::to_string(&PrincipalClaims::from_auth(&auth)).unwrap(),
                legacy
            );
        }
    }

    #[test]
    fn service_account_headers_omit_email_even_when_requested() {
        let mut svc = dummy_service();
        svc.identity_propagation_mode = "headers".to_string();
        svc.identity_include_user_id = true;
        svc.identity_include_email = true; // requested, but an SA has no email
        svc.identity_include_name = true;

        let headers = build_identity_headers(&Principal::from(&make_sa()), &svc);
        let names: Vec<&str> = headers.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"X-NyxID-User-Id"));
        assert!(!names.contains(&"X-NyxID-User-Email")); // no email header despite the include flag
        assert!(names.contains(&"X-NyxID-User-Name"));
        let id_header = headers
            .iter()
            .find(|(n, _)| n == "X-NyxID-User-Id")
            .unwrap();
        assert_eq!(id_header.1, "sa-123");
    }

    #[test]
    fn mode_none_returns_empty() {
        let user = make_user();
        let mut svc = dummy_service();
        svc.identity_propagation_mode = "none".to_string();
        let headers = build_identity_headers(&Principal::from(&user), &svc);
        assert!(headers.is_empty());
    }

    #[test]
    fn mode_headers_with_explicit_flags() {
        let user = make_user();
        let mut svc = dummy_service();
        svc.identity_propagation_mode = "headers".to_string();
        svc.identity_include_email = true;
        svc.identity_include_name = false;
        svc.identity_include_user_id = false;

        let headers = build_identity_headers(&Principal::from(&user), &svc);
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].0, "X-NyxID-User-Email");
        assert_eq!(headers[0].1, "alice@example.com");
    }

    #[test]
    fn mode_headers_all_flags_off_returns_empty() {
        let user = make_user();
        let mut svc = dummy_service();
        svc.identity_propagation_mode = "headers".to_string();
        svc.identity_include_email = false;
        svc.identity_include_name = false;
        svc.identity_include_user_id = false;

        // All flags off means no identity headers at runtime (a misconfiguration
        // that is caught by a warning log). The provisioning layer is responsible
        // for setting sensible defaults when copying from catalog.
        let headers = build_identity_headers(&Principal::from(&user), &svc);
        assert!(headers.is_empty());
    }

    #[test]
    fn mode_headers_selective_flags() {
        let user = make_user();
        let mut svc = dummy_service();
        svc.identity_propagation_mode = "headers".to_string();
        svc.identity_include_user_id = true;
        svc.identity_include_email = true;
        svc.identity_include_name = true;

        let headers = build_identity_headers(&Principal::from(&user), &svc);
        let names: Vec<&str> = headers.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"X-NyxID-User-Id"));
        assert!(names.contains(&"X-NyxID-User-Email"));
        assert!(names.contains(&"X-NyxID-User-Name"));
    }

    #[test]
    fn sanitizes_crlf_injection() {
        let mut user = make_user();
        user.email = "alice@example.com\r\nX-Injected: yes".to_string();

        let mut svc = dummy_service();
        svc.identity_propagation_mode = "headers".to_string();
        svc.identity_include_email = true;

        let headers = build_identity_headers(&Principal::from(&user), &svc);
        let email_header = headers
            .iter()
            .find(|(n, _)| n == "X-NyxID-User-Email")
            .unwrap();
        assert!(!email_header.1.contains('\r'));
        assert!(!email_header.1.contains('\n'));
    }

    #[test]
    fn sanitizes_non_ascii_display_name_to_percent_encoded() {
        let mut user = make_user();
        user.display_name = Some("赵奕旗".to_string());

        let mut svc = dummy_service();
        svc.identity_propagation_mode = "headers".to_string();
        svc.identity_include_user_id = false;
        svc.identity_include_email = false;
        svc.identity_include_name = true;

        let headers = build_identity_headers(&Principal::from(&user), &svc);
        let name_header = headers
            .iter()
            .find(|(n, _)| n == "X-NyxID-User-Name")
            .unwrap();
        assert_eq!(name_header.1, "%E8%B5%B5%E5%A5%95%E6%97%97");

        let header_value = reqwest::header::HeaderValue::from_str(&name_header.1).unwrap();
        assert_eq!(
            header_value.to_str().unwrap(),
            "%E8%B5%B5%E5%A5%95%E6%97%97"
        );
    }

    #[test]
    fn sanitizes_percent_self_escapes() {
        let mut user = make_user();
        user.display_name = Some("100% off".to_string());

        let mut svc = dummy_service();
        svc.identity_propagation_mode = "headers".to_string();
        svc.identity_include_user_id = false;
        svc.identity_include_email = false;
        svc.identity_include_name = true;

        let headers = build_identity_headers(&Principal::from(&user), &svc);
        let name_header = headers
            .iter()
            .find(|(n, _)| n == "X-NyxID-User-Name")
            .unwrap();
        assert_eq!(name_header.1, "100%25 off");
    }

    #[test]
    fn sanitizes_drops_crlf_and_nul_keeps_other_controls_encoded() {
        let mut user = make_user();
        user.display_name = Some("alice\r\n\tbob\0\x01".to_string());

        let mut svc = dummy_service();
        svc.identity_propagation_mode = "headers".to_string();
        svc.identity_include_user_id = false;
        svc.identity_include_email = false;
        svc.identity_include_name = true;

        let headers = build_identity_headers(&Principal::from(&user), &svc);
        let name_header = headers
            .iter()
            .find(|(n, _)| n == "X-NyxID-User-Name")
            .unwrap();
        assert_eq!(name_header.1, "alice%09bob%01");
        assert!(reqwest::header::HeaderValue::from_str(&name_header.1).is_ok());
    }

    #[test]
    fn sanitizes_ascii_values_byte_for_byte() {
        let user = make_user();

        let mut svc = dummy_service();
        svc.identity_propagation_mode = "headers".to_string();
        svc.identity_include_user_id = true;
        svc.identity_include_email = true;
        svc.identity_include_name = true;

        let headers = build_identity_headers(&Principal::from(&user), &svc);
        let user_id_header = headers
            .iter()
            .find(|(n, _)| n == "X-NyxID-User-Id")
            .unwrap();
        let email_header = headers
            .iter()
            .find(|(n, _)| n == "X-NyxID-User-Email")
            .unwrap();
        let name_header = headers
            .iter()
            .find(|(n, _)| n == "X-NyxID-User-Name")
            .unwrap();

        assert_eq!(user_id_header.1, "user-123");
        assert_eq!(email_header.1, "alice@example.com");
        assert_eq!(name_header.1, "Alice");
    }

    struct Destination {
        db: mongodb::Database,
        config: AppConfig,
        catalog: DownstreamService,
        org: String,
        member: String,
    }

    impl Destination {
        async fn new(name: &str) -> Self {
            let db = crate::test_utils::connect_transaction_test_database(name).await;
            let mut catalog = dummy_service();
            catalog.base_url = "https://service.example.test/v1".into();
            catalog.auth_method = "none".into();
            catalog.requires_user_credential = false;
            catalog.identity_propagation_mode = "jwt".into();
            catalog.identity_jwt_audience = Some("urn:example:service".into());
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&catalog)
                .await
                .unwrap();
            let (org, member) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
            db.collection::<User>(crate::models::user::COLLECTION_NAME)
                .insert_many([
                    crate::test_utils::test_user(&org, crate::models::user::UserType::Org),
                    crate::test_utils::test_user(&member, crate::models::user::UserType::Person),
                ])
                .await
                .unwrap();
            db.collection(crate::models::org_membership::COLLECTION_NAME)
                .insert_one(crate::test_utils::test_membership(
                    &org,
                    &member,
                    crate::models::org_membership::OrgRole::Member,
                    None,
                ))
                .await
                .unwrap();
            Self {
                db,
                config: crate::test_utils::test_app_config(),
                catalog,
                org,
                member,
            }
        }

        async fn connection(
            &self,
            owner: &str,
            url: &str,
            catalog: bool,
            audience: Option<&str>,
        ) -> UserService {
            let catalog_id = catalog.then_some(self.catalog.id.as_str());
            let endpoint = crate::test_utils::test_user_endpoint(
                &Uuid::new_v4().to_string(),
                owner,
                "Service",
                url,
                None,
                catalog_id,
            );
            let id = Uuid::new_v4().to_string();
            let mut row = crate::test_utils::test_user_service(
                &id,
                owner,
                &format!("svc-{}", &id[..8]),
                &endpoint.id,
                catalog_id,
                None,
            );
            row.identity_propagation_mode = "jwt".into();
            row.identity_jwt_audience = audience.map(Into::into);
            self.db
                .collection(crate::models::user_endpoint::COLLECTION_NAME)
                .insert_one(endpoint)
                .await
                .unwrap();
            self.db
                .collection::<UserService>(USER_SERVICES)
                .insert_one(&row)
                .await
                .unwrap();
            row
        }

        async fn names(
            &self,
            subject: &str,
            row: &UserService,
            route: Option<&NodeRoute>,
        ) -> (String, String) {
            let target = proxy_service::read_connection_authority(&self.db, subject, &row.id)
                .await
                .unwrap()
                .unwrap()
                .target;
            destination_binding(
                &self.db,
                &self.config,
                subject,
                &target,
                Some(&row.id),
                route,
            )
            .await
            .unwrap()
        }
    }

    #[tokio::test]
    async fn two_issuers_catalog_identity_preserves_audience_and_falls_back() {
        let mut f = Destination::new("identity_issuers").await;
        let address = "https://auth.example".to_owned();
        f.config.domain_aliases.issuer_url = Some(address.clone());
        let keys = crate::test_utils::cached_test_jwt_keys();
        let principal = Principal::from(&make_user());
        for selected in [None, Some(address.clone()), Some("retired".into()), None] {
            let expected = if selected.as_ref() == Some(&address) {
                &address
            } else {
                &f.config.jwt_issuer
            };
            f.catalog.identity_token_issuer = selected;
            let raw = generate_identity_assertion(
                &keys,
                &f.config,
                &principal,
                &PrincipalClaims::delegated(),
                &f.catalog,
                &f.db,
            )
            .await
            .unwrap();
            let mut policy = jsonwebtoken::Validation::new(Algorithm::RS256);
            policy.set_issuer(&[expected]);
            policy.set_audience(&["urn:example:service"]);
            let claims =
                jsonwebtoken::decode::<IdentityAssertionClaims>(&raw, &keys.decoding, &policy)
                    .unwrap()
                    .claims;
            assert_eq!(claims.nyx_service_id, f.catalog.id);
        }
    }

    #[tokio::test]
    async fn assertion_names_the_catalog_service_only_at_its_own_destination() {
        let f = Destination::new("identity_destination_catalog").await;
        let audience = "urn:example:service";
        for (url, at_catalog) in [
            ("https://service.example.test/v1", true),
            ("https://service.example.test/v1/", true),
            ("https://SERVICE.example.test:443/v1/tenant", true),
            ("https://service.example.test/v10", false),
            ("https://service.example.test/v1/../other", false),
            ("https://service.example.test.other.test/v1", false),
            ("https://service.example.test@other.test/v1", false),
            ("http://service.example.test/v1", false),
            ("https://other.example.test/v1", false),
        ] {
            let row = f.connection(&f.org, url, true, Some(audience)).await;
            let names = f.names(&f.member, &row, None).await;
            if at_catalog {
                assert_eq!(names, (f.catalog.id.clone(), audience.into()), "{url}");
            } else {
                assert_eq!(names, (row.id.clone(), row.id.clone()), "{url}");
            }
        }
        // Without an audience of its own, the destination is the audience.
        let other = "https://other.example.test";
        let row = f.connection(&f.org, other, true, None).await;
        assert_eq!(
            f.names(&f.member, &row, None).await,
            (row.id.clone(), other.into())
        );
    }

    #[tokio::test]
    async fn assertion_covers_catalog_destination_targets() {
        let f = Destination::new("identity_destination_targets").await;
        f.db.collection::<Document>(DOWNSTREAM_SERVICES)
            .update_one(
                doc! {"_id": &f.catalog.id},
                doc! {"$set": {"destination_targets.editor": "https://editor.example.test"}},
            )
            .await
            .unwrap();
        let row = f
            .connection(
                &f.org,
                &f.catalog.base_url,
                true,
                Some("urn:example:service"),
            )
            .await;
        let mut target = proxy_service::read_connection_authority(&f.db, &f.member, &row.id)
            .await
            .unwrap()
            .unwrap()
            .target;
        target.target_id = Some("editor".into());
        target.base_url = "https://editor.example.test".into();
        assert_eq!(
            destination_binding(&f.db, &f.config, &f.member, &target, Some(&row.id), None)
                .await
                .unwrap(),
            (f.catalog.id.clone(), "urn:example:service".into())
        );
    }

    #[tokio::test]
    async fn owner_receives_its_own_assertion_unchanged() {
        let f = Destination::new("identity_destination_owner").await;
        let row = f
            .connection(
                &f.member,
                "https://own.example.test",
                true,
                Some("urn:example:service"),
            )
            .await;
        assert_eq!(
            f.names(&f.member, &row, None).await,
            (f.catalog.id.clone(), "urn:example:service".into())
        );
    }

    #[tokio::test]
    async fn custom_connection_cannot_sign_with_a_reserved_audience() {
        let f = Destination::new("identity_destination_reserved").await;
        f.db.collection::<Document>(OAUTH_CLIENTS)
            .insert_one(doc! {"_id": "example-client"})
            .await
            .unwrap();
        let nyxid = f.config.base_url.clone();
        for (audience, kept) in [
            ("urn:example:service", false),
            (f.catalog.id.as_str(), false),
            ("example-client", false),
            (nyxid.as_str(), false),
            ("https://custom.example.test/audience", true),
        ] {
            let row = f
                .connection(&f.org, "https://custom.example.test", false, Some(audience))
                .await;
            let expected = if kept { audience } else { &row.id };
            assert_eq!(
                f.names(&f.member, &row, None).await,
                (row.id.clone(), expected.to_owned()),
                "{audience}"
            );
        }
    }

    #[tokio::test]
    async fn node_route_is_a_destination_of_its_owner() {
        let f = Destination::new("identity_destination_node").await;
        let row = f
            .connection(
                &f.org,
                &f.catalog.base_url,
                true,
                Some("urn:example:service"),
            )
            .await;
        let route = NodeRoute {
            node_id: "node".into(),
            fallback_node_ids: vec![],
        };
        f.db.collection::<Document>(crate::models::node::COLLECTION_NAME)
            .insert_one(doc! {"_id": "node", "user_id": &f.org, "is_active": true})
            .await
            .unwrap();
        assert_eq!(
            f.names(&f.member, &row, Some(&route)).await,
            (row.id.clone(), row.id.clone())
        );
        // The organization acting for itself through its own node is unchanged.
        assert_eq!(
            f.names(&f.org, &row, Some(&route)).await,
            (f.catalog.id.clone(), "urn:example:service".into())
        );
    }
}
