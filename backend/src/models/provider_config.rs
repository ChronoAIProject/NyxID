use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "provider_configs";

fn default_credential_mode() -> String {
    "admin".to_string()
}

fn default_token_endpoint_auth_method() -> String {
    "client_secret_post".to_string()
}

fn default_device_code_format() -> String {
    "rfc8628".to_string()
}

fn default_revocation_style() -> String {
    "rfc7009".to_string()
}

fn default_revocation_auth() -> String {
    "inherit".to_string()
}

pub fn default_request_encoding() -> String {
    "form".to_string()
}

fn default_supports_oauth_scopes() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevocationEffectScope {
    TokenOnly,
    GrantWide,
    /// Reviewed API has distinct single-token and whole-grant endpoints.
    RequestScoped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevocationConfig {
    /// Explicitly reviewed remote effect scope. Absent legacy/default-false
    /// metadata does not prove RFC 7009 revocation is limited to one token.
    /// This is privileged provider configuration, never inferred from token
    /// inequality or local connection identity.
    #[serde(default)]
    pub effect_scope: Option<RevocationEffectScope>,
    /// RFC 7009 form encoding, or a JSON token object without the optional hint.
    #[serde(default = "default_request_encoding")]
    pub request_encoding: String,
    #[serde(default = "default_revocation_style")]
    pub style: String,
    pub url: String,
    #[serde(default = "default_revocation_auth")]
    pub auth: String,
    #[serde(default)]
    pub revokes_grant: bool,
}

/// Only protocol version dates are public OAuth metadata. Arbitrary header
/// values belong in encrypted credential storage, never in this map.
pub fn is_public_oauth_header(name: &str, value: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "notion-version" | "anthropic-version"
    ) && value.len() == 10
        && chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .is_ok_and(|date| date.format("%Y-%m-%d").to_string() == value)
}

mod public_oauth_headers {
    use super::*;

    pub fn serialize<S: serde::Serializer>(
        headers: &HashMap<String, String>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        if headers
            .iter()
            .any(|(name, value)| !is_public_oauth_header(name, value))
        {
            return Err(serde::ser::Error::custom(
                "OAuth headers must be allowlisted version dates",
            ));
        }
        headers.serialize(serializer)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<HashMap<String, String>, D::Error> {
        let mut headers = HashMap::<String, String>::deserialize(deserializer)?;
        // Old documents could contain arbitrary plaintext. Never expose or send
        // those values, even before startup cleanup has visited the row.
        headers.retain(|name, value| is_public_oauth_header(name, value));
        Ok(headers)
    }
}

/// Admin-owned managed application contract. No private key material belongs here.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApexEnvironment {
    Sandbox,
    Production,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ApexProfile {
    pub environment: ApexEnvironment,
    #[serde(default)]
    pub resource_origin: Option<String>,
    pub resources: Vec<ApexResource>,
    #[serde(default)]
    pub token_lifetime_secs: Option<i64>,
    #[serde(default)]
    pub refresh_supported: bool,
    #[serde(default)]
    pub revocation_supported: bool,
}

/// Reusable ES256 client authentication settings. Key metadata and revision are server-owned.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ClientAssertionConfig {
    #[serde(default)]
    pub audience: Option<String>,
    #[serde(default = "client_assertion_lifetime")]
    pub lifetime_secs: i64,
    #[serde(default)]
    pub revision: i64,
    #[serde(default)]
    pub public_jwks: Vec<serde_json::Value>,
    #[serde(default)]
    pub signing_kid: String,
}
impl Default for ClientAssertionConfig {
    fn default() -> Self {
        Self {
            audience: None,
            lifetime_secs: 120,
            revision: 0,
            public_jwks: Vec::new(),
            signing_kid: String::new(),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ApexResource {
    #[serde(default)]
    pub default_scopes: Vec<String>,
    pub catalog_service_id: String,
    pub sandbox_get_paths: Vec<String>,
    pub allowed_scopes: Vec<String>,
}
fn client_assertion_lifetime() -> i64 {
    120
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apex_profile: Option<ApexProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_assertion: Option<ClientAssertionConfig>,
    #[serde(default, with = "crate::models::bson_bytes::optional")]
    pub client_signing_key_encrypted: Option<Vec<u8>>,
    #[serde(default, with = "crate::models::bson_bytes::optional")]
    pub apex_api_key_encrypted: Option<Vec<u8>>,
    /// Explicit field storage dispatch. Missing entries use the documented
    /// legacy decoder only while trusted legacy reads remain enabled.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub secret_context_versions: std::collections::BTreeMap<String, u8>,
    #[serde(rename = "_id")]
    pub id: String,
    pub slug: String,
    pub name: String,
    pub description: Option<String>,

    /// "oauth2" | "api_key" | "device_code"
    pub provider_type: String,

    // --- OAuth2 fields (None for api_key providers) ---
    pub authorization_url: Option<String>,
    pub token_url: Option<String>,
    pub revocation_url: Option<String>,
    #[serde(default)]
    pub revocation: Option<RevocationConfig>,
    pub default_scopes: Option<Vec<String>>,
    /// NyxID's OAuth client_id for this provider (encrypted)
    #[serde(default, with = "crate::models::bson_bytes::optional")]
    pub client_id_encrypted: Option<Vec<u8>>,
    /// NyxID's OAuth client_secret for this provider (encrypted)
    #[serde(default, with = "crate::models::bson_bytes::optional")]
    pub client_secret_encrypted: Option<Vec<u8>>,
    #[serde(default)]
    pub supports_pkce: bool,
    /// Generate an outbound nonce for each hosted OAuth2 authorization-code attempt.
    #[serde(default)]
    pub authorization_nonce_required: bool,

    // --- Device code flow fields ---
    /// For device_code flow: the URL to request a device code (RFC 8628 step 1)
    /// e.g., "https://auth.openai.com/deviceauth/usercode"
    #[serde(default)]
    pub device_code_url: Option<String>,
    /// For device_code flow: the URL to poll for token exchange (RFC 8628 step 3)
    /// e.g., "https://auth.openai.com/deviceauth/token"
    #[serde(default)]
    pub device_token_url: Option<String>,
    /// For device_code flow: the URL the user visits to enter their code
    /// e.g., "https://auth.openai.com/codex/device"
    #[serde(default)]
    pub device_verification_url: Option<String>,
    /// For device_code flow: legacy field (kept for backward compat)
    #[serde(default)]
    pub hosted_callback_url: Option<String>,

    // --- API key fields ---
    pub api_key_instructions: Option<String>,
    pub api_key_url: Option<String>,

    // --- Display ---
    pub icon_url: Option<String>,
    pub documentation_url: Option<String>,

    pub is_active: bool,
    /// "admin" | "user" | "both" -- controls where OAuth client credentials come from.
    ///
    /// Only meaningful for `oauth2` and `device_code` providers, where it gates
    /// whether admin-level client_id/client_secret are required at setup time
    /// (`user_token_service::ensure_oauth_provider_configured`) and whether the
    /// admin client_id is disclosed to users during OAuth setup
    /// (`catalog_service`). The field has no effect at request-time credential
    /// resolution -- proxy credential lookup (`proxy_service`,
    /// `delegation_service`) never reads it. `api_key` providers ignore this
    /// field; the API rejects non-"admin" values on create/update.
    #[serde(default = "default_credential_mode")]
    pub credential_mode: String,
    /// How client credentials are sent to the token endpoint:
    /// "client_secret_post" (default) | "client_secret_basic" | "none"
    /// (public OAuth2 clients, requires PKCE and no client secret).
    #[serde(default = "default_token_endpoint_auth_method")]
    pub token_endpoint_auth_method: String,

    /// "form" | "json". Missing values preserve each flow's historic encoding:
    /// legacy provider-token refresh uses form; code exchange and multi-connection
    /// refresh retain the Lark/Feishu JSON fallback.
    #[serde(default)]
    pub token_request_encoding: Option<String>,
    /// RFC 8707 resource indicator, shared by authorize, code exchange and refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_resource: Option<String>,
    /// Non-secret headers sent to OAuth token and revocation endpoints.
    #[serde(default, with = "public_oauth_headers")]
    pub oauth_request_headers: HashMap<String, String>,
    /// False for providers whose permissions are configured outside OAuth scopes.
    #[serde(default = "default_supports_oauth_scopes")]
    pub supports_oauth_scopes: bool,

    /// Provider-specific extra auth URL parameters (e.g., {"access_type": "offline"} for Google)
    /// Blocklist: client_id, client_secret, redirect_uri, response_type, state, code,
    ///            code_challenge, code_challenge_method, scope, nonce
    #[serde(default)]
    pub extra_auth_params: Option<HashMap<String, String>>,

    /// "rfc8628" (standard, default) | "openai" (non-standard) - controls device code poll format
    #[serde(default = "default_device_code_format")]
    pub device_code_format: String,

    /// Override the parameter name used instead of "client_id" across provider-facing
    /// OAuth requests (e.g., TikTok uses "client_key"). Default is "client_id".
    #[serde(default)]
    pub client_id_param_name: Option<String>,

    /// Whether users must provide their own gateway/instance URL when connecting
    /// (e.g., self-hosted providers like OpenClaw).
    #[serde(default)]
    pub requires_gateway_url: bool,

    pub created_by: String,
    #[serde(default)]
    pub revocation_seed_version: i32,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

impl std::fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("slug", &self.slug)
            .field("provider_type", &self.provider_type)
            .field("is_active", &self.is_active)
            .field("client_id_encrypted", &"[REDACTED]")
            .field("client_secret_encrypted", &"[REDACTED]")
            .field("oauth_request_headers", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_name() {
        assert_eq!(COLLECTION_NAME, "provider_configs");
    }

    #[test]
    fn bson_roundtrip_oauth2() {
        let config = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: uuid::Uuid::new_v4().to_string(),
            slug: "google".to_string(),
            name: "Google".to_string(),
            description: Some("Google OAuth2".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://accounts.google.com/o/oauth2/v2/auth".to_string()),
            token_url: Some("https://oauth2.googleapis.com/token".to_string()),
            revocation_url: None,
            revocation: Some(RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: "rfc7009".to_string(),
                url: "https://oauth2.googleapis.com/revoke".to_string(),
                auth: "none".to_string(),
                revokes_grant: false,
            }),
            default_scopes: Some(vec!["openid".to_string(), "email".to_string()]),
            client_id_encrypted: Some(vec![1, 2, 3]),
            client_secret_encrypted: Some(vec![4, 5, 6]),
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: None,
            is_active: true,
            credential_mode: "admin".to_string(),
            token_endpoint_auth_method: "client_secret_post".to_string(),
            token_request_encoding: None,
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: true,
            extra_auth_params: None,
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: None,
            authorization_nonce_required: true,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "admin".to_string(),
            revocation_seed_version: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let doc = bson::to_document(&config).expect("serialize");
        let restored: ProviderConfig = bson::from_document(doc).expect("deserialize");
        assert_eq!(config.slug, restored.slug);
        assert_eq!(config.provider_type, restored.provider_type);
        assert!(restored.supports_pkce);
        assert!(restored.authorization_nonce_required);
        assert_eq!(restored.credential_mode, "admin");
        assert!(!restored.requires_gateway_url);
        assert_eq!(config.revocation, restored.revocation);
        assert_eq!(restored.revocation_seed_version, 1);
    }

    #[test]
    fn bson_roundtrip_api_key() {
        let config = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: uuid::Uuid::new_v4().to_string(),
            slug: "anthropic".to_string(),
            name: "Anthropic".to_string(),
            description: None,
            provider_type: "api_key".to_string(),
            authorization_url: None,
            token_url: None,
            revocation_url: None,
            revocation: None,
            default_scopes: None,
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: false,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: Some("Get your key at...".to_string()),
            api_key_url: Some("https://console.anthropic.com".to_string()),
            icon_url: None,
            documentation_url: None,
            is_active: true,
            credential_mode: "admin".to_string(),
            token_endpoint_auth_method: "client_secret_post".to_string(),
            token_request_encoding: None,
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: true,
            extra_auth_params: None,
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: None,
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "admin".to_string(),
            revocation_seed_version: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let doc = bson::to_document(&config).expect("serialize");
        let restored: ProviderConfig = bson::from_document(doc).expect("deserialize");
        assert_eq!(restored.provider_type, "api_key");
        assert!(restored.api_key_instructions.is_some());
    }

    #[test]
    fn credential_mode_defaults_to_admin() {
        // Simulate a document without credential_mode (backward compat)
        let doc = bson::doc! {
            "_id": "test-id",
            "slug": "test",
            "name": "Test",
            "provider_type": "api_key",
            "supports_pkce": false,
            "is_active": true,
            "created_by": "admin",
            "created_at": bson::DateTime::from_chrono(Utc::now()),
            "updated_at": bson::DateTime::from_chrono(Utc::now()),
        };
        let restored: ProviderConfig = bson::from_document(doc).expect("deserialize");
        assert!(!restored.authorization_nonce_required);
        assert_eq!(restored.credential_mode, "admin");
        assert!(restored.revocation.is_none());
        assert_eq!(restored.revocation_seed_version, 0);
        assert_eq!(restored.token_request_encoding, None);
        assert!(restored.oauth_request_headers.is_empty());
        assert!(restored.supports_oauth_scopes);
    }

    #[test]
    fn revocation_defaults_preserve_unknown_values() {
        let revocation: RevocationConfig = bson::from_document(bson::doc! {
            "url": "https://example.com/revoke",
        })
        .expect("deserialize defaults");
        assert_eq!(revocation.style, "rfc7009");
        assert_eq!(revocation.auth, "inherit");
        assert_eq!(revocation.request_encoding, "form");
        assert!(!revocation.revokes_grant);

        let unknown = RevocationConfig {
            effect_scope: None,
            request_encoding: "form".to_string(),
            style: "future_style".to_string(),
            url: "https://example.com/future-revoke".to_string(),
            auth: "future_auth".to_string(),
            revokes_grant: true,
        };
        let restored: RevocationConfig = bson::from_document(
            bson::to_document(&unknown).expect("serialize unknown revocation config"),
        )
        .expect("deserialize unknown revocation config");
        assert_eq!(restored, unknown);
    }
}
