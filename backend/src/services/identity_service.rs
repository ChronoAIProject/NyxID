use chrono::Utc;
use jsonwebtoken::{Algorithm, Header, encode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::AppConfig;
use crate::crypto::jwt::JwtKeys;
use crate::errors::{AppError, AppResult};
use crate::models::downstream_service::DownstreamService;
use crate::models::service_account::ServiceAccount;
use crate::models::user::{User, UserType};
use crate::mw::auth::AuthMethod;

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
) -> AppResult<String> {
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
}

/// A propagation principal — a human user OR a service account — reduced to the
/// fields the identity path needs (subject, optional email/name, and the role/
/// group ids used for RBAC). Lets identity headers and the identity assertion be
/// built for either principal type without assuming a `users` document exists.
pub struct Principal {
    pub id: String,
    user_type: Option<UserType>,
    pub email: Option<String>,
    pub display_name: Option<String>,
    pub role_ids: Vec<String>,
    pub group_ids: Vec<String>,
}

impl From<&User> for Principal {
    fn from(u: &User) -> Self {
        Self {
            id: u.id.clone(),
            user_type: Some(u.user_type),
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
            id: sa.id.clone(),
            user_type: None,
            email: None, // service accounts have no email
            display_name: Some(sa.name.clone()),
            role_ids: sa.role_ids.clone(),
            group_ids: Vec::new(), // no group membership for service accounts
        }
    }
}

/// Attribution from authentication, before resolving a potentially shared connection.
#[derive(Debug, Clone, Copy)]
pub(crate) enum CredentialSource {
    AgentKey {
        key_id: Uuid,
        owner_id: Option<Uuid>,
    },
    Session,
    Oauth,
    ServiceAccount,
}

impl CredentialSource {
    pub(crate) fn authenticated(
        method: &AuthMethod,
        actor: &str,
        parent_key: Option<&str>,
    ) -> Option<Self> {
        match (method, parent_key) {
            (AuthMethod::ApiKey, Some(key)) => Some(Self::AgentKey {
                key_id: Uuid::parse_str(key).ok()?,
                owner_id: Some(Uuid::parse_str(actor).ok()?),
            }),
            (AuthMethod::Relay, Some(key)) => Some(Self::AgentKey {
                key_id: Uuid::parse_str(key).ok()?,
                owner_id: None,
            }),
            (AuthMethod::Session, None) => Some(Self::Session),
            (AuthMethod::AccessToken, None) => Some(Self::Oauth),
            (AuthMethod::ServiceAccount, None) => Some(Self::ServiceAccount),
            // An unattributed delegation may itself have originated from an Agent Key.
            _ => None,
        }
    }

    async fn claim(
        self,
        principal: &Principal,
        db: &mongodb::Database,
    ) -> AppResult<Option<CredentialClaim>> {
        Ok(Some(match self {
            Self::AgentKey { key_id, owner_id } => {
                // Relay subjects can identify a different actor. Resolve ownership
                // against the authenticated parent key in that case.
                let owner_id = match owner_id {
                    Some(id) => id,
                    None => {
                        #[derive(Deserialize)]
                        struct KeyOwner {
                            user_id: String,
                        }
                        let row = db
                            .collection::<KeyOwner>(crate::models::api_key::COLLECTION_NAME)
                            .find_one(
                                mongodb::bson::doc! {"_id": key_id.to_string(), "is_active": true},
                            )
                            .projection(mongodb::bson::doc! {"user_id": 1})
                            .await?;
                        let Some(owner) = row.and_then(|k| Uuid::parse_str(&k.user_id).ok()) else {
                            return Ok(None);
                        };
                        owner
                    }
                };
                let owner = owner_id.to_string();
                let owner_type = if owner == principal.id {
                    principal.user_type
                } else {
                    // A shared connection may resolve an execution subject other than the key owner.
                    #[derive(Deserialize)]
                    struct Owner {
                        #[serde(default)]
                        user_type: UserType,
                    }
                    db.collection::<Owner>(crate::models::user::COLLECTION_NAME)
                        .find_one(mongodb::bson::doc! {"_id": &owner, "is_active": true})
                        .projection(mongodb::bson::doc! {"user_type": 1})
                        .await?
                        .map(|row| row.user_type)
                };
                let Some(owner_type) = owner_type else {
                    return Ok(None);
                };
                CredentialClaim::AgentKey {
                    key_id,
                    owner_id,
                    owner_type: match owner_type {
                        UserType::Person => KeyOwnerType::Personal,
                        UserType::Org => KeyOwnerType::Organization,
                    },
                }
            }
            Self::Session => CredentialClaim::Session,
            Self::Oauth => CredentialClaim::Oauth,
            Self::ServiceAccount => CredentialClaim::ServiceAccount,
        }))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyOwnerType {
    Personal,
    Organization,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CredentialClaim {
    AgentKey {
        key_id: Uuid,
        owner_id: Uuid,
        owner_type: KeyOwnerType,
    },
    Session,
    Oauth,
    ServiceAccount,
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
    pub nyx_credential: Option<CredentialClaim>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roles: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Vec<String>>,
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
pub fn build_identity_headers(
    principal: &Principal,
    service: &DownstreamService,
) -> Vec<(String, String)> {
    let mode = service.identity_propagation_mode.as_str();

    if mode == "none" {
        return vec![];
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

    let mut headers = Vec::new();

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
pub(crate) async fn generate_identity_assertion(
    jwt_keys: &JwtKeys,
    config: &AppConfig,
    principal: &Principal,
    service: &DownstreamService,
    credential: Option<CredentialSource>,
    db: &mongodb::Database,
) -> AppResult<String> {
    let now = Utc::now().timestamp();

    let audience = service
        .identity_jwt_audience
        .as_deref()
        .unwrap_or(&service.base_url);

    // Resolve RBAC from the principal's own role/group ids — works for both a
    // human user and a service account (single source of truth).
    let rbac =
        super::rbac_helpers::resolve_rbac_from_ids(db, &principal.role_ids, &principal.group_ids)
            .await?;

    let claims = IdentityAssertionClaims {
        sub: principal.id.clone(),
        iss: config.jwt_issuer.clone(),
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
        nyx_service_id: service.id.clone(),
        nyx_credential: match credential {
            Some(source) => source.claim(principal, db).await?,
            None => None,
        },
        roles: Some(rbac.role_slugs),
        groups: Some(rbac.group_slugs),
        permissions: Some(rbac.permissions),
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(jwt_keys.kid.clone());

    encode(&header, &claims, &jwt_keys.encoding)
        .map_err(|e| AppError::Internal(format!("Failed to encode identity assertion: {e}")))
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

    #[tokio::test]
    async fn credential_claim_uses_the_actual_owner_for_a_shared_connection_and_relay() {
        let db = crate::test_utils::connect_test_database("identity_key_owner")
            .await
            .unwrap();
        let id = Uuid::new_v4();
        let key_id = Uuid::new_v4();
        let other = Uuid::new_v4();
        db.collection::<mongodb::bson::Document>(crate::models::api_key::COLLECTION_NAME)
            .insert_one(mongodb::bson::doc! {"_id": key_id.to_string(), "user_id": id.to_string(), "is_active": true})
            .await.unwrap();
        db.collection::<User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(&id.to_string(), UserType::Org))
            .await
            .unwrap();
        let principal = Principal::from(&crate::test_utils::test_user(
            &other.to_string(),
            UserType::Person,
        ));
        for (method, actor) in [(AuthMethod::ApiKey, id), (AuthMethod::Relay, other)] {
            let source = CredentialSource::authenticated(
                &method,
                &actor.to_string(),
                Some(&key_id.to_string()),
            )
            .unwrap();
            let claim = source.claim(&principal, &db).await.unwrap().unwrap();
            assert_eq!(
                serde_json::to_value(claim).unwrap(),
                serde_json::json!({
                    "kind":"agent_key", "owner_type":"organization", "owner_id": id, "key_id": key_id
                })
            );
        }
    }

    #[tokio::test]
    async fn credential_claim_requires_verified_source_evidence() {
        let actor = Uuid::new_v4().to_string();
        let key = Uuid::new_v4().to_string();
        for method in [AuthMethod::ApiKey, AuthMethod::Relay, AuthMethod::Delegated] {
            assert!(CredentialSource::authenticated(&method, &actor, None).is_none());
        }
        assert!(
            CredentialSource::authenticated(&AuthMethod::ApiKey, &actor, Some("invalid")).is_none()
        );
        assert!(
            CredentialSource::authenticated(&AuthMethod::AccessToken, &actor, Some(&key)).is_none()
        );
        let db = mongodb::Client::with_uri_str("mongodb://127.0.0.1:1")
            .await
            .unwrap()
            .database("unused");
        let principal = Principal::from(&make_user());
        for (method, expected) in [
            (AuthMethod::Session, "session"),
            (AuthMethod::AccessToken, "oauth"),
            (AuthMethod::ServiceAccount, "service_account"),
        ] {
            let source = CredentialSource::authenticated(&method, &actor, None).unwrap();
            let claim = source.claim(&principal, &db).await.unwrap().unwrap();
            assert_eq!(
                serde_json::to_value(claim).unwrap(),
                serde_json::json!({"kind":expected})
            );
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
}
