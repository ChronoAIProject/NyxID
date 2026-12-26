mod key_material;

/// Shared strong-key rollout fixture for tests through real JWT consumers.
#[cfg(test)]
pub(crate) fn test_rotation_keys() -> (JwtKeys, JwtKeys) {
    static KEYS: std::sync::OnceLock<(JwtKeys, JwtKeys)> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        use rsa::pkcs8::EncodePublicKey;
        fn pair(dir: &Path) -> (JwtKeys, String) {
            let private = RsaPrivateKey::new(&mut rand::thread_rng(), 3072).unwrap();
            let private_path = dir.join("private.pem");
            let public_path = dir.join("public.pem");
            fs::write(
                &private_path,
                private
                    .to_pkcs1_pem(rsa::pkcs1::LineEnding::LF)
                    .unwrap()
                    .as_bytes(),
            )
            .unwrap();
            // Exercise SPKI in the loader and in public_key_jwk, using the
            // same import path as operator-provided public keys.
            let public = private
                .to_public_key()
                .to_public_key_pem(rsa::pkcs8::LineEnding::LF)
                .unwrap();
            fs::write(&public_path, &public).unwrap();
            let keys = key_material::load(&private_path, &public_path).unwrap();
            assert_eq!(
                keys.public_jwk.as_ref().unwrap(),
                &public_key_jwk(&public).unwrap()
            );
            (keys, public_path.to_str().unwrap().to_string())
        }
        let old_dir = tempfile::tempdir().unwrap();
        let new_dir = tempfile::tempdir().unwrap();
        let (old, old_public) = pair(old_dir.path());
        let (mut current, _) = pair(new_dir.path());
        current.load_retained(&[old_public]).unwrap();
        (old, current)
    })
    .clone()
}
use base64::Engine as _;
use chrono::Utc;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use rsa::pkcs1::{DecodeRsaPublicKey, EncodeRsaPrivateKey, EncodeRsaPublicKey};
use rsa::traits::PublicKeyParts;
use rsa::{RsaPrivateKey, RsaPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use uuid::Uuid;

use crate::config::AppConfig;
use crate::errors::AppError;

/// Holds the RSA key pair used for JWT signing and verification.
#[derive(Clone)]
pub struct JwtKeys {
    pub encoding: EncodingKey,
    pub decoding: DecodingKey,
    /// Key ID included in JWT headers for key rotation support
    pub kid: String,
    pub(crate) retained: std::collections::BTreeMap<String, (DecodingKey, serde_json::Value)>,
    pub(crate) public_jwk: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegationOrigin {
    /// A configured server-side service invocation, independent of OAuth grants.
    Service,
    /// RFC 8693 client exchange anchored in live, revision-bound authority.
    Oauth,
}

/// Standard JWT claims for NyxID tokens.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Claims {
    /// Subject (user ID)
    pub sub: String,
    /// Issuer
    pub iss: String,
    /// Audience
    pub aud: String,
    /// Expiration time (Unix timestamp)
    pub exp: i64,
    /// Issued at (Unix timestamp)
    pub iat: i64,
    /// JWT ID (unique per token)
    pub jti: String,
    /// Space-separated scopes
    pub scope: String,
    /// Token type: "access", "refresh", or "id"
    pub token_type: String,
    /// Registered OAuth client that received this access token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// Exact consent version approved for Machine access; never inferred by readers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_consent: Option<crate::models::consent::ProtectedConsentRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegation_origin: Option<DelegationOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_lineage: Option<crate::models::oauth_delegation_authority::OauthAuthorityLineage>,
    /// User's roles (present when "roles" scope is requested)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roles: Option<Vec<String>>,
    /// User's groups (present when "groups" scope is requested)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<String>>,
    /// Flattened permissions from all roles (present when "roles" scope is requested)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Vec<String>>,
    /// Session ID (stable across token refreshes)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
    /// RFC 8693 actor claim -- identifies the service acting on behalf of the user.
    /// Present only in delegated tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub act: Option<ActorClaim>,
    /// Flag indicating this is a delegated access token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegated: Option<bool>,
    /// True if this token was issued to a service account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sa: Option<bool>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sgen: Option<i64>,
    /// RFC 7800 confirmation claim for sender-constrained access tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cnf: Option<Cnf>,
    /// True if this token was issued for channel relay callbacks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<bool>,
    /// Agent key ID that triggered the relay (for scope inheritance).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_api_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_guest_assignment: Option<String>,
    /// Agent key name (for audit attribution).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_api_key_name: Option<String>,
    /// Inherited scope: allowed service IDs from the agent key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_allowed_service_ids: Option<Vec<String>>,
    /// Inherited scope: allowed node IDs from the agent key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_allowed_node_ids: Option<Vec<String>>,
    /// Inherited scope: allow all services flag from the agent key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_allow_all_services: Option<bool>,
    /// Inherited scope: allow all nodes flag from the agent key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_allow_all_nodes: Option<bool>,
    /// RFC 8707 resource indicators granted to this access token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Vec<String>>,
    /// UserService IDs granted to this access token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_service_ids: Option<Vec<String>>,
    /// False when this access token is restricted to `allowed_service_ids`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_all_services: Option<bool>,
    /// Node IDs granted to this access token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_node_ids: Option<Vec<String>>,
    /// False when this access token is restricted to `allowed_node_ids`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_all_nodes: Option<bool>,
    /// True if this token was minted solely for forwarding to a downstream
    /// service (assistant pass-through bridge). `verify_token` rejects it,
    /// so a copy leaked from the downstream cannot re-enter NyxID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_forward: Option<bool>,
}

pub use crate::models::oauth_broker_binding::Cnf;

pub const RELAY_REPLY_AUDIENCE: &str = "channel-relay/reply";
pub(crate) const GUEST_RELAY_REPLY_AUDIENCE: &str = "channel-relay/guest-reply-v1";
const GUEST_RELAY_DATA_AUDIENCE: &str = "channel-relay/guest-data-v1";
pub const RELAY_REPLY_TOKEN_TYPE: &str = "relay_reply";
const RELAY_REPLY_CLOCK_SKEW_SECS: i64 = 60;
pub const RELAY_CALLBACK_AUDIENCE: &str = "channel-relay/callback";
pub const RELAY_CALLBACK_TOKEN_TYPE: &str = "relay_callback";
const RELAY_CALLBACK_CLOCK_SKEW_SECS: i64 = 60;

/// Dedicated claims for `/api/v1/channel-relay/reply`.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RelayReplyClaims {
    /// Issuer
    pub iss: String,
    /// Audience
    pub aud: String,
    /// Expiration time (Unix timestamp)
    pub exp: i64,
    /// Issued at (Unix timestamp)
    pub iat: i64,
    /// JWT ID (unique per token)
    pub jti: String,
    /// Token type: always "relay_reply"
    pub token_type: String,
    /// Agent API key bound to this reply attempt.
    pub api_key_id: String,
    /// Conversation bound to this reply attempt.
    pub conversation_id: String,
    /// Inbound message bound to this reply attempt.
    pub inbound_message_id: String,
    /// Platform bound to this reply attempt.
    pub platform: String,
}

impl RelayReplyClaims {
    /// Recheck a verified capability after preparation without decoding it again.
    pub(crate) fn require_unexpired(&self) -> Result<(), AppError> {
        if self.exp + RELAY_REPLY_CLOCK_SKEW_SECS <= Utc::now().timestamp() {
            return Err(AppError::TokenExpired);
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RelayCallbackClaims {
    pub iss: String,
    pub aud: String,
    pub exp: i64,
    pub iat: i64,
    pub jti: String,
    pub token_type: String,
    pub api_key_id: String,
    pub message_id: String,
    pub platform: String,
    pub body_sha256: String,
}

/// Actor claim per RFC 8693 Section 4.1.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ActorClaim {
    pub sub: String,
}

/// ID token claims following OpenID Connect Core.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct IdTokenClaims {
    pub sub: String,
    pub iss: String,
    pub aud: String,
    pub exp: i64,
    pub iat: i64,
    pub email: Option<String>,
    pub email_verified: Option<bool>,
    pub name: Option<String>,
    pub picture: Option<String>,
    pub nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at_hash: Option<String>,
    /// User's roles (present when "roles" scope is requested)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roles: Option<Vec<String>>,
    /// User's groups (present when "groups" scope is requested)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<String>>,
    /// Authentication Context Class Reference
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acr: Option<String>,
    /// Authentication Methods References
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amr: Option<Vec<String>>,
    /// Time of authentication (Unix timestamp)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_time: Option<i64>,
    /// Session ID
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
}

impl JwtKeys {
    /// Load RSA keys from PEM files specified in the config.
    /// In development mode, auto-generates keys if they do not exist.
    /// In production, fails with a clear error when keys are missing.
    pub fn from_config(config: &AppConfig) -> Result<Self, AppError> {
        let private_path = Path::new(&config.jwt_private_key_path);
        let public_path = Path::new(&config.jwt_public_key_path);

        if private_path.exists() != public_path.exists() {
            return Err(AppError::Internal("Incomplete RSA key pair; restore the missing file without replacing the surviving key".into()));
        }
        if !private_path.exists() || !public_path.exists() {
            if config.is_production() {
                return Err(AppError::Internal(format!(
                    "RSA key files not found at '{}' and '{}'. \
                     In production, keys must be pre-generated and mounted. \
                     Generate keys with: openssl genrsa -out private.pem 4096 && \
                     openssl rsa -in private.pem -pubout -out public.pem",
                    config.jwt_private_key_path, config.jwt_public_key_path
                )));
            }

            tracing::warn!(
                "RSA key files not found. Generating development key pair. \
                 This is NOT suitable for production use."
            );
            generate_rsa_keypair(&config.jwt_private_key_path, &config.jwt_public_key_path)?;
        }

        let mut keys = key_material::load(private_path, public_path)?;
        keys.load_retained(&config.jwt_retained_public_key_paths)?;
        Ok(keys)
    }

    fn load_retained(&mut self, paths: &[String]) -> Result<(), AppError> {
        if paths.len() > 16 {
            return Err(AppError::Internal(
                "At most 16 retained JWT keys are supported".into(),
            ));
        }
        let mut retained = std::collections::BTreeMap::new();
        for path in paths {
            let pem = fs::read_to_string(path)
                .map_err(|_| AppError::Internal("Failed to read retained JWT public key".into()))?;
            let public = key_material::parse_public(&pem)?;
            if public.n().bits() < 3072 {
                return Err(AppError::Internal(
                    "Retained JWT RSA keys require at least 3072 bits".into(),
                ));
            }
            let jwk = public_key_jwk(&pem)?;
            let kid = jwk["kid"]
                .as_str()
                .ok_or_else(|| AppError::Internal("Invalid retained JWT key".into()))?
                .to_owned();
            if kid == self.kid || retained.contains_key(&kid) {
                return Err(AppError::Internal(
                    "Duplicate JWT verification key identifier".into(),
                ));
            }
            let key = DecodingKey::from_rsa_pem(pem.as_bytes())
                .map_err(|_| AppError::Internal("Invalid retained JWT public key".into()))?;
            retained.insert(kid, (key, jwk));
        }
        self.retained = retained;
        Ok(())
    }

    /// Select only the key named by an RS256 token. No probing every key or
    /// fallback from an unknown identifier, including for non-access JWTs.
    pub fn decoding_key(&self, token: &str) -> Result<&DecodingKey, AppError> {
        let header = jsonwebtoken::decode_header(token)
            .map_err(|_| AppError::Unauthorized("Invalid token".into()))?;
        if header.alg != Algorithm::RS256 {
            return Err(AppError::Unauthorized("Invalid token".into()));
        }
        let kid = header
            .kid
            .as_deref()
            .ok_or_else(|| AppError::Unauthorized("Invalid token".into()))?;
        if kid == self.kid {
            return Ok(&self.decoding);
        }
        self.retained
            .get(kid)
            .map(|(key, _)| key)
            .ok_or_else(|| AppError::Unauthorized("Invalid token".into()))
    }

    pub fn public_keys(&self, legacy_active: &serde_json::Value) -> Vec<serde_json::Value> {
        std::iter::once(self.public_jwk.as_ref().unwrap_or(legacy_active).clone())
            .chain(self.retained.values().map(|(_, jwk)| jwk.clone()))
            .collect()
    }
}

/// Generate a 4096-bit RSA key pair and write PEM files with restrictive permissions.
pub fn generate_rsa_keypair(private_path: &str, public_path: &str) -> Result<(), AppError> {
    key_material::create_pair(Path::new(private_path), Path::new(public_path))
}

/// Optional RBAC data to embed in JWT claims.
pub struct RbacClaimData {
    pub roles: Option<Vec<String>>,
    pub groups: Option<Vec<String>>,
    pub permissions: Option<Vec<String>>,
    pub sid: Option<String>,
}

pub struct AccessTokenRestrictions<'a> {
    pub resources: &'a [String],
    pub allowed_service_ids: &'a [String],
    pub allowed_node_ids: &'a [String],
    pub allow_all_nodes: bool,
}

pub fn authority_lineage(
    claims: &Claims,
) -> Option<crate::models::oauth_delegation_authority::OauthAuthorityLineage> {
    use crate::models::oauth_delegation_authority::{ConsentBinding, OauthAuthorityLineage};
    // Every OAuth exchange has its own online authority row. Catalog and
    // sessionless-source exchanges need not carry an earlier lineage, but a
    // derived callback must still retain that row's grant/client fences.
    if claims.delegation_origin == Some(DelegationOrigin::Oauth) {
        let mut lineage = claims
            .oauth_lineage
            .clone()
            .unwrap_or(OauthAuthorityLineage {
                delegation_jti: None,
                consents: Vec::new(),
                source_session_id: None,
            });
        lineage.delegation_jti = Some(claims.jti.clone());
        return Some(lineage);
    }
    if let Some(lineage) = &claims.oauth_lineage {
        return Some(lineage.clone());
    }
    if claims.sa == Some(true) || claims.relay == Some(true) {
        return None;
    }
    if let Some(client) = &claims.client_id {
        if claims.act.is_some() {
            return None;
        }
        return Some(OauthAuthorityLineage {
            delegation_jti: None,
            consents: vec![ConsentBinding {
                client_id: client.clone(),
                scopes: claims.scope.clone(),
                reference: claims.protected_consent.clone()?,
            }],
            source_session_id: claims.sid.clone(),
        });
    }
    claims.sid.as_ref().map(|session| OauthAuthorityLineage {
        delegation_jti: None,
        consents: Vec::new(),
        source_session_id: Some(session.clone()),
    })
}

#[derive(Clone, Debug, Default)]
pub struct TokenRestrictionClaims {
    pub oauth_lineage: Option<crate::models::oauth_delegation_authority::OauthAuthorityLineage>,
    pub resources: Option<Vec<String>>,
    pub allowed_service_ids: Option<Vec<String>>,
    pub allow_all_services: Option<bool>,
    pub allowed_node_ids: Option<Vec<String>>,
    pub allow_all_nodes: Option<bool>,
}

impl TokenRestrictionClaims {
    pub fn from_claims(claims: &Claims) -> Self {
        Self {
            oauth_lineage: authority_lineage(claims),
            resources: claims.resources.clone(),
            allowed_service_ids: claims.allowed_service_ids.clone(),
            allow_all_services: claims.allow_all_services,
            allowed_node_ids: claims.allowed_node_ids.clone(),
            allow_all_nodes: claims.allow_all_nodes,
        }
    }

    pub fn from_auth_user(auth_user: &crate::mw::auth::AuthUser) -> Self {
        let mut restrictions = Self::from_authenticated_scope(
            &auth_user.scope,
            auth_user.resource_uris.as_deref(),
            auth_user.allow_all_services,
            &auth_user.allowed_service_ids,
            auth_user.allow_all_nodes,
            &auth_user.allowed_node_ids,
        );
        restrictions.oauth_lineage = auth_user.oauth_lineage.clone();
        restrictions
    }

    /// Shared projection for REST AuthUser and the manually authenticated MCP
    /// transport. Inputs must come from authentication, never tool arguments.
    pub fn from_authenticated_scope(
        scope: &str,
        resources: Option<&[String]>,
        allow_all_services: bool,
        allowed_service_ids: &[String],
        allow_all_nodes: bool,
        allowed_node_ids: &[String],
    ) -> Self {
        let catalog_authority = scope
            .split_whitespace()
            .any(|scope| scope == crate::mw::auth::MCP_CATALOG_READ_SCOPE);
        Self {
            oauth_lineage: None,
            resources: resources
                .map(<[String]>::to_vec)
                .or_else(|| catalog_authority.then(Vec::new)),
            allowed_service_ids: (catalog_authority || !allow_all_services)
                .then(|| allowed_service_ids.to_vec()),
            allow_all_services: Some(allow_all_services),
            allowed_node_ids: Some(allowed_node_ids.to_vec()),
            allow_all_nodes: Some(allow_all_nodes),
        }
    }
}

/// Only external access and ID tokens use this selection. The underlying
/// config remains unchanged for refresh tokens, resources and verification.
#[derive(Clone, Copy)]
pub(crate) struct TokenIssuer<'a> {
    pub(crate) config: &'a AppConfig,
    issuer: &'a str,
}

impl<'a> From<&'a AppConfig> for TokenIssuer<'a> {
    fn from(config: &'a AppConfig) -> Self {
        Self {
            config,
            issuer: config.default_token_issuer(),
        }
    }
}

impl<'a> TokenIssuer<'a> {
    pub(crate) fn for_client(
        config: &'a AppConfig,
        client: &crate::models::oauth_client::OauthClient,
    ) -> Self {
        Self {
            config,
            issuer: config.token_issuer("oauth_client", &client.id, client.token_issuer.as_deref()),
        }
    }

    fn audience(self) -> &'a str {
        let audience = self.config.jwt_audience();
        if audience == self.config.jwt_issuer {
            self.issuer
        } else {
            audience
        }
    }
}

/// Generate an access token for the given user.
// Access token issuance carries optional TTL, RBAC, DPoP, and mTLS knobs.
// Keeping these explicit avoids hiding security-sensitive claim inputs.
#[allow(clippy::too_many_arguments)]
pub fn generate_access_token(
    keys: &JwtKeys,
    config: &AppConfig,
    user_id: &Uuid,
    scope: &str,
    rbac: Option<&RbacClaimData>,
    ttl_override_secs: Option<i64>,
    dpop_jkt: Option<&str>,
    mtls_x5t_s256: Option<&str>,
    restrictions: Option<AccessTokenRestrictions<'_>>,
) -> Result<String, AppError> {
    generate_access_token_for_client(
        keys,
        config,
        user_id,
        scope,
        rbac,
        ttl_override_secs,
        dpop_jkt,
        mtls_x5t_s256,
        restrictions,
        None,
        None,
    )
}

/// Generate an access token bound to the registered OAuth client that
/// completed the authorization-code flow.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub fn generate_oauth_access_token(
    keys: &JwtKeys,
    config: &AppConfig,
    user_id: &Uuid,
    scope: &str,
    rbac: Option<&RbacClaimData>,
    ttl_override_secs: Option<i64>,
    dpop_jkt: Option<&str>,
    mtls_x5t_s256: Option<&str>,
    restrictions: Option<AccessTokenRestrictions<'_>>,
    client_id: &str,
) -> Result<String, AppError> {
    generate_access_token_for_client(
        keys,
        config,
        user_id,
        scope,
        rbac,
        ttl_override_secs,
        dpop_jkt,
        mtls_x5t_s256,
        restrictions,
        Some(client_id),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn generate_oauth_access_token_with_consent<'a>(
    keys: &JwtKeys,
    config: impl Into<TokenIssuer<'a>>,
    user_id: &Uuid,
    scope: &str,
    rbac: Option<&RbacClaimData>,
    ttl_override_secs: Option<i64>,
    dpop_jkt: Option<&str>,
    mtls_x5t_s256: Option<&str>,
    restrictions: Option<AccessTokenRestrictions<'_>>,
    client_id: &str,
    protected_consent: Option<&crate::models::consent::ProtectedConsentRef>,
) -> Result<String, AppError> {
    generate_access_token_for_client(
        keys,
        config,
        user_id,
        scope,
        rbac,
        ttl_override_secs,
        dpop_jkt,
        mtls_x5t_s256,
        restrictions,
        Some(client_id),
        protected_consent,
    )
}

#[allow(clippy::too_many_arguments)]
fn generate_access_token_for_client<'a>(
    keys: &JwtKeys,
    config: impl Into<TokenIssuer<'a>>,
    user_id: &Uuid,
    scope: &str,
    rbac: Option<&RbacClaimData>,
    ttl_override_secs: Option<i64>,
    dpop_jkt: Option<&str>,
    mtls_x5t_s256: Option<&str>,
    restrictions: Option<AccessTokenRestrictions<'_>>,
    client_id: Option<&str>,
    protected_consent: Option<&crate::models::consent::ProtectedConsentRef>,
) -> Result<String, AppError> {
    let selected = config.into();
    let config = selected.config;
    let now = Utc::now().timestamp();
    let cnf = if dpop_jkt.is_some() || mtls_x5t_s256.is_some() {
        Some(Cnf {
            jkt: dpop_jkt.map(String::from),
            x5t_s256: mtls_x5t_s256.map(String::from),
        })
    } else {
        None
    };

    let claims = Claims {
        delegation_origin: None,
        oauth_lineage: None,
        sub: user_id.to_string(),
        iss: selected.issuer.to_owned(),
        aud: selected.audience().to_owned(),
        exp: now + ttl_override_secs.unwrap_or(config.jwt_access_ttl_secs),
        iat: now,
        jti: Uuid::new_v4().to_string(),
        scope: scope.to_string(),
        token_type: "access".to_string(),
        client_id: client_id.map(String::from),
        roles: rbac.and_then(|r| r.roles.clone()),
        groups: rbac.and_then(|r| r.groups.clone()),
        permissions: rbac.and_then(|r| r.permissions.clone()),
        sid: rbac.and_then(|r| r.sid.clone()),
        act: None,
        delegated: None,
        sa: None,
        sgen: None,
        cnf,
        relay: None,
        relay_api_key_id: None,
        relay_guest_assignment: None,
        relay_api_key_name: None,
        relay_allowed_service_ids: None,
        relay_allowed_node_ids: None,
        relay_allow_all_services: None,
        relay_allow_all_nodes: None,
        resources: restrictions
            .as_ref()
            .map(|r| config.canonical_resources(r.resources))
            .or_else(|| client_id.map(|_| Vec::new())),
        allowed_service_ids: restrictions
            .as_ref()
            .map(|r| r.allowed_service_ids.to_vec())
            .or_else(|| client_id.map(|_| Vec::new())),
        allow_all_services: client_id
            .map(|_| restrictions.is_none())
            .or_else(|| restrictions.as_ref().map(|_| false)),
        allowed_node_ids: restrictions
            .as_ref()
            .map(|r| r.allowed_node_ids.to_vec())
            .or_else(|| client_id.map(|_| Vec::new())),
        allow_all_nodes: restrictions
            .as_ref()
            .map(|restriction| restriction.allow_all_nodes)
            .or_else(|| client_id.map(|_| true)),
        protected_consent: protected_consent.cloned(),
        assistant_forward: None,
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(keys.kid.clone());

    encode(&header, &claims, &keys.encoding)
        .map_err(|e| AppError::Internal(format!("Failed to encode access token: {e}")))
}

/// LEGACY / TOMBSTONE (cut 4, superseded by cut 5): the assistant bridge no
/// longer calls this — it forwards a standard delegated access token via
/// `generate_delegated_access_token` (see `handlers::assistant::forward`).
/// Retained for one deploy alongside the `verify_token` rejection so a cut-4
/// token still live at Aevatar keeps being refused; delete both together once
/// no pre-migration token can be live.
///
// Tombstone: no production caller remains (the assistant bridge forwards a
// delegated token now); kept one deploy for the paired `verify_token`
// rejection. Deleted together with the marker machinery in the follow-up.
#[allow(dead_code)]
/// Generate the retired outbound-only token previously used by the assistant
/// pass-through for cookie-session callers. The live authentication chain is
/// documented in `docs/chat/01-architecture.md`.
///
/// The downstream validates it like any NyxID access token (RS256 via JWKS,
/// issuer, the fixed NyxID audience, `sub` = the caller). NyxID itself
/// refuses it: `assistant_forward: true` is rejected in `verify_token`, and
/// the restriction claims are belt-and-braces fail-closed (`resources`
/// names only the Aevatar proxy URI; the empty service allowlist matches
/// nothing). TTL comes from `jwt_assistant_forward_ttl_secs` (default 300s)
/// to bound the replay window at the downstream.
pub fn generate_assistant_forward_access_token(
    keys: &JwtKeys,
    config: &AppConfig,
    user_id: &Uuid,
    resource_uri: &str,
) -> Result<String, AppError> {
    let now = Utc::now().timestamp();

    let claims = Claims {
        delegation_origin: None,
        oauth_lineage: None,
        sub: user_id.to_string(),
        iss: config.jwt_issuer.clone(),
        aud: config.jwt_audience().to_owned(),
        exp: now + config.jwt_assistant_forward_ttl_secs,
        iat: now,
        jti: Uuid::new_v4().to_string(),
        scope: "proxy".to_string(),
        token_type: "access".to_string(),
        client_id: None,
        roles: None,
        groups: None,
        permissions: None,
        sid: None,
        act: None,
        delegated: None,
        sa: None,
        sgen: None,
        cnf: None,
        relay: None,
        relay_api_key_id: None,
        relay_guest_assignment: None,
        relay_api_key_name: None,
        relay_allowed_service_ids: None,
        relay_allowed_node_ids: None,
        relay_allow_all_services: None,
        relay_allow_all_nodes: None,
        resources: Some(vec![config.canonical_base_url(resource_uri).into_owned()]),
        allowed_service_ids: Some(vec![]),
        allow_all_services: Some(false),
        allowed_node_ids: Some(Vec::new()),
        allow_all_nodes: Some(false),
        protected_consent: None,
        assistant_forward: Some(true),
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(keys.kid.clone());

    encode(&header, &claims, &keys.encoding)
        .map_err(|e| AppError::Internal(format!("Failed to encode assistant forward token: {e}")))
}

/// Agent key scope data to embed in relay tokens.
pub struct RelayAgentScope {
    pub api_key_id: String,
    pub api_key_name: String,
    pub allowed_service_ids: Vec<String>,
    pub allowed_node_ids: Vec<String>,
    pub allow_all_services: bool,
    pub allow_all_nodes: bool,
}

/// Generate an access token for channel relay callbacks.
///
/// Sets `relay: true` and embeds the agent key's scope restrictions so
/// the auth middleware enforces the same service/node access rules as
/// if the request came directly from the agent key.
#[allow(clippy::too_many_arguments)]
pub fn generate_relay_access_token(
    keys: &JwtKeys,
    config: &AppConfig,
    user_id: &Uuid,
    scope: &str,
    rbac: Option<&RbacClaimData>,
    agent_scope: &RelayAgentScope,
) -> Result<String, AppError> {
    generate_relay_access_token_with_assignment(
        keys,
        config,
        user_id,
        scope,
        rbac,
        agent_scope,
        None,
    )
}

pub(crate) fn generate_relay_access_token_with_assignment(
    keys: &JwtKeys,
    config: &AppConfig,
    user_id: &Uuid,
    scope: &str,
    rbac: Option<&RbacClaimData>,
    agent_scope: &RelayAgentScope,
    relay_guest_assignment: Option<String>,
) -> Result<String, AppError> {
    let now = Utc::now().timestamp();

    let claims = Claims {
        delegation_origin: None,
        oauth_lineage: None,
        sub: user_id.to_string(),
        iss: config.jwt_issuer.clone(),
        aud: config.jwt_audience().to_owned(),
        // Relay access tokens are shipped to a client-controlled callback URL,
        // so they use the dedicated (shorter) relay-access TTL rather than the
        // general access-token TTL to bound the replay window on leak.
        exp: now + config.jwt_relay_access_ttl_secs,
        iat: now,
        jti: Uuid::new_v4().to_string(),
        scope: scope.to_string(),
        token_type: "access".to_string(),
        client_id: None,
        roles: rbac.and_then(|r| r.roles.clone()),
        groups: rbac.and_then(|r| r.groups.clone()),
        permissions: rbac.and_then(|r| r.permissions.clone()),
        sid: rbac.and_then(|r| r.sid.clone()),
        act: None,
        delegated: None,
        sa: None,
        sgen: None,
        cnf: None,
        relay: Some(true),
        relay_api_key_id: Some(agent_scope.api_key_id.clone()),
        relay_guest_assignment,
        relay_api_key_name: Some(agent_scope.api_key_name.clone()),
        relay_allowed_service_ids: Some(agent_scope.allowed_service_ids.clone()),
        relay_allowed_node_ids: Some(agent_scope.allowed_node_ids.clone()),
        relay_allow_all_services: Some(agent_scope.allow_all_services),
        relay_allow_all_nodes: Some(agent_scope.allow_all_nodes),
        resources: None,
        allowed_service_ids: None,
        allow_all_services: None,
        allowed_node_ids: None,
        allow_all_nodes: None,
        protected_consent: None,
        assistant_forward: None,
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(keys.kid.clone());

    encode(&header, &claims, &keys.encoding)
        .map_err(|e| AppError::Internal(format!("Failed to encode relay access token: {e}")))
}

/// Generate a short-lived reply token scoped to a single inbound callback.
pub fn generate_relay_reply_token(
    keys: &JwtKeys,
    config: &AppConfig,
    api_key_id: &str,
    conversation_id: &str,
    inbound_message_id: &str,
    platform: &str,
) -> Result<String, AppError> {
    sign_relay_reply_token(
        keys,
        config,
        api_key_id,
        conversation_id,
        inbound_message_id,
        platform,
        RELAY_REPLY_AUDIENCE,
    )
}

pub(crate) fn generate_guest_relay_reply_token(
    keys: &JwtKeys,
    config: &AppConfig,
    api_key_id: &str,
    conversation_id: &str,
    inbound_message_id: &str,
    platform: &str,
) -> Result<String, AppError> {
    sign_relay_reply_token(
        keys,
        config,
        api_key_id,
        conversation_id,
        inbound_message_id,
        platform,
        GUEST_RELAY_REPLY_AUDIENCE,
    )
}

pub(crate) fn generate_guest_relay_data_token(
    keys: &JwtKeys,
    config: &AppConfig,
    api_key_id: &str,
    conversation_id: &str,
    inbound_message_id: &str,
    platform: &str,
) -> Result<String, AppError> {
    sign_relay_reply_token(
        keys,
        config,
        api_key_id,
        conversation_id,
        inbound_message_id,
        platform,
        GUEST_RELAY_DATA_AUDIENCE,
    )
}

fn sign_relay_reply_token(
    keys: &JwtKeys,
    config: &AppConfig,
    api_key_id: &str,
    conversation_id: &str,
    inbound_message_id: &str,
    platform: &str,
    audience: &str,
) -> Result<String, AppError> {
    let now = Utc::now().timestamp();

    let claims = RelayReplyClaims {
        iss: config.jwt_issuer.clone(),
        aud: audience.to_string(),
        exp: now + config.jwt_relay_reply_ttl_secs,
        iat: now,
        jti: Uuid::new_v4().to_string(),
        token_type: RELAY_REPLY_TOKEN_TYPE.to_string(),
        api_key_id: api_key_id.to_string(),
        conversation_id: conversation_id.to_string(),
        inbound_message_id: inbound_message_id.to_string(),
        platform: platform.to_string(),
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(keys.kid.clone());

    encode(&header, &claims, &keys.encoding)
        .map_err(|e| AppError::Internal(format!("Failed to encode relay reply token: {e}")))
}

/// Generate a short-lived callback token for an inbound relay delivery.
pub fn generate_relay_callback_token(
    keys: &JwtKeys,
    config: &AppConfig,
    jti: &str,
    api_key_id: &str,
    message_id: &str,
    platform: &str,
    body_sha256: &str,
) -> Result<String, AppError> {
    let now = Utc::now().timestamp();

    let claims = RelayCallbackClaims {
        iss: config.jwt_issuer.clone(),
        aud: RELAY_CALLBACK_AUDIENCE.to_string(),
        exp: now + config.jwt_relay_callback_ttl_secs,
        iat: now,
        jti: jti.to_string(),
        token_type: RELAY_CALLBACK_TOKEN_TYPE.to_string(),
        api_key_id: api_key_id.to_string(),
        message_id: message_id.to_string(),
        platform: platform.to_string(),
        body_sha256: body_sha256.to_string(),
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(keys.kid.clone());

    encode(&header, &claims, &keys.encoding)
        .map_err(|e| AppError::Internal(format!("Failed to encode relay callback token: {e}")))
}

/// Generate a refresh token for the given user.
pub fn generate_refresh_token(
    keys: &JwtKeys,
    config: &AppConfig,
    user_id: &Uuid,
) -> Result<(String, String), AppError> {
    let now = Utc::now().timestamp();
    let jti = Uuid::new_v4().to_string();

    let claims = Claims {
        delegation_origin: None,
        oauth_lineage: None,
        sub: user_id.to_string(),
        iss: config.jwt_issuer.clone(),
        aud: config.jwt_audience().to_owned(),
        exp: now + config.jwt_refresh_ttl_secs,
        iat: now,
        jti: jti.clone(),
        scope: String::new(),
        token_type: "refresh".to_string(),
        client_id: None,
        roles: None,
        groups: None,
        permissions: None,
        sid: None,
        act: None,
        delegated: None,
        sa: None,
        sgen: None,
        cnf: None,
        relay: None,
        relay_api_key_id: None,
        relay_guest_assignment: None,
        relay_api_key_name: None,
        relay_allowed_service_ids: None,
        relay_allowed_node_ids: None,
        relay_allow_all_services: None,
        relay_allow_all_nodes: None,
        resources: None,
        allowed_service_ids: None,
        allow_all_services: None,
        allowed_node_ids: None,
        allow_all_nodes: None,
        protected_consent: None,
        assistant_forward: None,
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(keys.kid.clone());

    let token = encode(&header, &claims, &keys.encoding)
        .map_err(|e| AppError::Internal(format!("Failed to encode refresh token: {e}")))?;

    Ok((token, jti))
}

/// Rebuild an already-issued refresh token from persisted metadata.
///
/// This is used for post-rotation retries so concurrent refresh requests can
/// converge on the same active token instead of rotating the chain again.
pub fn reissue_refresh_token(
    keys: &JwtKeys,
    config: &AppConfig,
    user_id: &Uuid,
    jti: &str,
    issued_at: i64,
    expires_at: i64,
) -> Result<String, AppError> {
    let claims = Claims {
        delegation_origin: None,
        oauth_lineage: None,
        sub: user_id.to_string(),
        iss: config.jwt_issuer.clone(),
        aud: config.jwt_audience().to_owned(),
        exp: expires_at,
        iat: issued_at,
        jti: jti.to_string(),
        scope: String::new(),
        token_type: "refresh".to_string(),
        client_id: None,
        roles: None,
        groups: None,
        permissions: None,
        sid: None,
        act: None,
        delegated: None,
        sa: None,
        sgen: None,
        cnf: None,
        relay: None,
        relay_api_key_id: None,
        relay_guest_assignment: None,
        relay_api_key_name: None,
        relay_allowed_service_ids: None,
        relay_allowed_node_ids: None,
        relay_allow_all_services: None,
        relay_allow_all_nodes: None,
        resources: None,
        allowed_service_ids: None,
        allow_all_services: None,
        allowed_node_ids: None,
        allow_all_nodes: None,
        protected_consent: None,
        assistant_forward: None,
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(keys.kid.clone());

    encode(&header, &claims, &keys.encoding)
        .map_err(|e| AppError::Internal(format!("Failed to encode refresh token: {e}")))
}

/// TTL for delegation tokens issued via Token Exchange (5 minutes).
pub const DELEGATED_TOKEN_TTL_SECS: i64 = 300;

/// TTL for delegation tokens injected via MCP proxy (5 minutes).
/// Downstream services can refresh these tokens via `POST /api/v1/delegation/refresh`
/// for long-running/agentic workflows.
pub const MCP_DELEGATION_TOKEN_TTL_SECS: i64 = 300;

/// Reserved creator identity, outside both catalog and user-service slug namespaces.
pub(crate) const NYXBOT_GATEWAY_CREATOR_ACTOR: &str = "nyxid:nyxbot-gateway-creator";
pub(crate) const NYXBOT_GATEWAY_CREATOR_TOKEN_TTL_SECS: i64 = 120;

/// Mint the server-only bearer for NyxBot gateway management.
pub(crate) fn generate_nyxbot_gateway_creator_token(
    keys: &JwtKeys,
    config: &AppConfig,
    user_id: &Uuid,
) -> Result<String, AppError> {
    generate_delegated_access_token_inner(
        keys,
        config,
        user_id,
        crate::mw::auth::ACCOUNT_READ_SCOPE,
        NYXBOT_GATEWAY_CREATOR_ACTOR,
        None,
        NYXBOT_GATEWAY_CREATOR_TOKEN_TTL_SECS,
        None,
        DelegationOrigin::Service,
    )
    .map(|(token, _)| token)
}

fn validate_delegation_actor(actor: &str) -> Result<(), AppError> {
    if actor == NYXBOT_GATEWAY_CREATOR_ACTOR {
        return Err(AppError::ValidationError(
            "Reserved delegation actor".into(),
        ));
    }
    Ok(())
}

/// Generate a delegated access token (RFC 8693).
///
/// Like a regular access token, but with:
/// - `act.sub` claim identifying the acting service
/// - `delegated: true` flag
/// - Constrained scope (only delegation-specific scopes)
/// - Configurable short TTL
pub fn generate_delegated_access_token(
    keys: &JwtKeys,
    config: &AppConfig,
    user_id: &Uuid,
    scope: &str,
    acting_client_id: &str,
    ttl_secs: i64,
    restrictions: Option<&TokenRestrictionClaims>,
) -> Result<String, AppError> {
    validate_delegation_actor(acting_client_id)?;
    generate_delegated_access_token_inner(
        keys,
        config,
        user_id,
        scope,
        acting_client_id,
        None,
        ttl_secs,
        restrictions,
        DelegationOrigin::Service,
    )
    .map(|(token, _)| token)
}

/// Generate a delegated token that distinguishes the RFC 8693 actor from the
/// registered OAuth client receiving the token. Returns the token and its JTI
/// so callers can anchor high-value capabilities in online grant state.
#[allow(clippy::too_many_arguments)]
pub fn generate_delegated_access_token_for_client<'a>(
    keys: &JwtKeys,
    config: impl Into<TokenIssuer<'a>>,
    user_id: &Uuid,
    scope: &str,
    acting_client_id: &str,
    receiving_client_id: Option<&str>,
    ttl_secs: i64,
    restrictions: Option<&TokenRestrictionClaims>,
) -> Result<(String, String), AppError> {
    validate_delegation_actor(acting_client_id)?;
    generate_delegated_access_token_inner(
        keys,
        config,
        user_id,
        scope,
        acting_client_id,
        receiving_client_id,
        ttl_secs,
        restrictions,
        DelegationOrigin::Oauth,
    )
}

#[allow(clippy::too_many_arguments)]
fn generate_delegated_access_token_inner<'a>(
    keys: &JwtKeys,
    config: impl Into<TokenIssuer<'a>>,
    user_id: &Uuid,
    scope: &str,
    acting_client_id: &str,
    receiving_client_id: Option<&str>,
    ttl_secs: i64,
    restrictions: Option<&TokenRestrictionClaims>,
    origin: DelegationOrigin,
) -> Result<(String, String), AppError> {
    let selected = config.into();
    let config = selected.config;
    let now = Utc::now().timestamp();
    let jti = Uuid::new_v4().to_string();

    let claims = Claims {
        delegation_origin: Some(origin),
        oauth_lineage: restrictions.and_then(|restrictions| restrictions.oauth_lineage.clone()),
        sub: user_id.to_string(),
        iss: selected.issuer.to_owned(),
        aud: selected.audience().to_owned(),
        exp: now + ttl_secs,
        iat: now,
        jti: jti.clone(),
        scope: scope.to_string(),
        token_type: "access".to_string(),
        client_id: receiving_client_id.map(String::from),
        roles: None,
        groups: None,
        permissions: None,
        sid: None,
        act: Some(ActorClaim {
            sub: acting_client_id.to_string(),
        }),
        delegated: Some(true),
        sa: None,
        sgen: None,
        cnf: None,
        relay: None,
        relay_api_key_id: None,
        relay_guest_assignment: None,
        relay_api_key_name: None,
        relay_allowed_service_ids: None,
        relay_allowed_node_ids: None,
        relay_allow_all_services: None,
        relay_allow_all_nodes: None,
        resources: restrictions
            .and_then(|r| r.resources.as_ref().map(|v| config.canonical_resources(v))),
        allowed_service_ids: restrictions.and_then(|r| r.allowed_service_ids.as_ref().cloned()),
        allow_all_services: restrictions.and_then(|r| r.allow_all_services),
        allowed_node_ids: restrictions.and_then(|r| r.allowed_node_ids.as_ref().cloned()),
        allow_all_nodes: restrictions.and_then(|r| r.allow_all_nodes),
        protected_consent: None,
        assistant_forward: None,
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(keys.kid.clone());

    let token = encode(&header, &claims, &keys.encoding)
        .map_err(|e| AppError::Internal(format!("Failed to encode delegated token: {e}")))?;
    Ok((token, jti))
}

/// Optional auth context data to embed in ID token claims.
pub struct IdTokenAuthContext {
    pub roles: Option<Vec<String>>,
    pub groups: Option<Vec<String>>,
    pub acr: Option<String>,
    pub amr: Option<Vec<String>>,
    pub auth_time: Option<i64>,
    pub sid: Option<String>,
}

/// Generate an OIDC ID token.
#[allow(clippy::too_many_arguments)]
pub fn generate_id_token<'a>(
    keys: &JwtKeys,
    config: impl Into<TokenIssuer<'a>>,
    user_id: &Uuid,
    email: Option<&str>,
    email_verified: Option<bool>,
    name: Option<&str>,
    picture: Option<&str>,
    audience: &str,
    nonce: Option<&str>,
    access_token: Option<&str>,
    auth_ctx: Option<&IdTokenAuthContext>,
) -> Result<String, AppError> {
    let selected = config.into();
    let now = Utc::now().timestamp();

    // Compute at_hash per OIDC Core Section 3.1.3.6: left half of SHA-256
    // of the access token, base64url-encoded.
    let at_hash = access_token.map(|token| {
        let mut hasher = Sha256::new();
        hasher.update(token.as_bytes());
        let full_hash = hasher.finalize();
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&full_hash[..16])
    });

    let claims = IdTokenClaims {
        sub: user_id.to_string(),
        iss: selected.issuer.to_owned(),
        aud: audience.to_string(),
        exp: now + 3600, // ID tokens are valid for 1 hour
        iat: now,
        email: email.map(String::from),
        email_verified,
        name: name.map(String::from),
        picture: picture.map(String::from),
        nonce: nonce.map(String::from),
        at_hash,
        roles: auth_ctx.and_then(|c| c.roles.clone()),
        groups: auth_ctx.and_then(|c| c.groups.clone()),
        acr: auth_ctx.and_then(|c| c.acr.clone()),
        amr: auth_ctx.and_then(|c| c.amr.clone()),
        auth_time: auth_ctx.and_then(|c| c.auth_time),
        sid: auth_ctx.and_then(|c| c.sid.clone()),
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(keys.kid.clone());

    encode(&header, &claims, &keys.encoding)
        .map_err(|e| AppError::Internal(format!("Failed to encode ID token: {e}")))
}

/// Issue a short-lived subject assertion that carries no application authority.
pub fn generate_browser_sso_id_token(
    keys: &JwtKeys,
    issuer: &str,
    subject: &Uuid,
    audience: &str,
    nonce: &str,
    access_token: &str,
    ttl: i64,
) -> Result<String, AppError> {
    let iat = Utc::now().timestamp();
    let hash = Sha256::digest(access_token.as_bytes());
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(keys.kid.clone());
    encode(&header, &serde_json::json!({
        "iss": issuer, "sub": subject, "aud": audience, "iat": iat, "exp": iat + ttl,
        "nonce": nonce, "at_hash": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&hash[..16]),
    }), &keys.encoding)
    .map_err(|_| AppError::Internal("Could not sign browser SSO assertion".into()))
}

/// Extract the RSA public key as a JWK (JSON Web Key) for the JWKS endpoint.
pub fn public_key_jwk(public_pem: &str) -> Result<serde_json::Value, AppError> {
    use base64::Engine as _;

    let pub_key = key_material::parse_public(public_pem)?;

    let n_bytes = pub_key.n().to_bytes_be();
    let e_bytes = pub_key.e().to_bytes_be();

    let n_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&n_bytes);
    let e_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&e_bytes);

    // Stable kid derived from SHA-256 of the modulus
    let mut hasher = Sha256::new();
    hasher.update(&n_bytes);
    let kid = hex::encode(&hasher.finalize()[..8]);

    Ok(serde_json::json!({
        "kty": "RSA",
        "use": "sig",
        "alg": "RS256",
        "kid": kid,
        "n": n_b64,
        "e": e_b64,
    }))
}

/// Generate an access token for a service account.
///
/// Like a regular access token, but with `sa: true` and no RBAC claims
/// embedded (RBAC is resolved at request time for service accounts).
pub fn generate_service_account_token(
    keys: &JwtKeys,
    config: &AppConfig,
    service_account_id: &str,
    scope: &str,
    ttl_secs: i64,
    credential_generation: i64,
) -> Result<(String, String), AppError> {
    let selected = TokenIssuer::from(config);
    let now = Utc::now().timestamp();
    let jti = Uuid::new_v4().to_string();

    let claims = Claims {
        delegation_origin: None,
        oauth_lineage: None,
        sub: service_account_id.to_string(),
        iss: selected.issuer.to_owned(),
        aud: selected.audience().to_owned(),
        exp: now + ttl_secs,
        iat: now,
        jti: jti.clone(),
        scope: scope.to_string(),
        token_type: "access".to_string(),
        client_id: None,
        roles: None,
        groups: None,
        permissions: None,
        sid: None,
        act: None,
        delegated: None,
        sa: Some(true),
        sgen: Some(credential_generation),
        cnf: None,
        relay: None,
        relay_api_key_id: None,
        relay_guest_assignment: None,
        relay_api_key_name: None,
        relay_allowed_service_ids: None,
        relay_allowed_node_ids: None,
        relay_allow_all_services: None,
        relay_allow_all_nodes: None,
        resources: None,
        allowed_service_ids: None,
        allow_all_services: None,
        allowed_node_ids: None,
        allow_all_nodes: None,
        protected_consent: None,
        assistant_forward: None,
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(keys.kid.clone());

    let token = encode(&header, &claims, &keys.encoding)
        .map_err(|e| AppError::Internal(format!("Failed to encode SA token: {e}")))?;

    Ok((token, jti))
}

/// Verify and decode an access or refresh token.
pub fn verify_token(keys: &JwtKeys, config: &AppConfig, token: &str) -> Result<Claims, AppError> {
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&config.accepted_jwt_issuers());
    validation.set_audience(&config.accepted_jwt_audiences());

    let token_data =
        decode::<Claims>(token, keys.decoding_key(token)?, &validation).map_err(|e| {
            match e.kind() {
                jsonwebtoken::errors::ErrorKind::ExpiredSignature => AppError::TokenExpired,
                _ => AppError::Unauthorized("Invalid token".to_string()),
            }
        })?;

    // TOMBSTONE (retire after the delegation-token migration drains): the
    // assistant bridge no longer mints `assistant_forward` tokens — it now
    // forwards a standard delegated access token (see
    // `handlers::assistant::forward`). This rejection stays for one deploy so
    // any cut-4 token still held by Aevatar (<=300s + skew) keeps being
    // refused; without it, serde would ignore the unknown claim and the old
    // token would decode as an ordinary access token, reopening the replay
    // hole. Safe to delete once no pre-migration token can still be live.
    if token_data.claims.assistant_forward == Some(true) {
        return Err(AppError::Unauthorized("Invalid token".to_string()));
    }

    Ok(token_data.claims)
}

/// Verify and decode a relay reply token.
#[cfg(test)]
pub fn validate_relay_reply_token(
    keys: &JwtKeys,
    config: &AppConfig,
    token: &str,
) -> Result<RelayReplyClaims, AppError> {
    decode_relay_reply_token(keys, config, token, &[RELAY_REPLY_AUDIENCE])
}

pub(crate) fn validate_channel_reply_token(
    keys: &JwtKeys,
    config: &AppConfig,
    token: &str,
) -> Result<RelayReplyClaims, AppError> {
    decode_relay_reply_token(
        keys,
        config,
        token,
        &[RELAY_REPLY_AUDIENCE, GUEST_RELAY_REPLY_AUDIENCE],
    )
}

pub(crate) fn validate_guest_relay_data_token(
    keys: &JwtKeys,
    config: &AppConfig,
    token: &str,
) -> Result<RelayReplyClaims, AppError> {
    decode_relay_reply_token(keys, config, token, &[GUEST_RELAY_DATA_AUDIENCE])
}

fn decode_relay_reply_token(
    keys: &JwtKeys,
    config: &AppConfig,
    token: &str,
    allowed_audiences: &[&str],
) -> Result<RelayReplyClaims, AppError> {
    let mut validation = Validation::new(Algorithm::RS256);
    // Expiry, audience, and required-claim enforcement is done manually below
    // against `RelayReplyClaims` so the ordering matches the locked design in
    // issue #469 and we can apply a symmetric clock-skew window to `exp`.
    validation.validate_exp = false;
    validation.validate_nbf = false;
    validation.validate_aud = false;
    validation.required_spec_claims.clear();

    let token_data = decode::<RelayReplyClaims>(token, keys.decoding_key(token)?, &validation)
        .map_err(|_| AppError::Unauthorized("Invalid relay reply token".to_string()))?;

    let claims = token_data.claims;
    let now = Utc::now().timestamp();

    claims.require_unexpired()?;
    if claims.iat > now + RELAY_REPLY_CLOCK_SKEW_SECS {
        return Err(AppError::Unauthorized(
            "Invalid relay reply token".to_string(),
        ));
    }
    if claims.exp < claims.iat
        || claims.exp - claims.iat > config.jwt_relay_reply_ttl_secs + RELAY_REPLY_CLOCK_SKEW_SECS
    {
        return Err(AppError::Unauthorized(
            "Invalid relay reply token".to_string(),
        ));
    }

    if claims.token_type != RELAY_REPLY_TOKEN_TYPE
        || !allowed_audiences.contains(&claims.aud.as_str())
        || !config.accepts_jwt_issuer(&claims.iss)
    {
        return Err(AppError::Unauthorized(
            "Invalid relay reply token".to_string(),
        ));
    }

    Ok(claims)
}

/// Verify and decode a relay callback token.
///
/// Downstream consumers (e.g. Aevatar, the Agent Event Gateway) verify these
/// via the public JWKS. NyxID verifies them itself only where it is the
/// callback receiver: NyxBot's direct channel relay endpoint.
pub fn validate_relay_callback_token(
    keys: &JwtKeys,
    config: &AppConfig,
    token: &str,
) -> Result<RelayCallbackClaims, AppError> {
    let mut validation = Validation::new(Algorithm::RS256);
    // Expiry, audience, and required-claim enforcement is done manually below
    // against `RelayCallbackClaims` so we can apply the callback-specific
    // clock-skew and TTL limits.
    validation.validate_exp = false;
    validation.validate_nbf = false;
    validation.validate_aud = false;
    validation.required_spec_claims.clear();

    let token_data =
        decode::<RelayCallbackClaims>(token, keys.decoding_key(token)?, &validation)
            .map_err(|_| AppError::Unauthorized("Invalid relay callback token".to_string()))?;

    let claims = token_data.claims;
    let now = Utc::now().timestamp();

    if claims.exp + RELAY_CALLBACK_CLOCK_SKEW_SECS <= now {
        return Err(AppError::TokenExpired);
    }
    if claims.iat > now + RELAY_CALLBACK_CLOCK_SKEW_SECS {
        return Err(AppError::Unauthorized(
            "Invalid relay callback token".to_string(),
        ));
    }
    if claims.exp < claims.iat
        || claims.exp - claims.iat
            > config.jwt_relay_callback_ttl_secs + RELAY_CALLBACK_CLOCK_SKEW_SECS
    {
        return Err(AppError::Unauthorized(
            "Invalid relay callback token".to_string(),
        ));
    }

    if claims.token_type != RELAY_CALLBACK_TOKEN_TYPE
        || claims.aud != RELAY_CALLBACK_AUDIENCE
        || !config.accepts_jwt_issuer(&claims.iss)
    {
        return Err(AppError::Unauthorized(
            "Invalid relay callback token".to_string(),
        ));
    }

    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs1::EncodeRsaPrivateKey;

    fn reply_claims(config: &AppConfig) -> RelayReplyClaims {
        let now = Utc::now().timestamp();
        RelayReplyClaims {
            iss: config.jwt_issuer.clone(),
            aud: RELAY_REPLY_AUDIENCE.to_string(),
            exp: now + config.jwt_relay_reply_ttl_secs,
            iat: now,
            jti: Uuid::new_v4().to_string(),
            token_type: RELAY_REPLY_TOKEN_TYPE.to_string(),
            api_key_id: Uuid::new_v4().to_string(),
            conversation_id: Uuid::new_v4().to_string(),
            inbound_message_id: Uuid::new_v4().to_string(),
            platform: "lark".to_string(),
        }
    }

    fn callback_claims(config: &AppConfig) -> RelayCallbackClaims {
        let now = Utc::now().timestamp();
        RelayCallbackClaims {
            iss: config.jwt_issuer.clone(),
            aud: RELAY_CALLBACK_AUDIENCE.to_string(),
            exp: now + config.jwt_relay_callback_ttl_secs,
            iat: now,
            jti: Uuid::new_v4().to_string(),
            token_type: RELAY_CALLBACK_TOKEN_TYPE.to_string(),
            api_key_id: Uuid::new_v4().to_string(),
            message_id: Uuid::new_v4().to_string(),
            platform: "lark".to_string(),
            body_sha256: hex::encode(Sha256::digest(b"{\"message_id\":\"test\"}")),
        }
    }

    fn encode_reply_claims(keys: &JwtKeys, claims: &RelayReplyClaims) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(keys.kid.clone());
        encode(&header, claims, &keys.encoding).expect("encode relay reply claims")
    }

    fn encode_callback_claims(keys: &JwtKeys, claims: &RelayCallbackClaims) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(keys.kid.clone());
        encode(&header, claims, &keys.encoding).expect("encode relay callback claims")
    }

    /// Generate a test RSA key pair (2048-bit for speed) and return JwtKeys + AppConfig.
    fn test_keys_and_config() -> (JwtKeys, AppConfig) {
        let mut rng = rand::thread_rng();
        let private_key = RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let public_key = private_key.to_public_key();

        let private_pem = private_key
            .to_pkcs1_pem(rsa::pkcs1::LineEnding::LF)
            .unwrap();
        let public_pem = public_key.to_pkcs1_pem(rsa::pkcs1::LineEnding::LF).unwrap();

        let encoding = EncodingKey::from_rsa_pem(private_pem.as_bytes()).unwrap();
        let decoding = DecodingKey::from_rsa_pem(public_pem.as_bytes()).unwrap();

        let n_bytes = public_key.n().to_bytes_be();
        let mut hasher = Sha256::new();
        hasher.update(&n_bytes);
        let kid = hex::encode(&hasher.finalize()[..8]);

        let keys = JwtKeys {
            encoding,
            decoding,
            kid,
            retained: Default::default(),
            public_jwk: None,
        };

        let config = AppConfig {
            crash_reporting: Default::default(),
            port: 3001,
            shutdown_drain_timeout_secs: crate::config::DEFAULT_SHUTDOWN_DRAIN_TIMEOUT_SECS,
            admin_setup_secret_hash: None,
            auth_device_eight_char_codes: false,
            resource_request_proof_enabled: false,
            base_url: "http://localhost:3001".to_string(),
            chrono_probe_url: None,
            invocation_diagnostics_enabled: false,
            frontend_url: "http://localhost:3000".to_string(),
            database_url: "mongodb://localhost:27017/nyxid".to_string(),
            database_max_connections: 10,
            database_stall_restart_enabled: true,
            environment: "development".to_string(),
            jwt_private_key_path: "keys/private.pem".to_string(),
            jwt_public_key_path: "keys/public.pem".to_string(),
            jwt_retained_public_key_paths: Vec::new(),
            domain_aliases: Default::default(),
            jwt_issuer: "http://localhost:3001".to_string(),
            jwt_access_ttl_secs: 900,
            jwt_relay_reply_ttl_secs: 1800,
            jwt_relay_callback_ttl_secs: 300,
            jwt_relay_access_ttl_secs: 300,
            jwt_assistant_forward_ttl_secs: 300,
            jwt_refresh_ttl_secs: 604800,
            release_integrity_manifest_url: None,
            credential_accept_dist_dir: "frontend/dist/credential-accept".to_string(),
            google_client_id: None,
            google_client_secret: None,
            github_client_id: None,
            github_client_secret: None,
            apple_client_id: None,
            apple_team_id: None,
            apple_key_id: None,
            apple_private_key_path: None,
            smtp_host: None,
            smtp_port: None,
            smtp_username: None,
            smtp_password: None,
            smtp_from_address: None,
            encryption_key: Some("ab".repeat(32)),
            encryption_key_previous: None,
            allow_legacy_record_reads: true,
            contextual_record_writes: true,
            rate_limit_per_second: 10,
            rate_limit_burst: 30,
            cma_creation_outcome_epoch: None,
            platform_service_rate_limit_per_second: 2,
            platform_service_rate_limit_burst: 10,
            trusted_proxy_ips: vec![],
            rate_limit_exempt_ips: vec![],
            mtls_client_cert_header: None,
            broker_require_sender_constraint: false,
            broker_require_admin_capability: false,
            hmac_keyset_path: None,
            cli_pairing_hmac_key: None,
            audit_chain_hmac_key: None,
            billing_ledger_hmac_key: None,
            billing_exact_cutover_drained: false,
            chain_verify_interval_secs: 0,
            sa_token_ttl_secs: 3600,
            telemetry_dsn: None,
            telemetry_host: None,
            share_analytics: false,
            cookie_domain: None,
            browser_sso: Default::default(),
            telegram_bot_token: None,
            telegram_webhook_secret: None,
            telegram_webhook_url: None,
            telegram_bot_username: None,
            openai_apps_challenge_token: None,
            approval_expiry_interval_secs: 5,
            connect_link_expiry_sweep_interval_secs: 60,
            agent_key_login_sweep_interval_secs: 60,
            oauth_refresh_sweep_interval_secs: 600,
            oauth_refresh_sweep_window_secs: 900,
            connection_expiry_notifications: true,
            fcm_service_account_path: None,
            fcm_project_id: None,
            apns_key_path: None,
            apns_key_id: None,
            apns_team_id: None,
            apns_topic: None,
            android_app_package: None,
            android_app_sha256_cert_fingerprints: Vec::new(),
            mobile_app_return_schemes: Vec::new(),
            mobile_social_redirect_uris: Vec::new(),
            apns_sandbox: true,
            key_provider: "local".to_string(),
            aws_kms_key_arn: None,
            aws_kms_key_arn_previous: None,
            gcp_kms_key_name: None,
            gcp_kms_key_name_previous: None,
            instance_name: "test-backend".to_string(),
            automation_continuation_v2_enabled: false,
            security_rollout: Default::default(),
            admin_mfa_enforcement: Default::default(),
            auth_verification_legacy_cutoff_at: None,
            internal_bind_addr: "127.0.0.1:3002".to_string(),
            metrics_bind_addr: None,
            internal_advertise_url: "http://127.0.0.1:3002".to_string(),
            internal_dispatch_hmac_key: None,
            internal_auth_max_skew_secs: 30,
            internal_nonce_ttl_secs: 120,
            internal_duplex_handshake_timeout_secs: 5,
            node_owner_lease_ttl_secs: 90,
            node_owner_lease_renew_secs: 30,
            cluster_lease_ttl_secs: 30,
            cluster_lease_renew_secs: 10,
            cluster_slot_ttl_secs: 30,
            cluster_slot_renew_secs: 10,
            mcp_notification_poll_interval_ms: 250,
            mcp_notification_ttl_secs: 86_400,
            cors_allowed_origins: vec![],
            csrf_trusted_origins: vec![],
            node_heartbeat_interval_secs: 30,
            node_heartbeat_timeout_secs: 90,
            node_proxy_timeout_secs: 30,
            node_registration_token_ttl_secs: 3600,
            node_pending_credential_ttl_secs: 86_400,
            node_max_per_user: 10,
            node_max_ws_connections: 100,
            node_max_stream_duration_secs: 300,
            node_hmac_signing_enabled: true,
            zoho_lark_transfer_prerelease_drained: false,
            proxy_max_body_size: 100 * 1024 * 1024,
            llm_max_body_size: 10 * 1024 * 1024,
            proxy_stream_idle_timeout_secs: 60,
            ssh_max_sessions_per_user: 4,
            ssh_connect_timeout_secs: 10,
            ssh_max_tunnel_duration_secs: 3600,
            ws_passthrough_max_connections: 200,
            public_proxy_max_body_size:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_PROXY_MAX_BODY_SIZE,
            public_proxy_rate_limit_per_minute:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_PROXY_RATE_LIMIT_PER_MINUTE,
            public_mcp_rate_limit_per_minute:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_MCP_RATE_LIMIT_PER_MINUTE,
            channel_relay_callback_timeout_secs: 30,
            channel_poll_interval_secs: 30,
            channel_relay_max_bots_per_user: 5,
            channel_relay_message_ttl_days: 30,
            channel_media_max_bytes: 20 * 1024 * 1024,
            channel_relay_edit_rate_limit_per_second: 10,
            channel_relay_edit_rate_limit_burst: 20,
            channel_relay_initiate_rate_limit_per_second: 1,
            channel_relay_initiate_rate_limit_burst: 5,
            channel_event_rate_limit_per_second: 100,
            channel_event_rate_limit_burst: 200,
            channel_event_dedup_ttl_secs: 300,
            trigger_rate_limit_per_second: 10,
            trigger_rate_limit_burst: 20,
            trigger_payload_max_bytes: 256 * 1024,
            trigger_delivery_retention_hours: 72,
            oracle_task_retention_days: 30,
            cloud_response_cache_ttl_secs: 0,
            cloud_response_cache_max_entry_bytes: 1024 * 1024,
            cloud_response_cache_max_entries: 256,
            billing_enabled: false,
            sandbox_usage: Default::default(),
            billing_allocations_enabled: false,
            billing_stripe_purchases: None,
            billing_stripe_checkout_buyer_details: false,
            billing_country_tax: Default::default(),
            lago_api_url: None,
            lago_wallet_transfer_v1: false,
            lago_api_key: None,
            lago_plan_code: "starter".to_string(),
            lago_payment_provider_code: None,
            lago_webhook_secret: None,
            billing_fx_max_age_days: 90,
            billing_sg_gst_tax_codes: vec!["sg_gst_9".into()],
            billing_sg_entity_codes: vec![],
            lago_file_origin_allowlist: vec![],
            billing_reconcile_interval_secs: 300,
            billing_rate_cache_ttl_secs: 900,
            billing_reservation_abandon_secs: 600,
            billing_default_overdraft_cap_credits: 0,
            billing_fail_closed: false,
            billing_resale_enabled: false,
            email_auth_enabled: false,
            auto_verify_email: false,
        };

        (keys, config)
    }

    #[test]
    fn generate_and_verify_access_token() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let token = generate_access_token(
            &keys,
            &config,
            &user_id,
            "openid profile",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();

        let claims = verify_token(&keys, &config, &token).unwrap();
        assert_eq!(claims.sub, user_id.to_string());
        assert_eq!(claims.token_type, "access");
        assert_eq!(claims.scope, "openid profile");
        assert_eq!(claims.iss, "http://localhost:3001");
    }

    #[test]
    fn access_token_respects_ttl_override() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let token = generate_access_token(
            &keys,
            &config,
            &user_id,
            "openid",
            None,
            Some(300),
            None,
            None,
            None,
        )
        .unwrap();

        let claims = verify_token(&keys, &config, &token).unwrap();
        assert_eq!(claims.exp - claims.iat, 300);
    }

    #[test]
    fn access_token_can_carry_resource_restrictions_without_changing_audience() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let resources = vec!["http://localhost:3001/api/v1/proxy/s/openai".to_string()];
        let allowed_service_ids = vec!["svc-1".to_string()];
        let token = generate_access_token(
            &keys,
            &config,
            &user_id,
            "openid proxy",
            None,
            None,
            None,
            None,
            Some(AccessTokenRestrictions {
                resources: &resources,
                allowed_service_ids: &allowed_service_ids,
                allowed_node_ids: &[],
                allow_all_nodes: true,
            }),
        )
        .unwrap();

        let claims = verify_token(&keys, &config, &token).unwrap();
        assert_eq!(claims.aud, config.base_url);
        assert_eq!(claims.resources, Some(resources));
        assert_eq!(claims.allowed_service_ids, Some(allowed_service_ids));
        assert_eq!(claims.allow_all_services, Some(false));
    }

    #[test]
    fn access_token_without_restrictions_omits_resource_claims() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let token = generate_access_token(
            &keys, &config, &user_id, "openid", None, None, None, None, None,
        )
        .unwrap();

        let claims = verify_token(&keys, &config, &token).unwrap();
        assert!(claims.resources.is_none());
        assert!(claims.allow_all_services.is_none());
        assert!(claims.allowed_service_ids.is_none());
    }

    #[test]
    fn relay_access_token_uses_relay_ttl_not_access_ttl() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let agent_scope = RelayAgentScope {
            api_key_id: "key-123".to_string(),
            api_key_name: "agent".to_string(),
            allowed_service_ids: vec!["svc-1".to_string()],
            allowed_node_ids: vec![],
            allow_all_services: false,
            allow_all_nodes: true,
        };
        let token = generate_relay_access_token(
            &keys,
            &config,
            &user_id,
            "openid profile email proxy",
            None,
            &agent_scope,
        )
        .unwrap();

        let claims = verify_token(&keys, &config, &token).unwrap();
        assert_eq!(claims.relay, Some(true));
        assert_eq!(claims.token_type, "access");
        assert_eq!(claims.relay_api_key_id.as_deref(), Some("key-123"));
        assert_eq!(claims.relay_allow_all_services, Some(false));
        assert_eq!(
            claims.relay_allowed_service_ids.as_deref(),
            Some(["svc-1".to_string()].as_slice())
        );
        // Relay tokens are shipped to a client-controlled callback URL, so they
        // must use the dedicated (shorter) relay-access TTL, NOT the general
        // access-token TTL. In the test config these differ (300 vs 900).
        assert_eq!(claims.exp - claims.iat, config.jwt_relay_access_ttl_secs);
        assert_ne!(claims.exp - claims.iat, config.jwt_access_ttl_secs);
    }

    /// Decode an assistant forward token WITHOUT NyxID's inbound-purpose
    /// rejection — the downstream's view of the token (signature, issuer,
    /// audience only). `verify_token` intentionally refuses these.
    fn decode_as_downstream(keys: &JwtKeys, config: &AppConfig, token: &str) -> Claims {
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&config.accepted_jwt_issuers());
        validation.set_audience(&config.accepted_jwt_audiences());
        decode::<Claims>(token, &keys.decoding, &validation)
            .unwrap()
            .claims
    }

    #[test]
    fn assistant_forward_token_carries_the_outbound_claim_shape() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let resource = format!("{}/api/v1/proxy/s/aevatar", config.base_url);
        let token =
            generate_assistant_forward_access_token(&keys, &config, &user_id, &resource).unwrap();

        let claims = decode_as_downstream(&keys, &config, &token);
        assert_eq!(claims.sub, user_id.to_string());
        assert_eq!(claims.iss, config.jwt_issuer);
        assert_eq!(claims.aud, config.base_url);
        assert_eq!(claims.scope, "proxy");
        assert_eq!(claims.token_type, "access");
        assert_eq!(claims.assistant_forward, Some(true));
        assert_eq!(claims.resources.as_deref(), Some([resource].as_slice()));
        // Fail-closed restrictions: an empty allowlist matches no service.
        assert_eq!(claims.allowed_service_ids.as_deref(), Some([].as_slice()));
        assert_eq!(claims.allow_all_services, Some(false));
        // Outbound tokens leave the trust boundary; dedicated short TTL.
        assert_eq!(
            claims.exp - claims.iat,
            config.jwt_assistant_forward_ttl_secs
        );
        assert_ne!(claims.exp - claims.iat, config.jwt_access_ttl_secs);
    }

    #[test]
    fn assistant_forward_token_is_rejected_on_nyxid_re_entry() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let token = generate_assistant_forward_access_token(
            &keys,
            &config,
            &user_id,
            "https://nyx.example/api/v1/proxy/s/aevatar",
        )
        .unwrap();

        // The shared validator refuses the marker with the same generic
        // error as any invalid token — no oracle for the token class.
        match verify_token(&keys, &config, &token) {
            Err(AppError::Unauthorized(message)) => assert_eq!(message, "Invalid token"),
            other => panic!("expected generic Unauthorized, got {other:?}"),
        }
    }

    #[test]
    fn normal_token_generators_leave_assistant_forward_unset() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();

        let access =
            generate_access_token(&keys, &config, &user_id, "", None, None, None, None, None)
                .unwrap();
        assert_eq!(
            verify_token(&keys, &config, &access)
                .unwrap()
                .assistant_forward,
            None
        );

        let (refresh, _) = generate_refresh_token(&keys, &config, &user_id).unwrap();
        assert_eq!(
            verify_token(&keys, &config, &refresh)
                .unwrap()
                .assistant_forward,
            None
        );
    }

    #[test]
    fn generate_and_verify_refresh_token() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let (token, jti) = generate_refresh_token(&keys, &config, &user_id).unwrap();

        let claims = verify_token(&keys, &config, &token).unwrap();
        assert_eq!(claims.sub, user_id.to_string());
        assert_eq!(claims.token_type, "refresh");
        assert_eq!(claims.jti, jti);
        assert!(claims.scope.is_empty());
    }

    #[test]
    fn reissue_refresh_token_recreates_original_jwt() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let (token, jti) = generate_refresh_token(&keys, &config, &user_id).unwrap();
        let claims = verify_token(&keys, &config, &token).unwrap();

        let reissued =
            reissue_refresh_token(&keys, &config, &user_id, &jti, claims.iat, claims.exp).unwrap();

        assert_eq!(reissued, token);
    }

    #[test]
    fn verify_token_rejects_invalid_token() {
        let (keys, config) = test_keys_and_config();
        let result = verify_token(&keys, &config, "invalid.jwt.token");
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn verification_failure_classes_have_identical_public_responses() {
        use axum::{body::to_bytes, response::IntoResponse};
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let (keys, config) = test_keys_and_config();
        let valid = generate_access_token(
            &keys,
            &config,
            &Uuid::new_v4(),
            "",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let mut claims = verify_token(&keys, &config, &valid).unwrap();
        let missing_kid = encode(&Header::new(Algorithm::RS256), &claims, &keys.encoding).unwrap();
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(Uuid::new_v4().to_string());
        let unknown_kid = encode(&header, &claims, &keys.encoding).unwrap();
        header.alg = Algorithm::HS256;
        header.kid = Some(keys.kid.clone());
        let unsupported_algorithm = encode(
            &header,
            &claims,
            &EncodingKey::from_secret(crate::crypto::token::generate_random_token().as_bytes()),
        )
        .unwrap();
        let parts: Vec<_> = valid.split('.').collect();
        let mut signature = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        signature[0] ^= 1;
        let bad_signature = format!(
            "{}.{}.{}",
            parts[0],
            parts[1],
            URL_SAFE_NO_PAD.encode(signature)
        );
        let no_algorithm = format!(
            "{}.{}.",
            URL_SAFE_NO_PAD.encode(
                serde_json::to_vec(&serde_json::json!({"alg":"none","kid":keys.kid})).unwrap()
            ),
            parts[1],
        );
        header.alg = Algorithm::RS256;
        claims.iss = "https://wrong-issuer.example".into();
        let wrong_issuer = encode(&header, &claims, &keys.encoding).unwrap();
        claims.iss = config.jwt_issuer.clone();
        claims.aud = "wrong-audience".into();
        let wrong_audience = encode(&header, &claims, &keys.encoding).unwrap();
        let mut expected_body = None;
        for token in [
            "invalid.jwt.token".to_owned(),
            missing_kid,
            unknown_kid,
            unsupported_algorithm,
            no_algorithm,
            bad_signature,
            wrong_issuer,
            wrong_audience,
        ] {
            let error = verify_token(&keys, &config, &token).unwrap_err();
            assert!(
                matches!(&error, AppError::Unauthorized(message) if message == "Invalid token")
            );
            let response = error.into_response();
            assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["message"], "Unauthorized: Invalid token");
            if let Some(expected) = &expected_body {
                assert_eq!(&body, expected);
            } else {
                expected_body = Some(body);
            }
        }
        claims.aud = config.jwt_audience().to_owned();
        claims.exp = Utc::now().timestamp() - 3600;
        let expired = encode(&header, &claims, &keys.encoding).unwrap();
        assert!(matches!(
            verify_token(&keys, &config, &expired),
            Err(AppError::TokenExpired)
        ));
    }

    #[test]
    fn verify_token_rejects_expired_token() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let now = Utc::now().timestamp();

        let claims = Claims {
            delegation_origin: None,
            oauth_lineage: None,
            sub: user_id.to_string(),
            iss: config.jwt_issuer.clone(),
            aud: config.jwt_audience().to_owned(),
            exp: now - 3600, // expired 1 hour ago
            iat: now - 7200,
            jti: Uuid::new_v4().to_string(),
            scope: String::new(),
            token_type: "access".to_string(),
            client_id: None,
            roles: None,
            groups: None,
            permissions: None,
            sid: None,
            act: None,
            delegated: None,
            sa: None,
            sgen: None,
            cnf: None,
            relay: None,
            relay_api_key_id: None,
            relay_guest_assignment: None,
            relay_api_key_name: None,
            relay_allowed_service_ids: None,
            relay_allowed_node_ids: None,
            relay_allow_all_services: None,
            relay_allow_all_nodes: None,
            resources: None,
            allowed_service_ids: None,
            allow_all_services: None,
            allowed_node_ids: None,
            allow_all_nodes: None,
            protected_consent: None,
            assistant_forward: None,
        };

        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(keys.kid.clone());
        let token = encode(&header, &claims, &keys.encoding).unwrap();

        let result = verify_token(&keys, &config, &token);
        assert!(matches!(result, Err(AppError::TokenExpired)));
    }

    #[test]
    fn access_token_has_kid_header() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let token = generate_access_token(
            &keys, &config, &user_id, "openid", None, None, None, None, None,
        )
        .unwrap();

        // Decode header without validation to check kid
        let header = jsonwebtoken::decode_header(&token).unwrap();
        assert_eq!(header.kid, Some(keys.kid.clone()));
        assert_eq!(header.alg, Algorithm::RS256);
    }

    #[test]
    fn generate_id_token_basic() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let token = generate_id_token(
            &keys,
            &config,
            &user_id,
            Some("user@example.com"),
            Some(true),
            Some("Test User"),
            None,
            "test-client",
            Some("nonce123"),
            None,
            None,
        )
        .unwrap();

        // Verify we can decode it (use lenient validation since audience differs)
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&config.accepted_jwt_issuers());
        validation.set_audience(&["test-client"]);
        let decoded = decode::<IdTokenClaims>(&token, &keys.decoding, &validation).unwrap();
        assert_eq!(decoded.claims.sub, user_id.to_string());
        assert_eq!(decoded.claims.email, Some("user@example.com".to_string()));
        assert_eq!(decoded.claims.nonce, Some("nonce123".to_string()));
    }

    #[test]
    fn generate_id_token_with_at_hash() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let access_token = generate_access_token(
            &keys, &config, &user_id, "openid", None, None, None, None, None,
        )
        .unwrap();

        let id_token = generate_id_token(
            &keys,
            &config,
            &user_id,
            None,
            None,
            None,
            None,
            "test-client",
            None,
            Some(&access_token),
            None,
        )
        .unwrap();

        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&config.accepted_jwt_issuers());
        validation.set_audience(&["test-client"]);
        let decoded = decode::<IdTokenClaims>(&id_token, &keys.decoding, &validation).unwrap();
        assert!(decoded.claims.at_hash.is_some());
    }

    #[test]
    fn claims_serde_roundtrip() {
        let claims = Claims {
            delegation_origin: None,
            oauth_lineage: None,
            sub: "user-123".to_string(),
            iss: "nyxid".to_string(),
            aud: "http://localhost:3001".to_string(),
            exp: 1700000000,
            iat: 1699999000,
            jti: "jti-abc".to_string(),
            scope: "openid profile".to_string(),
            token_type: "access".to_string(),
            client_id: Some("client-123".to_string()),
            roles: None,
            groups: None,
            permissions: None,
            sid: None,
            act: None,
            delegated: None,
            sa: None,
            sgen: None,
            cnf: None,
            relay: None,
            relay_api_key_id: None,
            relay_guest_assignment: None,
            relay_api_key_name: None,
            relay_allowed_service_ids: None,
            relay_allowed_node_ids: None,
            relay_allow_all_services: None,
            relay_allow_all_nodes: None,
            resources: None,
            allowed_service_ids: None,
            allow_all_services: None,
            allowed_node_ids: None,
            allow_all_nodes: None,
            protected_consent: None,
            assistant_forward: None,
        };
        let json = serde_json::to_string(&claims).unwrap();
        let restored: Claims = serde_json::from_str(&json).unwrap();
        assert_eq!(claims.sub, restored.sub);
        assert_eq!(claims.token_type, restored.token_type);
    }

    #[test]
    fn generate_and_verify_delegated_token() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let token = generate_delegated_access_token(
            &keys,
            &config,
            &user_id,
            "llm:proxy",
            "test-client-id",
            300,
            None,
        )
        .unwrap();

        let claims = verify_token(&keys, &config, &token).unwrap();
        assert_eq!(claims.sub, user_id.to_string());
        assert_eq!(claims.token_type, "access");
        assert_eq!(claims.scope, "llm:proxy");
        assert_eq!(claims.delegated, Some(true));
        let act = claims.act.expect("act claim should be present");
        assert_eq!(act.sub, "test-client-id");
    }

    #[test]
    fn delegated_token_carries_resource_restrictions() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let restrictions = TokenRestrictionClaims {
            oauth_lineage: None,
            resources: Some(vec![
                "http://localhost:3001/api/v1/proxy/s/openai".to_string(),
            ]),
            allowed_service_ids: Some(vec!["svc-1".to_string()]),
            allow_all_services: Some(false),
            allowed_node_ids: Some(vec!["node-1".to_string()]),
            allow_all_nodes: Some(false),
        };
        let token = generate_delegated_access_token(
            &keys,
            &config,
            &user_id,
            "llm:proxy",
            "test-client-id",
            300,
            Some(&restrictions),
        )
        .unwrap();

        let claims = verify_token(&keys, &config, &token).unwrap();
        assert_eq!(claims.resources, restrictions.resources);
        assert_eq!(claims.allowed_service_ids, restrictions.allowed_service_ids);
        assert_eq!(claims.allow_all_services, restrictions.allow_all_services);
        assert_eq!(claims.allowed_node_ids, restrictions.allowed_node_ids);
        assert_eq!(claims.allow_all_nodes, restrictions.allow_all_nodes);
    }

    #[test]
    fn catalog_delegated_token_distinguishes_actor_and_receiving_client() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let restrictions = TokenRestrictionClaims {
            oauth_lineage: None,
            resources: Some(Vec::new()),
            allowed_service_ids: Some(Vec::new()),
            allow_all_services: Some(false),
            allowed_node_ids: Some(Vec::new()),
            allow_all_nodes: Some(false),
        };
        let (token, jti) = generate_delegated_access_token_for_client(
            &keys,
            &config,
            &user_id,
            "mcp:catalog:read",
            "nyxid-assistant",
            Some("aevatar"),
            300,
            Some(&restrictions),
        )
        .expect("generate catalog token");
        let claims = verify_token(&keys, &config, &token).expect("verify catalog token");
        assert_eq!(claims.sub, user_id.to_string());
        assert_eq!(claims.act.expect("actor claim").sub, "nyxid-assistant");
        assert_eq!(claims.client_id.as_deref(), Some("aevatar"));
        assert_eq!(claims.jti, jti);
    }

    #[test]
    fn token_restriction_claims_from_auth_user_preserves_resources() {
        let resources = Some(vec![
            "http://localhost:3001/api/v1/proxy/s/openai".to_string(),
        ]);
        let allowed_service_ids = vec!["svc-1".to_string()];
        let auth_user = crate::mw::auth::AuthUser {
            execution_enrolled: false,
            execution_permission: None,
            mfa_assured: false,
            mfa_enabled: None,
            org_agent_access: None,
            assistant_group_id: None,
            assistant_agent_owner_id: None,
            assistant_operation_scopes: Default::default(),
            assistant_turn_fence: None,
            assistant_chat: None,
            user_id: Uuid::new_v4(),
            session_id: None,
            scope: "llm:proxy".to_string(),
            acting_client_id: Some("test-client-id".to_string()),
            oauth_client_id: None,
            token_jti: None,
            oauth_lineage: None,
            approval_owner_user_id: None,
            auth_method: crate::mw::auth::AuthMethod::Delegated,
            allow_all_services: false,
            allow_all_nodes: true,
            allowed_service_ids: allowed_service_ids.clone(),
            resource_uris: resources.clone(),
            allowed_node_ids: vec![],
            api_key_id: None,
            api_key_name: None,
            api_key_credential_id: None,
            api_key_purpose: crate::models::api_key::ApiKeyPurpose::General,
            rate_limit_per_second: None,
            rate_limit_burst: None,
            ip_address: None,
            user_agent: None,
        };

        let restrictions = TokenRestrictionClaims::from_auth_user(&auth_user);

        assert_eq!(restrictions.resources, resources);
        assert_eq!(restrictions.allowed_service_ids, Some(allowed_service_ids));
        assert_eq!(restrictions.allow_all_services, Some(false));
    }

    #[test]
    fn delegated_token_respects_ttl() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let token =
            generate_delegated_access_token(&keys, &config, &user_id, "llm:proxy", "svc", 60, None)
                .unwrap();

        let claims = verify_token(&keys, &config, &token).unwrap();
        // TTL should be ~60 seconds (allow 2s tolerance for test execution time)
        let ttl = claims.exp - claims.iat;
        assert_eq!(ttl, 60);
    }

    #[test]
    fn claims_without_act_deserialize_fine() {
        // Verify that tokens without act/delegated fields still deserialize
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let token = generate_access_token(
            &keys, &config, &user_id, "openid", None, None, None, None, None,
        )
        .unwrap();

        let claims = verify_token(&keys, &config, &token).unwrap();
        assert!(claims.act.is_none());
        assert!(claims.delegated.is_none());
    }

    #[test]
    fn id_token_claims_skip_none_at_hash() {
        let claims = IdTokenClaims {
            sub: "user-123".to_string(),
            iss: "nyxid".to_string(),
            aud: "client-1".to_string(),
            exp: 1700000000,
            iat: 1699999000,
            email: None,
            email_verified: None,
            name: None,
            picture: None,
            nonce: None,
            at_hash: None,
            roles: None,
            groups: None,
            acr: None,
            amr: None,
            auth_time: None,
            sid: None,
        };
        let json = serde_json::to_value(&claims).unwrap();
        // at_hash should be absent when None (skip_serializing_if)
        assert!(json.get("at_hash").is_none());
        // New optional fields should also be absent when None
        assert!(json.get("roles").is_none());
        assert!(json.get("groups").is_none());
        assert!(json.get("acr").is_none());
        assert!(json.get("amr").is_none());
        assert!(json.get("auth_time").is_none());
        assert!(json.get("sid").is_none());
    }

    #[test]
    fn generate_and_verify_service_account_token() {
        let (keys, config) = test_keys_and_config();
        let sa_id = Uuid::new_v4().to_string();
        let (token, jti) =
            generate_service_account_token(&keys, &config, &sa_id, "proxy:* llm:proxy", 3600, 0)
                .unwrap();

        let claims = verify_token(&keys, &config, &token).unwrap();
        assert_eq!(claims.sub, sa_id);
        assert_eq!(claims.token_type, "access");
        assert_eq!(claims.scope, "proxy:* llm:proxy");
        assert_eq!(claims.sa, Some(true));
        assert_eq!(claims.jti, jti);
        assert!(claims.act.is_none());
        assert!(claims.delegated.is_none());
        assert!(claims.roles.is_none());
        assert!(claims.groups.is_none());
        assert!(claims.sid.is_none());
    }

    #[test]
    fn service_account_token_respects_ttl() {
        let (keys, config) = test_keys_and_config();
        let sa_id = Uuid::new_v4().to_string();
        let (token, _) =
            generate_service_account_token(&keys, &config, &sa_id, "proxy:*", 120, 0).unwrap();

        let claims = verify_token(&keys, &config, &token).unwrap();
        let ttl = claims.exp - claims.iat;
        assert_eq!(ttl, 120);
    }

    #[test]
    fn sa_claim_skipped_when_none() {
        let (keys, config) = test_keys_and_config();
        let user_id = Uuid::new_v4();
        let token = generate_access_token(
            &keys, &config, &user_id, "openid", None, None, None, None, None,
        )
        .unwrap();

        let claims = verify_token(&keys, &config, &token).unwrap();
        assert!(claims.sa.is_none());

        // Verify the JSON doesn't include "sa" when None
        let json = serde_json::to_string(&claims).unwrap();
        assert!(!json.contains("\"sa\""));
    }

    #[test]
    fn generate_and_validate_relay_reply_token_round_trip() {
        let (keys, config) = test_keys_and_config();
        let api_key_id = Uuid::new_v4().to_string();
        let conversation_id = Uuid::new_v4().to_string();
        let inbound_message_id = Uuid::new_v4().to_string();

        let token = generate_relay_reply_token(
            &keys,
            &config,
            &api_key_id,
            &conversation_id,
            &inbound_message_id,
            "telegram",
        )
        .unwrap();

        let claims = validate_relay_reply_token(&keys, &config, &token).unwrap();
        assert_eq!(claims.api_key_id, api_key_id);
        assert_eq!(claims.conversation_id, conversation_id);
        assert_eq!(claims.inbound_message_id, inbound_message_id);
        assert_eq!(claims.platform, "telegram");
        assert_eq!(claims.aud, RELAY_REPLY_AUDIENCE);
        assert_eq!(claims.token_type, RELAY_REPLY_TOKEN_TYPE);
    }

    #[test]
    fn relay_reply_token_rejects_wrong_audience() {
        let (keys, config) = test_keys_and_config();
        let mut claims = reply_claims(&config);
        claims.aud = config.base_url.clone();
        let token = encode_reply_claims(&keys, &claims);

        let result = validate_relay_reply_token(&keys, &config, &token);
        assert!(matches!(result, Err(AppError::Unauthorized(_))));
    }

    #[test]
    fn relay_reply_token_rejects_wrong_signature() {
        let (_other_keys, config) = test_keys_and_config();
        let (keys_a, _) = test_keys_and_config();
        let (keys_b, _) = test_keys_and_config();
        let claims = reply_claims(&config);
        let token = encode_reply_claims(&keys_a, &claims);

        let result = validate_relay_reply_token(&keys_b, &config, &token);
        assert!(matches!(result, Err(AppError::Unauthorized(_))));
    }

    #[test]
    fn relay_reply_token_rejects_expired_token() {
        let (keys, config) = test_keys_and_config();
        let now = Utc::now().timestamp();
        // Past the clock-skew tolerance window, so it's unambiguously expired.
        let claims = RelayReplyClaims {
            exp: now - RELAY_REPLY_CLOCK_SKEW_SECS - 5,
            iat: now - RELAY_REPLY_CLOCK_SKEW_SECS - 15,
            ..reply_claims(&config)
        };
        let token = encode_reply_claims(&keys, &claims);

        let result = validate_relay_reply_token(&keys, &config, &token);
        assert!(matches!(result, Err(AppError::TokenExpired)));
    }

    #[test]
    fn relay_reply_token_accepts_within_clock_skew_of_exp() {
        let (keys, config) = test_keys_and_config();
        let now = Utc::now().timestamp();
        let claims = RelayReplyClaims {
            exp: now - 1,
            iat: now - 10,
            ..reply_claims(&config)
        };
        let token = encode_reply_claims(&keys, &claims);

        validate_relay_reply_token(&keys, &config, &token)
            .expect("token just past exp but within skew should still validate");
    }

    #[test]
    fn relay_reply_token_rejects_wrong_token_type() {
        let (keys, config) = test_keys_and_config();
        let mut claims = reply_claims(&config);
        claims.token_type = "access".to_string();
        let token = encode_reply_claims(&keys, &claims);

        let result = validate_relay_reply_token(&keys, &config, &token);
        assert!(matches!(result, Err(AppError::Unauthorized(_))));
    }

    #[test]
    fn generate_and_validate_relay_callback_token_round_trip() {
        let (keys, config) = test_keys_and_config();
        let jti = Uuid::new_v4().to_string();
        let api_key_id = Uuid::new_v4().to_string();
        let message_id = Uuid::new_v4().to_string();
        let body_sha256 = hex::encode(Sha256::digest(b"{\"message_id\":\"callback\"}"));

        let token = generate_relay_callback_token(
            &keys,
            &config,
            &jti,
            &api_key_id,
            &message_id,
            "telegram",
            &body_sha256,
        )
        .unwrap();

        let claims = validate_relay_callback_token(&keys, &config, &token).unwrap();
        assert_eq!(claims.jti, jti);
        assert_eq!(claims.api_key_id, api_key_id);
        assert_eq!(claims.message_id, message_id);
        assert_eq!(claims.platform, "telegram");
        assert_eq!(claims.body_sha256, body_sha256);
        assert_eq!(claims.aud, RELAY_CALLBACK_AUDIENCE);
        assert_eq!(claims.token_type, RELAY_CALLBACK_TOKEN_TYPE);
        assert_eq!(claims.iss, config.jwt_issuer);
    }

    #[test]
    fn relay_callback_token_has_kid_header() {
        let (keys, config) = test_keys_and_config();
        let claims = callback_claims(&config);
        let token = encode_callback_claims(&keys, &claims);

        let header = jsonwebtoken::decode_header(&token).unwrap();
        assert_eq!(header.kid, Some(keys.kid.clone()));
        assert_eq!(header.alg, Algorithm::RS256);
    }

    #[test]
    fn relay_callback_token_rejects_wrong_audience() {
        let (keys, config) = test_keys_and_config();
        let mut claims = callback_claims(&config);
        claims.aud = config.base_url.clone();
        let token = encode_callback_claims(&keys, &claims);

        let result = validate_relay_callback_token(&keys, &config, &token);
        assert!(matches!(result, Err(AppError::Unauthorized(_))));
    }

    #[test]
    fn relay_callback_token_rejects_wrong_signature() {
        let (_other_keys, config) = test_keys_and_config();
        let (keys_a, _) = test_keys_and_config();
        let (keys_b, _) = test_keys_and_config();
        let claims = callback_claims(&config);
        let token = encode_callback_claims(&keys_a, &claims);

        let result = validate_relay_callback_token(&keys_b, &config, &token);
        assert!(matches!(result, Err(AppError::Unauthorized(_))));
    }

    #[test]
    fn relay_callback_token_rejects_expired_token() {
        let (keys, config) = test_keys_and_config();
        let now = Utc::now().timestamp();
        let claims = RelayCallbackClaims {
            exp: now - RELAY_CALLBACK_CLOCK_SKEW_SECS - 5,
            iat: now - RELAY_CALLBACK_CLOCK_SKEW_SECS - 15,
            ..callback_claims(&config)
        };
        let token = encode_callback_claims(&keys, &claims);

        let result = validate_relay_callback_token(&keys, &config, &token);
        assert!(matches!(result, Err(AppError::TokenExpired)));
    }

    #[test]
    fn relay_callback_token_accepts_within_clock_skew_of_exp() {
        let (keys, config) = test_keys_and_config();
        let now = Utc::now().timestamp();
        let claims = RelayCallbackClaims {
            exp: now - 1,
            iat: now - 10,
            ..callback_claims(&config)
        };
        let token = encode_callback_claims(&keys, &claims);

        validate_relay_callback_token(&keys, &config, &token)
            .expect("token just past exp but within skew should still validate");
    }

    #[test]
    fn relay_callback_token_rejects_wrong_token_type() {
        let (keys, config) = test_keys_and_config();
        let mut claims = callback_claims(&config);
        claims.token_type = "access".to_string();
        let token = encode_callback_claims(&keys, &claims);

        let result = validate_relay_callback_token(&keys, &config, &token);
        assert!(matches!(result, Err(AppError::Unauthorized(_))));
    }
}

#[cfg(test)]
#[path = "jwt_domain_alias_tests.rs"]
mod domain_alias_tests;
