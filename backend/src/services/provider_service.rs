use std::collections::HashMap;

use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use mongodb::bson::{self, doc};
use uuid::Uuid;

use crate::crypto::aes::EncryptionKeys;
use crate::errors::{AppError, AppResult};
use crate::models::agent_service_binding::COLLECTION_NAME as AGENT_SERVICE_BINDINGS;
use crate::models::default_request_header::StoredDefaultRequestHeader as DefaultRequestHeader;
use crate::models::downstream_service::{
    COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService, ServiceCapabilities,
};
use crate::models::provider_config::{COLLECTION_NAME, ProviderConfig, RevocationConfig};
use crate::models::service_provider_requirement::{
    COLLECTION_NAME as REQUIREMENTS, ServiceProviderRequirement,
};
use crate::models::user_api_key::COLLECTION_NAME as USER_API_KEYS;
use crate::models::user_endpoint::COLLECTION_NAME as USER_ENDPOINTS;
use crate::models::user_provider_credentials::COLLECTION_NAME as USER_PROVIDER_CREDENTIALS;
use crate::models::user_provider_token::COLLECTION_NAME as USER_PROVIDER_TOKENS;
use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};

// `google` and `github` are deliberately NOT in this list: they run in
// `credential_mode: "both"` (platform OAuth app with BYO override, see
// docs/ONE_CLICK_OAUTH_CONNECTORS_SPEC.md), and this startup migration would
// otherwise revert an ops-provisioned "both" back to "user" on every restart.
// `twitter` and `linkedin` are also excluded: their seeds stay BYO-only, but an
// ops-provisioned shared app ("both" or "admin") must survive this migration
// on restart.
const SEEDED_USER_CREDENTIAL_OAUTH_PROVIDER_SLUGS: &[&str] = &[
    "facebook",
    "discord",
    "spotify",
    "slack",
    "microsoft",
    "tiktok",
    "twitch",
    "reddit",
    "lark",
];

const TWITTER_DEFAULT_SCOPES: &[&str] = &[
    "tweet.read",
    "tweet.write",
    "media.write",
    "users.read",
    "offline.access",
    "dm.read",
    "dm.write",
    "media.write",
];

/// OAuth providers with fixed authorization and token endpoints. These
/// definitions intentionally stop at the OAuth contract; provider-specific API
/// operation overlays can be added without changing the connection flow. Providers that need a tenant, data-center,
/// merchant, bot, or user-entered host are kept out of this registry until
/// NyxID can collect and bind those values safely.
struct ManagedOAuthProviderSeed {
    slug: &'static str,
    name: &'static str,
    description: &'static str,
    authorization_url: &'static str,
    token_url: &'static str,
    documentation_url: &'static str,
    supports_pkce: bool,
    token_endpoint_auth_method: &'static str,
    token_request_encoding: Option<&'static str>,
    default_scopes: Option<&'static [&'static str]>,
    extra_auth_params: Option<&'static [(&'static str, &'static str)]>,
    client_id_param_name: Option<&'static str>,
}

const MANAGED_OAUTH_PROVIDER_SEEDS: &[ManagedOAuthProviderSeed] = &[
    ManagedOAuthProviderSeed {
        slug: "stripe",
        name: "Stripe",
        description: "Stripe account access through Stripe Apps OAuth",
        authorization_url: "https://marketplace.stripe.com/oauth/v2/authorize",
        token_url: "https://api.stripe.com/v1/oauth/token",
        documentation_url: "https://docs.stripe.com/stripe-apps/api-authentication/oauth",
        supports_pkce: false,
        token_endpoint_auth_method: "client_secret_basic",
        token_request_encoding: Some("form"),
        default_scopes: None,
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "airtable",
        name: "Airtable",
        description: "Airtable account access via OAuth 2.0",
        authorization_url: "https://airtable.com/oauth2/v1/authorize",
        token_url: "https://airtable.com/oauth2/v1/token",
        documentation_url: "https://airtable.com/developers/web/api/oauth-reference",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_basic",
        token_request_encoding: Some("form"),
        default_scopes: Some(&["schema.bases:read", "data.records:read"]),
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "asana",
        name: "Asana",
        description: "Asana account access via OAuth 2.0",
        authorization_url: "https://app.asana.com/-/oauth_authorize",
        token_url: "https://app.asana.com/-/oauth_token",
        documentation_url: "https://developers.asana.com/docs/oauth",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: Some(&["workspaces:read", "projects:read", "tasks:read"]),
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "attio",
        name: "Attio",
        description: "Attio account access via OAuth 2.0",
        authorization_url: "https://app.attio.com/authorize",
        token_url: "https://app.attio.com/oauth/token",
        documentation_url: "https://docs.attio.com/docs/authentication",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: None,
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "bitbucket",
        name: "Bitbucket",
        description: "Bitbucket account access via OAuth 2.0",
        authorization_url: "https://bitbucket.org/site/oauth2/authorize",
        token_url: "https://bitbucket.org/site/oauth2/access_token",
        documentation_url: "https://developer.atlassian.com/cloud/bitbucket/oauth-2/",
        supports_pkce: false,
        token_endpoint_auth_method: "client_secret_basic",
        token_request_encoding: Some("form"),
        default_scopes: Some(&["account"]),
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "box",
        name: "Box",
        description: "Box account access via OAuth 2.0",
        authorization_url: "https://account.box.com/api/oauth2/authorize",
        token_url: "https://api.box.com/oauth2/token",
        documentation_url: "https://developer.box.com/guides/authentication/oauth2/",
        supports_pkce: false,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: None,
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "calendly",
        name: "Calendly",
        description: "Calendly account access via OAuth 2.0",
        authorization_url: "https://auth.calendly.com/oauth/authorize",
        token_url: "https://auth.calendly.com/oauth/token",
        documentation_url: "https://developer.calendly.com/creating-an-oauth-app",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: None,
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "capsule-crm",
        name: "Capsule CRM",
        description: "Capsule CRM account access via OAuth 2.0",
        authorization_url: "https://api.capsulecrm.com/oauth/authorise",
        token_url: "https://api.capsulecrm.com/oauth/token",
        documentation_url: "https://developer.capsulecrm.com/",
        supports_pkce: false,
        token_endpoint_auth_method: "client_secret_basic",
        token_request_encoding: Some("form"),
        default_scopes: None,
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "clickup",
        name: "ClickUp",
        description: "ClickUp account access via OAuth 2.0",
        authorization_url: "https://app.clickup.com/api/v2/oauth/authorize",
        token_url: "https://api.clickup.com/api/v2/oauth/token",
        documentation_url: "https://developer.clickup.com/docs/authentication",
        supports_pkce: false,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("json"),
        default_scopes: None,
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "crowdin",
        name: "Crowdin",
        description: "Crowdin account access via OAuth 2.0",
        authorization_url: "https://accounts.crowdin.com/oauth/authorize",
        token_url: "https://accounts.crowdin.com/oauth/token",
        documentation_url: "https://support.crowdin.com/developer/authorizing-oauth-apps/",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("json"),
        default_scopes: None,
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "dialpad",
        name: "Dialpad",
        description: "Dialpad account access via OAuth 2.0",
        authorization_url: "https://dialpad.com/oauth2/authorize",
        token_url: "https://dialpad.com/oauth2/token",
        documentation_url: "https://developers.dialpad.com/",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: None,
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "dropbox",
        name: "Dropbox",
        description: "Dropbox account access via OAuth 2.0",
        authorization_url: "https://www.dropbox.com/oauth2/authorize",
        token_url: "https://api.dropboxapi.com/oauth2/token",
        documentation_url: "https://developers.dropbox.com/oauth-guide",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: None,
        extra_auth_params: Some(&[("token_access_type", "offline")]),
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "eventbrite",
        name: "Eventbrite",
        description: "Eventbrite account access via OAuth 2.0",
        authorization_url: "https://www.eventbrite.com/oauth/authorize",
        token_url: "https://www.eventbrite.com/oauth/token",
        documentation_url: "https://www.eventbrite.com/platform/api",
        supports_pkce: false,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: None,
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "figma",
        name: "Figma",
        description: "Figma account access via OAuth 2.0",
        authorization_url: "https://www.figma.com/oauth",
        token_url: "https://api.figma.com/v1/oauth/token",
        documentation_url: "https://www.figma.com/developers/api#oauth2",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_basic",
        token_request_encoding: Some("form"),
        default_scopes: Some(&["file_content:read"]),
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "gitlab",
        name: "GitLab",
        description: "GitLab account access via OAuth 2.0",
        authorization_url: "https://gitlab.com/oauth/authorize",
        token_url: "https://gitlab.com/oauth/token",
        documentation_url: "https://docs.gitlab.com/api/oauth2/",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: Some(&["read_user"]),
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "hubspot",
        name: "HubSpot",
        description: "HubSpot account access via OAuth 2.0",
        authorization_url: "https://app.hubspot.com/oauth/authorize",
        token_url: "https://api.hubapi.com/oauth/v1/token",
        documentation_url: "https://developers.hubspot.com/docs/api/oauth-quickstart",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: Some(&["oauth"]),
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "intercom",
        name: "Intercom",
        description: "Intercom account access via OAuth 2.0",
        authorization_url: "https://app.intercom.com/oauth",
        token_url: "https://api.intercom.io/auth/eagle/token",
        documentation_url: "https://developers.intercom.com/docs/build-an-integration/learn-more/authentication",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: None,
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "jira",
        name: "Jira Cloud",
        description: "Jira Cloud account access via OAuth 2.0",
        authorization_url: "https://auth.atlassian.com/authorize",
        token_url: "https://auth.atlassian.com/oauth/token",
        documentation_url: "https://developer.atlassian.com/cloud/jira/platform/oauth-2-3lo-apps/",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_basic",
        token_request_encoding: Some("json"),
        default_scopes: Some(&[
            "read:me",
            "read:jira-user",
            "read:jira-work",
            "offline_access",
        ]),
        extra_auth_params: Some(&[("audience", "api.atlassian.com"), ("prompt", "consent")]),
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "linear",
        name: "Linear",
        description: "Linear account access via OAuth 2.0",
        authorization_url: "https://linear.app/oauth/authorize",
        token_url: "https://api.linear.app/oauth/token",
        documentation_url: "https://linear.app/developers/oauth-2-0-authentication",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: Some(&["read"]),
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "miro",
        name: "Miro",
        description: "Miro account access via OAuth 2.0",
        authorization_url: "https://miro.com/oauth/authorize",
        token_url: "https://api.miro.com/v1/oauth/token",
        documentation_url: "https://developers.miro.com/docs/oauth",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: Some(&["boards:read"]),
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "pagerduty",
        name: "PagerDuty",
        description: "PagerDuty account access via OAuth 2.0",
        authorization_url: "https://identity.pagerduty.com/oauth/authorize",
        token_url: "https://identity.pagerduty.com/oauth/token",
        documentation_url: "https://developer.pagerduty.com/docs/ZG9jOjExMDI5NTU5-oauth-2",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: Some(&["read"]),
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "productboard",
        name: "Productboard",
        description: "Productboard account access via OAuth 2.0",
        authorization_url: "https://app.productboard.com/oauth2/authorize",
        token_url: "https://app.productboard.com/oauth2/token",
        documentation_url: "https://developer.productboard.com/",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: None,
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "sentry",
        name: "Sentry",
        description: "Sentry account access via OAuth 2.0",
        authorization_url: "https://sentry.io/oauth/authorize/",
        token_url: "https://sentry.io/oauth/token/",
        documentation_url: "https://docs.sentry.io/api/auth/",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: Some(&["org:read", "project:read"]),
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "shippo",
        name: "Shippo",
        description: "Shippo account access via OAuth 2.0",
        authorization_url: "https://goshippo.com/oauth/authorize",
        token_url: "https://goshippo.com/oauth/access_token",
        documentation_url: "https://docs.goshippo.com/",
        supports_pkce: false,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: None,
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "square",
        name: "Square",
        description: "Square account access via OAuth 2.0",
        authorization_url: "https://connect.squareup.com/oauth2/authorize",
        token_url: "https://connect.squareup.com/oauth2/token",
        documentation_url: "https://developer.squareup.com/docs/oauth-api/how-oauth-works",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("json"),
        default_scopes: None,
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "todoist",
        name: "Todoist",
        description: "Todoist account access via OAuth 2.0",
        authorization_url: "https://app.todoist.com/oauth/authorize",
        token_url: "https://api.todoist.com/oauth/access_token",
        documentation_url: "https://developer.todoist.com/api/v1/#tag/Authorization/OAuth",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_post",
        token_request_encoding: Some("form"),
        default_scopes: Some(&["data:read"]),
        extra_auth_params: None,
        client_id_param_name: None,
    },
    ManagedOAuthProviderSeed {
        slug: "zoom",
        name: "Zoom",
        description: "Zoom account access via OAuth 2.0",
        authorization_url: "https://zoom.us/oauth/authorize",
        token_url: "https://zoom.us/oauth/token",
        documentation_url: "https://developers.zoom.us/docs/integrations/oauth/",
        supports_pkce: true,
        token_endpoint_auth_method: "client_secret_basic",
        token_request_encoding: Some("form"),
        default_scopes: Some(&["user:read:user"]),
        extra_auth_params: None,
        client_id_param_name: None,
    },
];

async fn insert_seeded_provider(
    collection: &mongodb::Collection<ProviderConfig>,
    provider: &ProviderConfig,
) -> AppResult<bool> {
    Ok(super::startup_seed_service::insert_or_read(
        collection,
        provider,
        doc! {"slug": &provider.slug},
    )
    .await?
    .is_none())
}

/// Seed default AI provider configurations at startup (idempotent).
///
/// Checks for each provider by slug; if it does not exist, inserts it.
/// The OpenAI Codex `client_id` is encrypted before storage.
pub async fn seed_default_providers(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
) -> AppResult<()> {
    remove_unsafe_oauth_headers(db).await?;
    let collection = db.collection::<ProviderConfig>(COLLECTION_NAME);
    let now = Utc::now();

    let mut seeded_count: u32 = 0;

    // Helper: check if a provider with this slug already exists
    macro_rules! slug_exists {
        ($slug:expr) => {{
            let exists = collection.find_one(doc! { "slug": $slug }).await?.is_some();
            #[cfg(test)]
            if !exists {
                super::startup_seed_tests::missing(db, "provider", $slug).await;
            }
            exists
        }};
    }

    // IFTTT Webhooks (per-user raw key)
    if !slug_exists!("ifttt") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "ifttt".to_string(),
            name: "IFTTT Webhooks".to_string(),
            description: Some("Run preconfigured IFTTT Webhooks Applets".to_string()),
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
            api_key_instructions: Some(
                "IFTTT Pro or Pro+ is required. In Webhooks settings, open Documentation and copy only the raw Webhooks key, not the full URL. Create and enable an Applet using Receive a web request or Receive a web request with a JSON payload. Event names contain only letters, numbers, and underscores.".to_string(),
            ),
            api_key_url: Some("https://ifttt.com/maker_webhooks".to_string()),
            icon_url: None,
            documentation_url: Some("https://ifttt.com/explore/what-are-webhooks".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "ifttt", "Seeded default provider: IFTTT Webhooks");
            seeded_count += 1;
        }
    }

    if !slug_exists!("ifttt-mcp") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "ifttt-mcp".into(),
            name: "IFTTT".into(),
            description: Some(
                "Connect IFTTT to discover services, create Applets, and use its AI tools".into(),
            ),
            provider_type: "oauth2".into(),
            authorization_url: Some(super::ifttt_oauth_service::AUTHORIZE_URL.into()),
            token_url: Some(super::ifttt_oauth_service::TOKEN_URL.into()),
            revocation_url: Some("https://ifttt.com/oauth/revoke".into()),
            revocation: Some(RevocationConfig {
                effect_scope: None,
                request_encoding: "form".into(),
                style: "rfc7009".into(),
                url: "https://ifttt.com/oauth/revoke".into(),
                auth: "inherit".into(),
                revokes_grant: false,
            }),
            default_scopes: Some(vec!["mcp".into()]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some("https://ifttt.com/mcp".into()),
            is_active: true,
            credential_mode: "admin".into(),
            token_endpoint_auth_method: "client_secret_post".into(),
            token_request_encoding: Some("form".into()),
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: true,
            extra_auth_params: Some(HashMap::from([(
                "resource".into(),
                nyxid_service_adapters::ifttt_mcp::BASE_URL.into(),
            )])),
            device_code_format: "rfc8628".into(),
            client_id_param_name: None,
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "system".into(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            seeded_count += 1;
        }
    }

    // 1. OpenAI (API Key)
    if !slug_exists!("openai") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "openai".to_string(),
            name: "OpenAI".to_string(),
            description: Some("OpenAI API access using API keys (pay-per-use billing)".to_string()),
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
            api_key_instructions: Some(
                "Get your API key from https://platform.openai.com/api-keys".to_string(),
            ),
            api_key_url: Some("https://platform.openai.com/api-keys".to_string()),
            icon_url: None,
            documentation_url: Some("https://platform.openai.com/docs".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "openai", "Seeded default provider: OpenAI");
            seeded_count += 1;
        }
    }

    // Upgrade existing openai-codex providers with corrected device code URLs
    if let Some(existing) = collection.find_one(doc! { "slug": "openai-codex" }).await? {
        let needs_update = existing.device_code_url.as_deref()
            != Some("https://auth.openai.com/api/accounts/deviceauth/usercode")
            || existing.device_verification_url.is_none();
        if needs_update {
            collection
                .update_one(
                    doc! { "_id": &existing.id },
                    doc! { "$set": {
                        "device_code_url": "https://auth.openai.com/api/accounts/deviceauth/usercode",
                        "device_token_url": "https://auth.openai.com/api/accounts/deviceauth/token",
                        "device_verification_url": "https://auth.openai.com/codex/device",
                        "updated_at": bson::DateTime::from_chrono(Utc::now()),
                    }},
                )
                .await?;
            tracing::info!(
                slug = "openai-codex",
                "Updated existing provider with corrected device code URLs"
            );
        }
    }

    // Migration: set device_code_format to "openai" on existing openai-codex providers
    if let Some(existing_codex) = collection
        .find_one(doc! { "slug": "openai-codex", "device_code_format": { "$ne": "openai" } })
        .await?
    {
        collection
            .update_one(
                doc! { "_id": &existing_codex.id },
                doc! { "$set": {
                    "device_code_format": "openai",
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                }},
            )
            .await?;
        tracing::info!(
            slug = "openai-codex",
            "Migrated existing provider to device_code_format=openai"
        );
    }

    // 2. OpenAI Codex (Device Code - ChatGPT subscription)
    if !slug_exists!("openai-codex") {
        let id = Uuid::new_v4().to_string();
        let client_id_enc = super::credential_record_service::encrypt(
            encryption_keys,
            COLLECTION_NAME,
            &id,
            super::credential_record_service::PLATFORM_OWNER,
            "client_id_encrypted",
            b"app_EMoamEEZ73f0CkXaXp7hrann",
        )
        .await?;
        let mut versions = std::collections::BTreeMap::new();
        super::credential_record_service::mark_version(
            &mut versions,
            encryption_keys,
            "client_id_encrypted",
        );
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: versions,
            id,
            slug: "openai-codex".to_string(),
            name: "OpenAI Codex".to_string(),
            description: Some(
                "Connect your ChatGPT subscription (Plus/Pro/Team) for AI model access".to_string(),
            ),
            provider_type: "device_code".to_string(),
            authorization_url: Some("https://auth.openai.com/oauth/authorize".to_string()),
            token_url: Some("https://auth.openai.com/oauth/token".to_string()),
            revocation_url: None,
            revocation: None,
            default_scopes: Some(vec![
                "openid".to_string(),
                "profile".to_string(),
                "email".to_string(),
                "offline_access".to_string(),
            ]),
            client_id_encrypted: Some(client_id_enc),
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: Some(
                "https://auth.openai.com/api/accounts/deviceauth/usercode".to_string(),
            ),
            device_token_url: Some(
                "https://auth.openai.com/api/accounts/deviceauth/token".to_string(),
            ),
            device_verification_url: Some("https://auth.openai.com/codex/device".to_string()),
            hosted_callback_url: Some("https://auth.openai.com/deviceauth/callback".to_string()),
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some("https://developers.openai.com/codex/auth/".to_string()),
            is_active: true,
            credential_mode: "admin".to_string(),
            token_endpoint_auth_method: "client_secret_post".to_string(),
            token_request_encoding: None,
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: true,
            extra_auth_params: None,
            device_code_format: "openai".to_string(),
            client_id_param_name: None,
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(
                slug = "openai-codex",
                "Seeded default provider: OpenAI Codex"
            );
            seeded_count += 1;
        }
    }

    // 3. xAI (API Key)
    if !slug_exists!("xai") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "xai".to_string(),
            name: "xAI".to_string(),
            description: Some("xAI Grok API access".to_string()),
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
            api_key_instructions: Some("Get your API key from https://console.x.ai".to_string()),
            api_key_url: Some("https://console.x.ai".to_string()),
            icon_url: None,
            documentation_url: Some("https://docs.x.ai".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "xai", "Seeded default provider: xAI");
            seeded_count += 1;
        }
    }

    // 4. Anthropic (API Key)
    if !slug_exists!("anthropic") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "anthropic".to_string(),
            name: "Anthropic".to_string(),
            description: Some("Anthropic Claude API access".to_string()),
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
            api_key_instructions: Some(
                "Get your API key from https://console.anthropic.com/settings/keys".to_string(),
            ),
            api_key_url: Some("https://console.anthropic.com/settings/keys".to_string()),
            icon_url: None,
            documentation_url: Some("https://docs.anthropic.com".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "anthropic", "Seeded default provider: Anthropic");
            seeded_count += 1;
        }
    }

    // 5. Google AI Studio (API Key)
    if !slug_exists!("google-ai") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "google-ai".to_string(),
            name: "Google AI Studio".to_string(),
            description: Some("Google Gemini API access via AI Studio".to_string()),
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
            api_key_instructions: Some(
                "Get your API key from https://aistudio.google.com/apikey".to_string(),
            ),
            api_key_url: Some("https://aistudio.google.com/apikey".to_string()),
            icon_url: None,
            documentation_url: Some("https://ai.google.dev/docs".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(
                slug = "google-ai",
                "Seeded default provider: Google AI Studio"
            );
            seeded_count += 1;
        }
    }

    // 6. Mistral AI (API Key)
    if !slug_exists!("mistral") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "mistral".to_string(),
            name: "Mistral AI".to_string(),
            description: Some("Mistral AI API access".to_string()),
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
            api_key_instructions: Some(
                "Get your API key from https://console.mistral.ai/api-keys".to_string(),
            ),
            api_key_url: Some("https://console.mistral.ai/api-keys".to_string()),
            icon_url: None,
            documentation_url: Some("https://docs.mistral.ai".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "mistral", "Seeded default provider: Mistral AI");
            seeded_count += 1;
        }
    }

    // 7. Cohere (API Key)
    if !slug_exists!("cohere") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "cohere".to_string(),
            name: "Cohere".to_string(),
            description: Some("Cohere API access".to_string()),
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
            api_key_instructions: Some(
                "Get your API key from https://dashboard.cohere.com/api-keys".to_string(),
            ),
            api_key_url: Some("https://dashboard.cohere.com/api-keys".to_string()),
            icon_url: None,
            documentation_url: Some("https://docs.cohere.com".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "cohere", "Seeded default provider: Cohere");
            seeded_count += 1;
        }
    }

    // 8. DeepSeek (API Key)
    if !slug_exists!("deepseek") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "deepseek".to_string(),
            name: "DeepSeek".to_string(),
            description: Some("DeepSeek AI API access".to_string()),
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
            api_key_instructions: Some(
                "Get your API key from https://platform.deepseek.com/api_keys".to_string(),
            ),
            api_key_url: Some("https://platform.deepseek.com/api_keys".to_string()),
            icon_url: None,
            documentation_url: Some("https://api-docs.deepseek.com".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "deepseek", "Seeded default provider: DeepSeek");
            seeded_count += 1;
        }
    }

    // 7b. Firecrawl (API Key)
    if !slug_exists!("firecrawl") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "firecrawl".to_string(),
            name: "Firecrawl".to_string(),
            description: Some(
                "Firecrawl API access for scraping, crawling, search, extraction, and asynchronous agent workflows."
                    .to_string(),
            ),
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
            api_key_instructions: Some(
                "Create a Firecrawl API key from the Firecrawl dashboard and paste the raw key. NyxID adds the Bearer prefix automatically."
                    .to_string(),
            ),
            api_key_url: Some("https://docs.firecrawl.dev".to_string()),
            icon_url: None,
            documentation_url: Some("https://docs.firecrawl.dev".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "firecrawl", "Seeded default provider: Firecrawl");
            seeded_count += 1;
        }
    }

    // Supabase Data API (per-project URL + API key)
    if !slug_exists!("supabase") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "supabase".to_string(),
            name: "Supabase".to_string(),
            description: Some(
                "Connect a Supabase project's PostgREST Data API as a personal database for AI agents."
                    .to_string(),
            ),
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
            api_key_instructions: Some(
                "Provide the project URL (`https://<project-ref>.supabase.co`) or full Data API \
                 URL ending in `/rest/v1`, plus a Supabase API key. Prefer a new \
                 `sb_secret_...` key for server-side \
                 agent access, but note that secret keys use the `service_role` Postgres role \
                 and bypass Row Level Security."
                    .to_string(),
            ),
            api_key_url: Some(
                "https://supabase.com/dashboard/project/_/settings/api-keys".to_string(),
            ),
            icon_url: None,
            documentation_url: Some("https://supabase.com/docs/guides/api".to_string()),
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
            requires_gateway_url: true,
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "supabase", "Seeded default provider: Supabase");
            seeded_count += 1;
        }
    }

    for (slug, name, description, authorization_url, token_url, documentation_url) in [
        (
            "cloudflare",
            "Cloudflare",
            "Manage Cloudflare accounts, zones, DNS, and Workers through OAuth. API permissions and account access are selected in Cloudflare.",
            "https://dash.cloudflare.com/oauth2/auth",
            "https://dash.cloudflare.com/oauth2/token",
            "https://developers.cloudflare.com/fundamentals/oauth/",
        ),
        (
            "supabase-management",
            "Supabase Management",
            "Manage Supabase organizations and projects through OAuth. Project database access uses the separate Supabase Data API connector.",
            "https://api.supabase.com/v1/oauth/authorize",
            "https://api.supabase.com/v1/oauth/token",
            "https://supabase.com/docs/guides/integrations/build-a-supabase-integration",
        ),
        (
            "railway",
            "Railway",
            "Manage selected Railway workspaces and projects through OAuth and the GraphQL API. Viewer permissions are requested by default.",
            "https://backboard.railway.com/oauth/auth",
            "https://backboard.railway.com/oauth/token",
            "https://docs.railway.com/integrations/oauth",
        ),
    ] {
        if slug_exists!(slug) {
            continue;
        }
        let revocation_url =
            (slug == "cloudflare").then(|| "https://dash.cloudflare.com/oauth2/revoke".to_string());
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: slug.to_string(),
            name: name.to_string(),
            description: Some(description.to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some(authorization_url.to_string()),
            token_url: Some(token_url.to_string()),
            revocation: revocation_url.as_ref().map(|url| RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: "rfc7009".to_string(),
                url: url.clone(),
                auth: "inherit".to_string(),
                revokes_grant: false,
            }),
            revocation_url,
            default_scopes: match slug {
                "cloudflare" => Some(vec!["openid".to_string(), "offline_access".to_string()]),
                "railway" => Some(
                    [
                        "openid",
                        "email",
                        "profile",
                        "offline_access",
                        "project:viewer",
                    ]
                    .map(String::from)
                    .to_vec(),
                ),
                // Supabase configures permissions on the registered app; its
                // authorize `scope` parameter is deprecated.
                _ => None,
            },
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some(documentation_url.to_string()),
            is_active: true,
            credential_mode: "both".to_string(),
            token_endpoint_auth_method: "client_secret_basic".to_string(),
            token_request_encoding: Some("form".to_string()),
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: slug != "supabase-management",
            extra_auth_params: (slug == "railway")
                .then(|| HashMap::from([("prompt".to_string(), "consent".to_string())])),
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: None,
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: i32::from(slug == "cloudflare"),
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug, "Seeded cloud OAuth provider");
            seeded_count += 1;
        }
    }

    // Telnyx (API Key)
    if !slug_exists!("telnyx") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "telnyx".to_string(),
            name: "Telnyx".to_string(),
            description: Some(
                "Telnyx API access for AI inference, assistants, speech, voice calls, and messaging."
                    .to_string(),
            ),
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
            api_key_instructions: Some(
                "Create a Telnyx API key in Mission Control and paste the raw key. NyxID adds the Bearer prefix automatically."
                    .to_string(),
            ),
            api_key_url: Some("https://portal.telnyx.com/#/app/api-keys".to_string()),
            icon_url: None,
            documentation_url: Some("https://developers.telnyx.com".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "telnyx", "Seeded default provider: Telnyx");
            seeded_count += 1;
        }
    }

    // 7c. ElevenLabs (API Key)
    if !slug_exists!("elevenlabs") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "elevenlabs".to_string(),
            name: "ElevenLabs".to_string(),
            description: Some(
                "ElevenLabs API access for speech generation, voices, models, and conversational AI."
                    .to_string(),
            ),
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
            api_key_instructions: Some(
                "Create an ElevenLabs API key in Developer Settings and paste the raw key. NyxID sends it in the `xi-api-key` header."
                    .to_string(),
            ),
            api_key_url: Some("https://elevenlabs.io/app/developers/api-keys".to_string()),
            icon_url: None,
            documentation_url: Some(
                "https://elevenlabs.io/docs/api-reference/introduction".to_string(),
            ),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "elevenlabs", "Seeded default provider: ElevenLabs");
            seeded_count += 1;
        }
    }

    // Aurinko account bearer tokens; managed OAuth requires documented PKCE support.
    if !slug_exists!("aurinko") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "aurinko".to_string(),
            name: "Aurinko".to_string(),
            description: Some(
                "Aurinko unified email API for a user-connected mailbox."
                    .to_string(),
            ),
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
            api_key_instructions: Some(
                "Paste an Aurinko account access token (not an application API key or signing secret). Authorize Mail.Read for reading, Mail.Send for sending, and Mail.Drafts for drafts. NyxID sends Authorization: Bearer. Channel bots are configured separately."
                    .to_string(),
            ),
            api_key_url: Some("https://app.aurinko.io/".to_string()),
            icon_url: None,
            documentation_url: Some("https://docs.aurinko.io/unified-apis/email-api".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "aurinko", "Seeded default provider: Aurinko");
            seeded_count += 1;
        }
    }

    // 7d. Twilio (API Key / HTTP Basic)
    if !slug_exists!("twilio") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "twilio".to_string(),
            name: "Twilio".to_string(),
            description: Some(
                "Twilio REST API access for voice calls, messaging, and recordings."
                    .to_string(),
            ),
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
            api_key_instructions: Some(
                "Copy the Account SID and Auth Token from the Twilio Console, then enter them as `ACxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx:auth_token`. NyxID encodes that pair as HTTP Basic auth."
                    .to_string(),
            ),
            api_key_url: Some("https://console.twilio.com/".to_string()),
            icon_url: None,
            documentation_url: Some("https://www.twilio.com/docs/usage/api".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "twilio", "Seeded default provider: Twilio");
            seeded_count += 1;
        }
    }

    // 9. Twitter / X (OAuth 2.0 with PKCE)
    if !slug_exists!("twitter") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "twitter".to_string(),
            name: "Twitter / X".to_string(),
            description: Some("Twitter/X API access via OAuth 2.0".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://x.com/i/oauth2/authorize".to_string()),
            token_url: Some("https://api.x.com/2/oauth2/token".to_string()),
            revocation_url: Some("https://api.x.com/2/oauth2/revoke".to_string()),
            revocation: Some(RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: "rfc7009".to_string(),
                url: "https://api.x.com/2/oauth2/revoke".to_string(),
                auth: "inherit".to_string(),
                revokes_grant: false,
            }),
            // Write access is intentional: NyxID is a credential broker, so delegated
            // clients commonly need to post on behalf of users. Admins can customise
            // scopes per deployment. `media.write` is included so delegated clients can
            // attach images/video to posts via `POST /2/media/upload`; without it that
            // endpoint returns 403 and there is currently no scope input in the CLI pair
            // wizard to add it after the fact.
            default_scopes: Some(
                TWITTER_DEFAULT_SCOPES
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
            ),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some("https://developer.x.com/en/docs/x-api".to_string()),
            is_active: true,
            credential_mode: "user".to_string(),
            token_endpoint_auth_method: "client_secret_basic".to_string(),
            token_request_encoding: None,
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: true,
            extra_auth_params: None,
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: None,
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 1,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "twitter", "Seeded default provider: Twitter / X");
            seeded_count += 1;
        }
    }

    // Migration: backfill Twitter token authentication without changing the admin-selected mode.
    // The $ne filter means this is a no-op after migration completes.
    if let Some(existing_twitter) = collection
        .find_one(doc! { "slug": "twitter",
            "token_endpoint_auth_method": { "$ne": "client_secret_basic" },
        })
        .await?
    {
        collection
            .update_one(
                doc! { "_id": &existing_twitter.id },
                doc! { "$set": {
                    "token_endpoint_auth_method": "client_secret_basic",
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                }},
            )
            .await?;
        tracing::info!(
            slug = "twitter",
            "Migrated existing Twitter provider token_endpoint_auth_method to client_secret_basic"
        );
    }

    // Migration: ensure the existing Twitter provider's default_scopes include `media.write`.
    // The seed already lists it, but the seed only runs for a not-yet-existing provider, so an
    // already-seeded provider (from before media.write was added) never gets it — and the CLI
    // pair wizard exposes no scope input to add it after connecting. Without media.write,
    // `POST /2/media/upload` returns 403. `$ne` makes this a no-op once present; `$addToSet`
    // appends without disturbing existing scopes.
    let twitter_media_write_migration = collection
        .update_one(
            doc! { "slug": "twitter", "default_scopes": { "$ne": "media.write" } },
            doc! {
                "$addToSet": { "default_scopes": "media.write" },
                "$set": { "updated_at": bson::DateTime::from_chrono(Utc::now()) },
            },
        )
        .await?;
    if twitter_media_write_migration.modified_count > 0 {
        tracing::info!(
            slug = "twitter",
            "Migrated existing Twitter provider default_scopes to include media.write"
        );
    }

    // DM operations require dm.read/dm.write (X returns 403 without them).
    // Add missing defaults without overwriting admin scopes or duplicating entries.
    let twitter_dm_migration = collection
        .update_one(
            doc! { "slug": "twitter", "$or": [
                { "default_scopes": { "$ne": "dm.read" } },
                { "default_scopes": { "$ne": "dm.write" } },
                { "default_scopes": { "$ne": "media.write" } },
            ] },
            doc! {
                "$addToSet": { "default_scopes": { "$each": ["dm.read", "dm.write", "media.write"] } },
                "$set": { "updated_at": bson::DateTime::from_chrono(Utc::now()) },
            },
        )
        .await?;
    if twitter_dm_migration.modified_count > 0 {
        tracing::info!(
            slug = "twitter",
            "Migrated Twitter default_scopes to include DM scopes"
        );
    }

    let social_user_mode_migration = collection
        .update_many(
            doc! {
                "slug": { "$in": SEEDED_USER_CREDENTIAL_OAUTH_PROVIDER_SLUGS },
                "credential_mode": { "$ne": "user" }
            },
            doc! { "$set": {
                "credential_mode": "user",
                "updated_at": bson::DateTime::from_chrono(Utc::now()),
            }},
        )
        .await?;
    if social_user_mode_migration.modified_count > 0 {
        tracing::info!(
            count = social_user_mode_migration.modified_count,
            "Migrated existing seeded social providers to credential_mode=user"
        );
    }

    // LinkedIn was seeded with PKCE on, which makes every token exchange
    // fail with `invalid_client` (see the LinkedIn seed below).
    let linkedin_pkce_migration = collection
        .update_one(
            doc! { "slug": "linkedin", "supports_pkce": true },
            doc! { "$set": {
                "supports_pkce": false,
                "updated_at": bson::DateTime::from_chrono(Utc::now()),
            }},
        )
        .await?;
    if linkedin_pkce_migration.modified_count > 0 {
        tracing::info!(
            slug = "linkedin",
            "Migrated LinkedIn provider to supports_pkce=false"
        );
    }

    // 10. Google (OAuth2)
    if !slug_exists!("google") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "google".to_string(),
            name: "Google".to_string(),
            description: Some("Google account access via OAuth 2.0".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://accounts.google.com/o/oauth2/v2/auth".to_string()),
            token_url: Some("https://oauth2.googleapis.com/token".to_string()),
            revocation_url: Some("https://oauth2.googleapis.com/revoke".to_string()),
            revocation: Some(RevocationConfig {
                effect_scope: Some(
                    crate::models::provider_config::RevocationEffectScope::GrantWide,
                ),
                request_encoding: "form".to_string(),
                style: "rfc7009".to_string(),
                url: "https://oauth2.googleapis.com/revoke".to_string(),
                auth: "none".to_string(),
                revokes_grant: true,
            }),
            default_scopes: Some(vec![
                "openid".to_string(),
                "email".to_string(),
                "profile".to_string(),
            ]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some(
                "https://developers.google.com/identity/protocols/oauth2".to_string(),
            ),
            is_active: true,
            // "both": BYO wins when present, otherwise the ops-provisioned
            // platform OAuth app (one-click connect). Excluded from
            // SEEDED_USER_CREDENTIAL_OAUTH_PROVIDER_SLUGS above.
            credential_mode: "both".to_string(),
            token_endpoint_auth_method: "client_secret_post".to_string(),
            token_request_encoding: None,
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: true,
            extra_auth_params: Some(HashMap::from([
                ("access_type".to_string(), "offline".to_string()),
                ("prompt".to_string(), "consent".to_string()),
            ])),
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: None,
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 1,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "google", "Seeded default provider: Google");
            seeded_count += 1;
        }
    }

    // 11. GitHub (OAuth2)
    if !slug_exists!("github") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "github".to_string(),
            name: "GitHub".to_string(),
            description: Some("GitHub account access via OAuth 2.0".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://github.com/login/oauth/authorize".to_string()),
            token_url: Some("https://github.com/login/oauth/access_token".to_string()),
            revocation_url: None,
            revocation: Some(RevocationConfig {
                effect_scope: Some(
                    crate::models::provider_config::RevocationEffectScope::RequestScoped,
                ),
                request_encoding: "form".to_string(),
                style: "github".to_string(),
                url: "https://api.github.com/applications".to_string(),
                auth: "inherit".to_string(),
                revokes_grant: true,
            }),
            default_scopes: Some(vec!["read:user".to_string(), "user:email".to_string()]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: false,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some("https://docs.github.com/en/apps/oauth-apps".to_string()),
            is_active: true,
            // "both": BYO wins when present, otherwise the ops-provisioned
            // platform OAuth app (one-click connect). Excluded from
            // SEEDED_USER_CREDENTIAL_OAUTH_PROVIDER_SLUGS above.
            credential_mode: "both".to_string(),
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
            created_by: "system".to_string(),
            revocation_seed_version: 1,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "github", "Seeded default provider: GitHub");
            seeded_count += 1;
        }
    }

    // 10b. GitHub (Personal Access Token)
    if !slug_exists!("github-pat") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "github-pat".to_string(),
            name: "GitHub (API Key)".to_string(),
            description: Some(
                "GitHub REST API access using a Personal Access Token \
                 (classic or fine-grained) instead of OAuth."
                    .to_string(),
            ),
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
            api_key_instructions: Some(
                "Create a classic token at https://github.com/settings/tokens \
                 or a fine-grained token at \
                 https://github.com/settings/personal-access-tokens. \
                 Grant only the scopes you need."
                    .to_string(),
            ),
            api_key_url: Some("https://github.com/settings/tokens".to_string()),
            icon_url: None,
            documentation_url: Some(
                "https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens"
                    .to_string(),
            ),
            is_active: true,
            credential_mode: "user".to_string(),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "github-pat", "Seeded default provider: GitHub PAT");
            seeded_count += 1;
        }
    }

    // 12. Facebook (OAuth2)
    if !slug_exists!("facebook") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "facebook".to_string(),
            name: "Facebook".to_string(),
            description: Some("Facebook account access via OAuth 2.0".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://www.facebook.com/v21.0/dialog/oauth".to_string()),
            token_url: Some("https://graph.facebook.com/v21.0/oauth/access_token".to_string()),
            revocation_url: None,
            revocation: Some(RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: "facebook_deauth".to_string(),
                url: "https://graph.facebook.com/v21.0/me/permissions".to_string(),
                auth: "inherit".to_string(),
                revokes_grant: true,
            }),
            default_scopes: Some(vec!["email".to_string(), "public_profile".to_string()]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some(
                "https://developers.facebook.com/docs/facebook-login/".to_string(),
            ),
            is_active: true,
            credential_mode: "user".to_string(),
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
            created_by: "system".to_string(),
            revocation_seed_version: 1,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "facebook", "Seeded default provider: Facebook");
            seeded_count += 1;
        }
    }

    // 13. Discord (OAuth2)
    if !slug_exists!("discord") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "discord".to_string(),
            name: "Discord".to_string(),
            description: Some("Discord account access via OAuth 2.0".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://discord.com/oauth2/authorize".to_string()),
            token_url: Some("https://discord.com/api/oauth2/token".to_string()),
            revocation_url: Some("https://discord.com/api/oauth2/token/revoke".to_string()),
            revocation: Some(RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: "rfc7009".to_string(),
                url: "https://discord.com/api/oauth2/token/revoke".to_string(),
                auth: "inherit".to_string(),
                revokes_grant: false,
            }),
            default_scopes: Some(vec!["identify".to_string(), "email".to_string()]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some(
                "https://discord.com/developers/docs/topics/oauth2".to_string(),
            ),
            is_active: true,
            credential_mode: "user".to_string(),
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
            created_by: "system".to_string(),
            revocation_seed_version: 1,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "discord", "Seeded default provider: Discord");
            seeded_count += 1;
        }
    }

    // 14. Spotify (OAuth2)
    if !slug_exists!("spotify") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "spotify".to_string(),
            name: "Spotify".to_string(),
            description: Some("Spotify account access via OAuth 2.0".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://accounts.spotify.com/authorize".to_string()),
            token_url: Some("https://accounts.spotify.com/api/token".to_string()),
            revocation_url: None,
            revocation: None,
            default_scopes: Some(vec![
                "user-read-email".to_string(),
                "user-read-private".to_string(),
            ]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some(
                "https://developer.spotify.com/documentation/web-api".to_string(),
            ),
            is_active: true,
            credential_mode: "user".to_string(),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "spotify", "Seeded default provider: Spotify");
            seeded_count += 1;
        }
    }

    // 15. LinkedIn (OAuth2)
    if !slug_exists!("linkedin") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "linkedin".to_string(),
            name: "LinkedIn".to_string(),
            description: Some("LinkedIn account access via OAuth 2.0".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some(
                "https://www.linkedin.com/oauth/v2/authorization".to_string(),
            ),
            token_url: Some("https://www.linkedin.com/oauth/v2/accessToken".to_string()),
            revocation_url: Some("https://www.linkedin.com/oauth/v2/revoke".to_string()),
            revocation: Some(RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: "rfc7009".to_string(),
                url: "https://www.linkedin.com/oauth/v2/revoke".to_string(),
                auth: "inherit".to_string(),
                revokes_grant: false,
            }),
            default_scopes: Some(vec![
                "openid".to_string(),
                "profile".to_string(),
                "email".to_string(),
            ]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            // LinkedIn's confidential web flow rejects a token request that
            // carries `code_verifier` with `invalid_client`; PKCE exists only
            // on its separate native flow.
            supports_pkce: false,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some(
                "https://learn.microsoft.com/en-us/linkedin/shared/authentication/authorization-code-flow".to_string(),
            ),
            is_active: true,
            credential_mode: "user".to_string(),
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
            created_by: "system".to_string(),
            revocation_seed_version: 1,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "linkedin", "Seeded default provider: LinkedIn");
            seeded_count += 1;
        }
    }

    // 16. Slack (OAuth2)
    if !slug_exists!("slack") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "slack".to_string(),
            name: "Slack".to_string(),
            description: Some("Slack workspace access via OAuth 2.0".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://slack.com/oauth/v2/authorize".to_string()),
            token_url: Some("https://slack.com/api/oauth.v2.access".to_string()),
            revocation_url: Some("https://slack.com/api/auth.revoke".to_string()),
            revocation: Some(RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: "self_bearer".to_string(),
                url: "https://slack.com/api/auth.revoke".to_string(),
                auth: "inherit".to_string(),
                revokes_grant: false,
            }),
            default_scopes: Some(vec![
                "users:read".to_string(),
                "users:read.email".to_string(),
            ]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: false,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some("https://api.slack.com/authentication/oauth-v2".to_string()),
            is_active: true,
            credential_mode: "user".to_string(),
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
            created_by: "system".to_string(),
            revocation_seed_version: 1,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "slack", "Seeded default provider: Slack");
            seeded_count += 1;
        }
    }

    // 17. Microsoft (OAuth2)
    if !slug_exists!("microsoft") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "microsoft".to_string(),
            name: "Microsoft".to_string(),
            description: Some("Microsoft account access via OAuth 2.0".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some(
                "https://login.microsoftonline.com/common/oauth2/v2.0/authorize".to_string(),
            ),
            token_url: Some(
                "https://login.microsoftonline.com/common/oauth2/v2.0/token".to_string(),
            ),
            revocation_url: None,
            revocation: None,
            default_scopes: Some(vec![
                "openid".to_string(),
                "email".to_string(),
                "profile".to_string(),
                "offline_access".to_string(),
                "User.Read".to_string(),
            ]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some(
                "https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-auth-code-flow".to_string(),
            ),
            is_active: true,
            credential_mode: "user".to_string(),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "microsoft", "Seeded default provider: Microsoft");
            seeded_count += 1;
        }
    }

    // The Microsoft Graph `/me` probe and profile tool require User.Read.
    // Add it to the original system seed without overwriting an operator's
    // customized scope list.
    collection
        .update_one(
            doc! {
                "slug": "microsoft",
                "created_by": "system",
                "default_scopes": { "$type": "array", "$nin": ["User.Read"] },
            },
            doc! {
                "$addToSet": { "default_scopes": "User.Read" },
                "$set": { "updated_at": bson::DateTime::from_chrono(now) },
            },
        )
        .await?;

    // 18. TikTok (OAuth2)
    if !slug_exists!("tiktok") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "tiktok".to_string(),
            name: "TikTok".to_string(),
            description: Some("TikTok account access via OAuth 2.0".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://www.tiktok.com/v2/auth/authorize/".to_string()),
            token_url: Some("https://open.tiktokapis.com/v2/oauth/token/".to_string()),
            revocation_url: Some("https://open.tiktokapis.com/v2/oauth/revoke/".to_string()),
            revocation: Some(RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: "rfc7009".to_string(),
                url: "https://open.tiktokapis.com/v2/oauth/revoke/".to_string(),
                auth: "inherit".to_string(),
                revokes_grant: false,
            }),
            default_scopes: Some(vec!["user.info.basic".to_string()]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some(
                "https://developers.tiktok.com/doc/oauth-user-access-token-management/".to_string(),
            ),
            is_active: true,
            credential_mode: "user".to_string(),
            token_endpoint_auth_method: "client_secret_post".to_string(),
            token_request_encoding: None,
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: true,
            extra_auth_params: None,
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: Some("client_key".to_string()),
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 1,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "tiktok", "Seeded default provider: TikTok");
            seeded_count += 1;
        }
    }

    // 19. Twitch (OAuth2)
    if !slug_exists!("twitch") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "twitch".to_string(),
            name: "Twitch".to_string(),
            description: Some("Twitch account access via OAuth 2.0".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://id.twitch.tv/oauth2/authorize".to_string()),
            token_url: Some("https://id.twitch.tv/oauth2/token".to_string()),
            revocation_url: Some("https://id.twitch.tv/oauth2/revoke".to_string()),
            revocation: Some(RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: "rfc7009".to_string(),
                url: "https://id.twitch.tv/oauth2/revoke".to_string(),
                auth: "client_id".to_string(),
                revokes_grant: false,
            }),
            default_scopes: Some(vec!["user:read:email".to_string()]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some("https://dev.twitch.tv/docs/authentication/".to_string()),
            is_active: true,
            credential_mode: "user".to_string(),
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
            created_by: "system".to_string(),
            revocation_seed_version: 1,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "twitch", "Seeded default provider: Twitch");
            seeded_count += 1;
        }
    }

    // 20. Reddit (OAuth2)
    if !slug_exists!("reddit") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "reddit".to_string(),
            name: "Reddit".to_string(),
            description: Some("Reddit account access via OAuth 2.0".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://www.reddit.com/api/v1/authorize".to_string()),
            token_url: Some("https://www.reddit.com/api/v1/access_token".to_string()),
            revocation_url: Some("https://www.reddit.com/api/v1/revoke_token".to_string()),
            revocation: Some(RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: "rfc7009".to_string(),
                url: "https://www.reddit.com/api/v1/revoke_token".to_string(),
                auth: "inherit".to_string(),
                revokes_grant: false,
            }),
            default_scopes: Some(vec!["identity".to_string()]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: false,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some("https://www.reddit.com/dev/api/oauth".to_string()),
            is_active: true,
            credential_mode: "user".to_string(),
            token_endpoint_auth_method: "client_secret_basic".to_string(),
            token_request_encoding: None,
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: true,
            extra_auth_params: Some(HashMap::from([(
                "duration".to_string(),
                "permanent".to_string(),
            )])),
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: None,
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 1,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "reddit", "Seeded default provider: Reddit");
            seeded_count += 1;
        }
    }

    // Upgrade existing lark/feishu providers with corrected documentation URLs
    let old_lark_doc_url = "https://open.larksuite.com/document/server-docs/authentication-management/access-token/authorize-user-access-token";
    if let Some(existing) = collection
        .find_one(doc! { "slug": "lark", "documentation_url": old_lark_doc_url })
        .await?
    {
        collection
            .update_one(
                doc! { "_id": &existing.id },
                doc! { "$set": {
                    "documentation_url": "https://open.larksuite.com/document/common-capabilities/sso/api/obtain-oauth-code",
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                }},
            )
            .await?;
        tracing::info!(
            slug = "lark",
            "Updated existing provider with corrected documentation URL"
        );
    }
    let old_feishu_doc_url = "https://open.feishu.cn/document/server-docs/authentication-management/access-token/authorize-user-access-token";
    if let Some(existing) = collection
        .find_one(doc! { "slug": "feishu", "documentation_url": old_feishu_doc_url })
        .await?
    {
        collection
            .update_one(
                doc! { "_id": &existing.id },
                doc! { "$set": {
                    "documentation_url": "https://open.feishu.cn/document/common-capabilities/sso/api/obtain-oauth-code",
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                }},
            )
            .await?;
        tracing::info!(
            slug = "feishu",
            "Updated existing provider with corrected documentation URL"
        );
    }

    // 21. Lark / Larksuite (OAuth2)
    if !slug_exists!("lark") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "lark".to_string(),
            name: "Lark".to_string(),
            description: Some("Lark (Larksuite) account access via OAuth 2.0".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some(
                "https://open.larksuite.com/open-apis/authen/v1/index".to_string(),
            ),
            token_url: Some(
                "https://open.larksuite.com/open-apis/authen/v2/oauth/token".to_string(),
            ),
            revocation_url: None,
            revocation: None,
            default_scopes: Some(vec![
                "contact:user.base:readonly".to_string(),
                "offline_access".to_string(),
            ]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some(
                "https://open.larksuite.com/document/common-capabilities/sso/api/obtain-oauth-code"
                    .to_string(),
            ),
            is_active: true,
            credential_mode: "user".to_string(),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "lark", "Seeded default provider: Lark");
            seeded_count += 1;
        }
    }

    // 20b. Feishu (China variant of Lark, OAuth2)
    if !slug_exists!("feishu") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "feishu".to_string(),
            name: "Feishu".to_string(),
            description: Some(
                "Feishu (飞书) account access via OAuth 2.0 (China region)".to_string(),
            ),
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://open.feishu.cn/open-apis/authen/v1/index".to_string()),
            token_url: Some("https://open.feishu.cn/open-apis/authen/v2/oauth/token".to_string()),
            revocation_url: None,
            revocation: None,
            default_scopes: Some(vec![
                "contact:user.base:readonly".to_string(),
                "offline_access".to_string(),
            ]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some(
                "https://open.feishu.cn/document/common-capabilities/sso/api/obtain-oauth-code"
                    .to_string(),
            ),
            is_active: true,
            credential_mode: "user".to_string(),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "feishu", "Seeded default provider: Feishu");
            seeded_count += 1;
        }
    }

    // 22. Telegram Login Widget (telegram_widget)
    if !slug_exists!("telegram") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "telegram".to_string(),
            name: "Telegram".to_string(),
            description: Some(
                "Telegram identity verification via Login Widget (HMAC-SHA256)".to_string(),
            ),
            provider_type: "telegram_widget".to_string(),
            authorization_url: None,
            token_url: None,
            revocation_url: None,
            revocation: None,
            default_scopes: None,
            // client_secret_encrypted is reused to store the encrypted bot token
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: false,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some("https://core.telegram.org/widgets/login".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "telegram", "Seeded default provider: Telegram Login");
            seeded_count += 1;
        }
    }

    // 23. Telegram Bot API (API Key)
    if !slug_exists!("telegram-bot") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "telegram-bot".to_string(),
            name: "Telegram Bot API".to_string(),
            description: Some(
                "Access the Telegram Bot API to send messages and manage bots".to_string(),
            ),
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
            api_key_instructions: Some(
                "Create a bot via @BotFather on Telegram, then copy the bot token (e.g. 123456789:ABCdefGHI_jklMNOpqrSTUvwx)."
                    .to_string(),
            ),
            api_key_url: Some("https://t.me/BotFather".to_string()),
            icon_url: None,
            documentation_url: Some("https://core.telegram.org/bots/api".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(
                slug = "telegram-bot",
                "Seeded default provider: Telegram Bot API"
            );
            seeded_count += 1;
        }
    }

    // 22b. Lark Bot API (API Key — app credentials for tenant token exchange)
    if !slug_exists!("lark-bot") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "lark-bot".to_string(),
            name: "Lark Bot API".to_string(),
            description: Some(
                "Lark bot tenant credentials. NyxID stores your app_secret and injects \
                 it into tenant_access_token exchange requests so the secret never leaves \
                 the server. Used to authenticate as a Lark bot rather than as a user."
                    .to_string(),
            ),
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
            api_key_instructions: Some(
                "Create a custom app at https://open.larksuite.com/app, then enter its \
                 App ID and App Secret. NyxID exchanges them for a tenant access token."
                    .to_string(),
            ),
            api_key_url: Some("https://open.larksuite.com/app".to_string()),
            icon_url: None,
            documentation_url: Some(
                "https://open.larksuite.com/document/server-docs/getting-started/api-access-token/auth-v3/tenant_access_token_internal"
                    .to_string(),
            ),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "lark-bot", "Seeded default provider: Lark Bot API");
            seeded_count += 1;
        }
    }

    // 22c. Feishu Bot API (China region — same as Lark Bot)
    if !slug_exists!("feishu-bot") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "feishu-bot".to_string(),
            name: "Feishu Bot API".to_string(),
            description: Some(
                "Feishu bot tenant credentials (China region). NyxID stores your app_secret \
                 and injects it into tenant_access_token exchange requests so the secret \
                 never leaves the server. Same as Lark Bot but for the China-region domain."
                    .to_string(),
            ),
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
            api_key_instructions: Some(
                "Create a custom app at https://open.feishu.cn/app, then enter its \
                 App ID and App Secret. NyxID exchanges them for a tenant access token."
                    .to_string(),
            ),
            api_key_url: Some("https://open.feishu.cn/app".to_string()),
            icon_url: None,
            documentation_url: Some(
                "https://open.feishu.cn/document/server-docs/authentication-management/access-token/tenant_access_token_internal"
                    .to_string(),
            ),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(
                slug = "feishu-bot",
                "Seeded default provider: Feishu Bot API"
            );
            seeded_count += 1;
        }
    }

    // 22d. Discord Bot API (API Key — persistent bot token)
    if !slug_exists!("discord-bot") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "discord-bot".to_string(),
            name: "Discord Bot API".to_string(),
            description: Some(
                "Discord bot token credentials. NyxID stores your bot token and injects \
                 it as `Authorization: Bot <token>` on outbound calls. Tokens are \
                 persistent and never expire."
                    .to_string(),
            ),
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
            api_key_instructions: Some(
                "Create an application at https://discord.com/developers/applications, \
                 add a Bot, then copy the Bot Token. Do not include the 'Bot ' prefix -- \
                 NyxID adds it automatically."
                    .to_string(),
            ),
            api_key_url: Some("https://discord.com/developers/applications".to_string()),
            icon_url: None,
            documentation_url: Some(
                "https://docs.discord.com/developers/reference#authentication".to_string(),
            ),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(
                slug = "discord-bot",
                "Seeded default provider: Discord Bot API"
            );
            seeded_count += 1;
        }
    }

    // 22e. Slack Bot API (API Key — bot user OAuth token `xoxb-`)
    if !slug_exists!("slack-bot") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "slack-bot".to_string(),
            name: "Slack Bot API".to_string(),
            description: Some(
                "Slack bot user (`xoxb-`) token credentials. NyxID stores your bot \
                 token and injects it as `Authorization: Bearer <token>` on outbound \
                 calls. Tokens are long-lived; rotate them in the Slack app UI."
                    .to_string(),
            ),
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
            api_key_instructions: Some(
                "Create a Slack app at https://api.slack.com/apps, add the bot scopes \
                 you need (e.g. `chat:write`, `channels:read`, `users:read`), install \
                 the app to your workspace, then copy the **Bot User OAuth Token** \
                 (starts with `xoxb-`) from OAuth & Permissions."
                    .to_string(),
            ),
            api_key_url: Some("https://api.slack.com/apps".to_string()),
            icon_url: None,
            documentation_url: Some(
                "https://api.slack.com/authentication/token-types#bot".to_string(),
            ),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "slack-bot", "Seeded default provider: Slack Bot API");
            seeded_count += 1;
        }
    }

    // WhatsApp Business Platform (direct Meta Cloud API).
    if !slug_exists!("whatsapp-business") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "whatsapp-business".to_string(),
            name: "WhatsApp Business Platform".to_string(),
            description: Some("WhatsApp Business Platform credentials for the direct Meta Cloud API. NyxID injects the System User token as Authorization: Bearer. The WhatsApp Business App and Twilio API are not supported.".to_string()),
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
            api_key_instructions: Some("In Meta Business Settings, create a System User token with whatsapp_business_messaging and whatsapp_business_management permissions and assign your WhatsApp Business Account. Use the Phone Number ID in Cloud API paths.".to_string()),
            api_key_url: Some("https://developers.facebook.com/apps".to_string()),
            icon_url: None,
            documentation_url: Some(
                "https://developers.facebook.com/documentation/business-messaging/whatsapp/overview".to_string(),
            ),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(
                slug = "whatsapp-business",
                "Seeded default provider: WhatsApp Business Platform"
            );
            seeded_count += 1;
        }
    }

    // 24. OpenClaw (API Key + self-hosted gateway URL)
    if !slug_exists!("openclaw") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "openclaw".to_string(),
            name: "OpenClaw".to_string(),
            description: Some(
                "Connect your self-hosted OpenClaw AI gateway for multi-channel agent access"
                    .to_string(),
            ),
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
            api_key_instructions: Some(
                "Enter your OpenClaw gateway bearer token (OPENCLAW_GATEWAY_TOKEN). \
                 You also need to provide your gateway URL (e.g., http://localhost:18789)."
                    .to_string(),
            ),
            api_key_url: None,
            icon_url: None,
            documentation_url: Some("https://docs.openclaw.ai/gateway/authentication".to_string()),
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
            requires_gateway_url: true,
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "openclaw", "Seeded default provider: OpenClaw");
            seeded_count += 1;
        }
    }

    // 25. OpenRouter (API Key)
    if !slug_exists!("openrouter") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "openrouter".to_string(),
            name: "OpenRouter".to_string(),
            description: Some(
                "Unified API for hundreds of AI models across providers through a \
                 single OpenAI-compatible endpoint (pay-per-use billing)"
                    .to_string(),
            ),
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
            api_key_instructions: Some(
                "Get your API key from https://openrouter.ai/keys".to_string(),
            ),
            api_key_url: Some("https://openrouter.ai/keys".to_string()),
            icon_url: None,
            documentation_url: Some("https://openrouter.ai/docs".to_string()),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "openrouter", "Seeded default provider: OpenRouter");
            seeded_count += 1;
        }
    }

    // 26. Notion (OAuth2)
    for (slug, name, host) in [
        ("posthog", "PostHog (US)", "https://us.posthog.com"),
        ("posthog-eu", "PostHog (EU)", "https://eu.posthog.com"),
    ] {
        if slug_exists!(slug) {
            continue;
        }
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: slug.to_string(),
            name: name.to_string(),
            description: Some("PostHog analytics API access via OAuth 2.0.".to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some(format!("{host}/oauth/authorize/")),
            token_url: Some(format!("{host}/oauth/token/")),
            revocation_url: Some(format!("{host}/oauth/revoke/")),
            revocation: Some(RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: "rfc7009".to_string(),
                url: format!("{host}/oauth/revoke/"),
                auth: "inherit".to_string(),
                revokes_grant: false,
            }),
            default_scopes: Some(
                crate::services::scope_catalog::POSTHOG_DEFAULT_SCOPES
                    .iter()
                    .map(|scope| (*scope).to_string())
                    .collect(),
            ),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some("https://posthog.com/docs/api/oauth".to_string()),
            is_active: true,
            credential_mode: "both".to_string(),
            token_endpoint_auth_method: "client_secret_post".to_string(),
            token_request_encoding: Some("form".to_string()),
            oauth_request_headers: HashMap::new(),
            supports_oauth_scopes: true,
            extra_auth_params: None,
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: None,
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 1,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug, "Seeded default PostHog provider");
            seeded_count += 1;
        }
    }

    // Capabilities and page access are chosen in Notion, not via scopes.
    // OAuth uses JSON + Basic auth and rotates refresh tokens. Notion does
    // not document expires_in; persist it only when actually returned.
    if !slug_exists!("notion") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "notion".to_string(),
            name: "Notion".to_string(),
            description: Some(
                "Notion workspace access via OAuth 2.0. The pages and databases \
                 an integration can reach are selected by the user during \
                 authorization."
                    .to_string(),
            ),
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://api.notion.com/v1/oauth/authorize".to_string()),
            token_url: Some("https://api.notion.com/v1/oauth/token".to_string()),
            revocation_url: Some("https://api.notion.com/v1/oauth/revoke".to_string()),
            revocation: Some(RevocationConfig {
                effect_scope: None,
                request_encoding: "json".to_string(),
                style: "rfc7009".to_string(),
                url: "https://api.notion.com/v1/oauth/revoke".to_string(),
                // "inherit" resolves to HTTP Basic here because
                // `token_endpoint_auth_method` is `client_secret_basic`,
                // which is what Notion's revoke endpoint expects.
                auth: "inherit".to_string(),
                // Revoking one Notion token does not touch other bot
                // installations of the same integration, so no cascade
                // confirmation is warranted.
                revokes_grant: false,
            }),
            default_scopes: None,
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: false,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some("https://developers.notion.com/docs/authorization".to_string()),
            is_active: true,
            // "both": BYO wins when present, otherwise the ops-provisioned
            // platform OAuth app (one-click connect). Deliberately NOT added
            // to SEEDED_USER_CREDENTIAL_OAUTH_PROVIDER_SLUGS, so an ops
            // update to this row survives restarts.
            credential_mode: "both".to_string(),
            token_endpoint_auth_method: "client_secret_basic".to_string(),
            token_request_encoding: Some("json".to_string()),
            oauth_request_headers: HashMap::from([(
                "Notion-Version".to_string(),
                "2022-06-28".to_string(),
            )]),
            supports_oauth_scopes: false,
            extra_auth_params: Some(HashMap::from([("owner".to_string(), "user".to_string())])),
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: None,
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 1,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "notion", "Seeded default provider: Notion");
            seeded_count += 1;
        }
    }

    // Repair rows from the initial Notion seed, without replacing operator settings.
    for (field, value) in [
        (
            "token_request_encoding",
            bson::Bson::String("json".to_string()),
        ),
        (
            "oauth_request_headers",
            bson::Bson::Document(doc! { "Notion-Version": "2022-06-28" }),
        ),
        ("supports_oauth_scopes", bson::Bson::Boolean(false)),
    ] {
        collection
            .update_many(
                doc! { "slug": "notion", "created_by": "system", field: { "$exists": false } },
                doc! { "$set": { field: value } },
            )
            .await?;
    }
    collection.update_many(
        doc! { "slug": "notion", "created_by": "system", "revocation.url": "https://api.notion.com/v1/oauth/revoke",
            "revocation.request_encoding": { "$exists": false } },
        doc! { "$set": { "revocation.request_encoding": "json" } },
    ).await?;

    // Cloud billing providers (NyxID#716, #778). AWS uses direct sigv4
    // injection (non-delegated). Google Cloud uses the standard OAuth2
    // delegated flow via the new `google-cloud` provider + `api-google-cloud`
    // service (user supplies --endpoint-url per add).
    if !slug_exists!("aws-billing") {
        let provider = ProviderConfig {
        apex_profile: None,
            client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "aws-billing".to_string(),
            name: "AWS Billing".to_string(),
            description: Some(
                "AWS Cost Explorer and related billing APIs from the management \
                 (payer) account in an AWS Organization. Credentials must be from \
                 the management account — linked-account keys cannot read \
                 consolidated billing."
                    .to_string(),
            ),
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
            api_key_instructions: Some(
                "Create an IAM user in the AWS Organization management account with \
                 a policy granting `ce:GetCostAndUsage` and \
                 `ce:GetCostAndUsageWithResources`. Generate an access key for \
                 that user and supply it as JSON: \
                 {\"access_key_id\":\"AKIA...\",\"secret_access_key\":\"...\",\
                 \"region\":\"us-east-1\",\"service\":\"ce\"}. \
                 The IAM policy itself enforces read-only — NyxID does not \
                 mediate that boundary."
                    .to_string(),
            ),
            api_key_url: Some(
                "https://console.aws.amazon.com/iam/home#/users".to_string(),
            ),
            icon_url: None,
            documentation_url: Some(
                "https://docs.aws.amazon.com/aws-cost-management/latest/APIReference/API_GetCostAndUsage.html"
                    .to_string(),
            ),
            is_active: true,
            credential_mode: "user".to_string(),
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
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = "aws-billing", "Seeded default provider: AWS Billing");
            seeded_count += 1;
        }
    }

    // Google Cloud (OAuth2) — replaces the old gcp-billing / gcp-bigquery
    // service-account seeds (NyxID#778). One provider entry; users pick the
    // actual Google API host per `nyxid service add` via --endpoint-url.
    // Default scope is the read-only umbrella; --scope can add others.
    if !slug_exists!("google-cloud") {
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: "google-cloud".to_string(),
            name: "Google Cloud".to_string(),
            description: Some(
                "Google Cloud APIs (Cloud Billing, BigQuery, Compute, etc.) via \
                 OAuth 2.0 user accounts. Supply the concrete API host via \
                 --endpoint-url when adding the service (e.g. \
                 https://cloudbilling.googleapis.com). A single OAuth token \
                 (from this provider) is reused across any number of Google API \
                 hosts. Default scope: cloud-platform.read-only."
                    .to_string(),
            ),
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://accounts.google.com/o/oauth2/v2/auth".to_string()),
            token_url: Some("https://oauth2.googleapis.com/token".to_string()),
            revocation_url: Some("https://oauth2.googleapis.com/revoke".to_string()),
            revocation: Some(RevocationConfig {
                effect_scope: Some(
                    crate::models::provider_config::RevocationEffectScope::GrantWide,
                ),
                request_encoding: "form".to_string(),
                style: "rfc7009".to_string(),
                url: "https://oauth2.googleapis.com/revoke".to_string(),
                auth: "none".to_string(),
                revokes_grant: true,
            }),
            default_scopes: Some(vec![
                "https://www.googleapis.com/auth/cloud-platform.read-only".to_string(),
            ]),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some("https://cloud.google.com/docs/authentication".to_string()),
            is_active: true,
            credential_mode: "user".to_string(),
            token_endpoint_auth_method: "client_secret_post".to_string(),
            token_request_encoding: None,
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: true,
            // Google only returns a refresh_token when the auth request carries
            // access_type=offline + prompt=consent. Without these the user gets
            // a 1-hour access token and broker calls start failing the moment
            // it expires. Matches the seeded `google` provider above.
            extra_auth_params: Some(HashMap::from([
                ("access_type".to_string(), "offline".to_string()),
                ("prompt".to_string(), "consent".to_string()),
            ])),
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: None,
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 1,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(
                slug = "google-cloud",
                "Seeded default provider: Google Cloud"
            );
            seeded_count += 1;
        }
    }

    // Note once per startup that the google-cloud provider has no
    // platform-level OAuth client configured. This is the default fresh-deploy
    // state. It is NOT a hard error: with credential_mode=user (the seeded
    // default), users can still connect by passing --oauth-client-id /
    // --oauth-client-secret-env on `nyxid service add api-google-cloud
    // --oauth`. Admins who want a platform default can PATCH
    // /api/v1/providers/google-cloud with a client_id/secret and switch
    // credential_mode to "admin" or "both".
    if let Some(gc) = collection.find_one(doc! { "slug": "google-cloud" }).await?
        && gc.client_id_encrypted.is_none()
    {
        tracing::info!(
            slug = "google-cloud",
            "google-cloud provider has no platform OAuth client configured. \
             Users can still connect via BYO credentials \
             (--oauth-client-id / --oauth-client-secret-env on \
             `nyxid service add api-google-cloud --oauth`). To set a platform \
             default, PATCH /api/v1/providers/google-cloud with a \
             client_id/secret and flip credential_mode to \"admin\" or \"both\"."
        );
    }

    // Managed OAuth connectors with fixed provider endpoints. Keep
    // these in a data-driven registry so adding a connector cannot silently
    // diverge from the standard provider defaults. Client credentials remain
    // operator-configured; `both` permits a BYO app when a deployment has not
    // provisioned a NyxID platform app yet.
    for seed in MANAGED_OAUTH_PROVIDER_SEEDS {
        if slug_exists!(seed.slug) {
            continue;
        }
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: seed.slug.to_string(),
            name: seed.name.to_string(),
            description: Some(seed.description.to_string()),
            provider_type: "oauth2".to_string(),
            authorization_url: Some(seed.authorization_url.to_string()),
            token_url: Some(seed.token_url.to_string()),
            revocation_url: None,
            revocation: None,
            default_scopes: seed
                .default_scopes
                .map(|scopes| scopes.iter().map(|scope| (*scope).to_string()).collect()),
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: seed.supports_pkce,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: Some(seed.documentation_url.to_string()),
            is_active: true,
            credential_mode: "both".to_string(),
            token_endpoint_auth_method: seed.token_endpoint_auth_method.to_string(),
            token_request_encoding: seed.token_request_encoding.map(str::to_string),
            oauth_request_headers: HashMap::new(),
            supports_oauth_scopes: seed.slug != "stripe",
            extra_auth_params: seed.extra_auth_params.map(|params| {
                params
                    .iter()
                    .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                    .collect()
            }),
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: seed.client_id_param_name.map(str::to_string),
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        validate_seeded_provider_options(&provider)?;
        if insert_seeded_provider(&collection, &provider).await? {
            tracing::info!(slug = seed.slug, "Seeded managed OAuth provider");
            seeded_count += 1;
        }
    }

    backfill_provider_revocation(&collection).await?;
    backfill_bot_credential_instructions(&collection).await?;

    for adapter in super::channel_adapters::registered_adapters(&std::sync::Arc::new(
        super::provider_token_exchange_service::TokenExchangeCache::new(),
    )) {
        if let super::channel_platform::CredentialResolution::OAuthConnection {
            provider_slug,
            required_scopes,
        } = adapter.credential_resolution()
        {
            collection.update_one(doc! { "slug": provider_slug }, vec![doc! { "$set": {
                "default_scopes": { "$setUnion": [{ "$ifNull": ["$default_scopes", []] }, required_scopes] },
            } }]).await?;
        }
    }

    if seeded_count > 0 {
        tracing::info!(count = seeded_count, "Default provider seeding complete");
    }

    // Migration (NyxID#238): normalize `credential_mode` on `api_key` providers
    // to "admin". The field only meaningfully gates OAuth client-credential
    // setup for oauth2/device_code providers; on api_key it's inert, and the
    // API now rejects non-"admin" values on create/update. Earlier seeds
    // (telegram-bot, lark-bot, feishu-bot, discord-bot) inserted "user",
    // which would block admin edits of those rows. Idempotent via $ne filter.
    let api_key_mode_migration = collection
        .update_many(
            doc! {
                "provider_type": "api_key",
                "credential_mode": { "$ne": "admin" },
            },
            doc! { "$set": {
                "credential_mode": "admin",
                "updated_at": bson::DateTime::from_chrono(Utc::now()),
            }},
        )
        .await?;
    if api_key_mode_migration.modified_count > 0 {
        tracing::info!(
            count = api_key_mode_migration.modified_count,
            "Normalized credential_mode=admin on existing api_key providers (NyxID#238)"
        );
    }

    Ok(())
}

// Like STALE_SEED_DESCRIPTIONS, recognize only the exact old system seed.
// Custom/admin text, explicit clears and non-system providers are preserved.
async fn backfill_bot_credential_instructions(
    collection: &mongodb::Collection<ProviderConfig>,
) -> AppResult<()> {
    for (slug, domain) in [
        ("lark-bot", "open.larksuite.com"),
        ("feishu-bot", "open.feishu.cn"),
    ] {
        let old = format!(
            "Create a custom app at https://{domain}/app, then copy the App Secret. The App ID is sent in your request body when calling /auth/v3/tenant_access_token/internal."
        );
        let new = format!(
            "Create a custom app at https://{domain}/app, then enter its App ID and App Secret. NyxID exchanges them for a tenant access token."
        );
        collection.update_many(
            doc! {"slug":slug, "created_by":"system", "provider_type":"api_key", "api_key_instructions":old},
            doc! {"$set":{"api_key_instructions":new,"updated_at":bson::DateTime::from_chrono(Utc::now())}},
        ).await?;
    }
    Ok(())
}

struct RevocationSeedUpgrade {
    slug: &'static str,
    authorization_url: &'static str,
    token_url: &'static str,
    style: &'static str,
    url: &'static str,
    auth: &'static str,
    revokes_grant: bool,
    revocation_url: Option<&'static str>,
}

const REVOCATION_SEED_UPGRADES: &[RevocationSeedUpgrade] = &[
    RevocationSeedUpgrade {
        slug: "github",
        authorization_url: "https://github.com/login/oauth/authorize",
        token_url: "https://github.com/login/oauth/access_token",
        style: "github",
        url: "https://api.github.com/applications",
        auth: "inherit",
        revokes_grant: true,
        revocation_url: None,
    },
    RevocationSeedUpgrade {
        slug: "facebook",
        authorization_url: "https://www.facebook.com/v21.0/dialog/oauth",
        token_url: "https://graph.facebook.com/v21.0/oauth/access_token",
        style: "facebook_deauth",
        url: "https://graph.facebook.com/v21.0/me/permissions",
        auth: "inherit",
        revokes_grant: true,
        revocation_url: None,
    },
    RevocationSeedUpgrade {
        slug: "slack",
        authorization_url: "https://slack.com/oauth/v2/authorize",
        token_url: "https://slack.com/api/oauth.v2.access",
        style: "self_bearer",
        url: "https://slack.com/api/auth.revoke",
        auth: "inherit",
        revokes_grant: false,
        revocation_url: None,
    },
    RevocationSeedUpgrade {
        slug: "google",
        authorization_url: "https://accounts.google.com/o/oauth2/v2/auth",
        token_url: "https://oauth2.googleapis.com/token",
        style: "rfc7009",
        url: "https://oauth2.googleapis.com/revoke",
        auth: "none",
        revokes_grant: true,
        revocation_url: Some("https://oauth2.googleapis.com/revoke"),
    },
    RevocationSeedUpgrade {
        slug: "google-cloud",
        authorization_url: "https://accounts.google.com/o/oauth2/v2/auth",
        token_url: "https://oauth2.googleapis.com/token",
        style: "rfc7009",
        url: "https://oauth2.googleapis.com/revoke",
        auth: "none",
        revokes_grant: true,
        revocation_url: Some("https://oauth2.googleapis.com/revoke"),
    },
    RevocationSeedUpgrade {
        slug: "twitch",
        authorization_url: "https://id.twitch.tv/oauth2/authorize",
        token_url: "https://id.twitch.tv/oauth2/token",
        style: "rfc7009",
        url: "https://id.twitch.tv/oauth2/revoke",
        auth: "client_id",
        revokes_grant: false,
        revocation_url: Some("https://id.twitch.tv/oauth2/revoke"),
    },
    RevocationSeedUpgrade {
        slug: "linkedin",
        authorization_url: "https://www.linkedin.com/oauth/v2/authorization",
        token_url: "https://www.linkedin.com/oauth/v2/accessToken",
        style: "rfc7009",
        url: "https://www.linkedin.com/oauth/v2/revoke",
        auth: "inherit",
        revokes_grant: false,
        revocation_url: Some("https://www.linkedin.com/oauth/v2/revoke"),
    },
];

/// Deterministic validation shared by trusted seeds and admin input. Keep DNS
/// resolution out of this helper: startup seed/backfill paths call it offline,
/// while admin writes separately call `validate_public_http_url` below.
fn validate_revocation_url_shape(url: &str) -> AppResult<()> {
    let parsed = url::Url::parse(url)
        .map_err(|_| AppError::ValidationError("revocation.url must be a valid URL".to_string()))?;
    if parsed.scheme() != "https" {
        return Err(AppError::ValidationError(
            "revocation.url must use https".to_string(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AppError::ValidationError(
            "revocation.url must not include userinfo".to_string(),
        ));
    }
    Ok(())
}

pub async fn validate_revocation_url(url: &str) -> AppResult<()> {
    #[cfg(test)]
    if crate::test_utils::is_registered_loopback_revocation_url(url) {
        return Ok(());
    }
    validate_revocation_url_shape(url)?;
    crate::services::url_validation::validate_public_http_url(url, "revocation.url").await
}

pub async fn validate_revocation_config(
    provider_type: &str,
    revocation: &RevocationConfig,
) -> AppResult<()> {
    use crate::models::provider_config::RevocationEffectScope;
    let consistent = match revocation.effect_scope {
        None => true,
        Some(RevocationEffectScope::TokenOnly) => {
            !revocation.revokes_grant && revocation.style != "facebook_deauth"
        }
        Some(RevocationEffectScope::GrantWide) => revocation.revokes_grant,
        Some(RevocationEffectScope::RequestScoped) => {
            revocation.revokes_grant && revocation.style == "github"
        }
    };
    if !consistent {
        return Err(AppError::ValidationError("revocation.effect_scope must match the reviewed protocol style and revokes_grant policy".into()));
    }
    validate_oauth_request_options(Some(&revocation.request_encoding), None)?;
    if matches!(provider_type, "api_key" | "telegram_widget") {
        return Err(AppError::ValidationError(
            "revocation is only supported for oauth2 and device_code providers".to_string(),
        ));
    }
    const STYLES: &[&str] = &["rfc7009", "github", "self_bearer", "facebook_deauth"];
    if !STYLES.contains(&revocation.style.as_str()) {
        return Err(AppError::ValidationError(format!(
            "revocation.style must be one of: {}",
            STYLES.join(", ")
        )));
    }
    const AUTH_MODES: &[&str] = &["inherit", "none", "client_id", "basic", "post"];
    if !AUTH_MODES.contains(&revocation.auth.as_str()) {
        return Err(AppError::ValidationError(format!(
            "revocation.auth must be one of: {}",
            AUTH_MODES.join(", ")
        )));
    }
    validate_revocation_url(&revocation.url).await
}

async fn remove_unsafe_oauth_headers(db: &mongodb::Database) -> AppResult<()> {
    let collection = db.collection::<bson::Document>(COLLECTION_NAME);
    let mut rows = collection
        .find(doc! { "oauth_request_headers": { "$type": "object" } })
        .await?;
    while let Some(row) = rows.try_next().await? {
        let headers = row
            .get_document("oauth_request_headers")
            .map_err(|_| AppError::Internal("Invalid OAuth header document".into()))?;
        let sanitized: bson::Document = headers
            .iter()
            .filter(|(name, value)| {
                value.as_str().is_some_and(|value| {
                    crate::models::provider_config::is_public_oauth_header(name, value)
                })
            })
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        if &sanitized != headers {
            collection.update_one(
                doc! { "_id": row.get("_id").cloned().unwrap_or_default(), "oauth_request_headers": headers.clone() },
                doc! { "$set": { "oauth_request_headers": sanitized } },
            ).await?;
        }
    }
    Ok(())
}

pub fn validate_oauth_request_options(
    encoding: Option<&str>,
    headers: Option<&HashMap<String, String>>,
) -> AppResult<()> {
    if encoding.is_some_and(|value| !["form", "json"].contains(&value)) {
        return Err(AppError::ValidationError(
            "OAuth request encoding must be one of: form, json".to_string(),
        ));
    }
    if let Some(headers) = headers {
        if headers.len() > 20 {
            return Err(AppError::ValidationError(
                "Too many OAuth request headers (maximum 20)".to_string(),
            ));
        }
        for (name, value) in headers {
            if !crate::models::provider_config::is_public_oauth_header(name, value) {
                return Err(AppError::ValidationError(
                    "OAuth headers only support Notion-Version and Anthropic-Version with YYYY-MM-DD dates".to_string(),
                ));
            }
        }
    }
    Ok(())
}

fn validate_seeded_provider_options(provider: &ProviderConfig) -> AppResult<()> {
    validate_oauth_request_options(
        provider.token_request_encoding.as_deref(),
        Some(&provider.oauth_request_headers),
    )?;
    if let Some(revocation) = provider.revocation.as_ref() {
        validate_oauth_request_options(Some(&revocation.request_encoding), None)?;
        validate_revocation_url_shape(&revocation.url)?;
    }
    Ok(())
}

async fn backfill_provider_revocation(
    collection: &mongodb::Collection<ProviderConfig>,
) -> AppResult<()> {
    let now = bson::DateTime::from_chrono(Utc::now());
    let lifted = collection
        .update_many(
            doc! {
                "revocation_url": { "$type": "string" },
                "$or": [
                    { "revocation": { "$exists": false } },
                    { "revocation": null },
                ],
            },
            vec![doc! { "$set": {
                "revocation": {
                    "style": "rfc7009",
                    "url": "$revocation_url",
                    "auth": "inherit",
                    "revokes_grant": false,
                },
                "updated_at": &now,
            }}],
        )
        .await?;
    if lifted.modified_count > 0 {
        tracing::info!(
            count = lifted.modified_count,
            "Lifted legacy provider revocation URLs into structured configuration"
        );
    }

    for upgrade in REVOCATION_SEED_UPGRADES {
        let filter = doc! {
            "slug": upgrade.slug,
            "created_by": "system",
            "$or": [
                { "revocation_seed_version": { "$exists": false } },
                { "revocation_seed_version": { "$lt": 1 } },
            ],
            "authorization_url": upgrade.authorization_url,
            "token_url": upgrade.token_url,
        };
        if collection.find_one(filter.clone()).await?.is_none() {
            continue;
        }
        validate_revocation_url_shape(upgrade.url)?;
        let mut set = doc! {
            "revocation": {
                "style": upgrade.style,
                "url": upgrade.url,
                "auth": upgrade.auth,
                "revokes_grant": upgrade.revokes_grant,
            },
            "revocation_seed_version": 1,
            "updated_at": &now,
        };
        if let Some(url) = upgrade.revocation_url {
            set.insert("revocation_url", url);
        }
        let result = collection.update_one(filter, doc! { "$set": set }).await?;
        if result.modified_count > 0 {
            tracing::info!(
                slug = upgrade.slug,
                version = 1,
                "Applied provider revocation seed upgrade"
            );
        }
    }

    // Google's revoke endpoint invalidates the account's project-wide grant.
    // Upgrade the old official seed so deleting one product uses cascade confirmation.
    collection
        .update_many(
            doc! {
                "slug": "google", "created_by": "system",
                "authorization_url": "https://accounts.google.com/o/oauth2/v2/auth",
                "token_url": "https://oauth2.googleapis.com/token",
                "revocation.url": "https://oauth2.googleapis.com/revoke",
                "revocation.style": "rfc7009",
                "revocation.revokes_grant": false,
            },
            doc! { "$set": { "revocation.revokes_grant": true, "updated_at": &now } },
        )
        .await?;
    // Reviewed contract metadata applies only to exact canonical system
    // configuration, never an administrator's endpoint/style override.
    // GitHub docs: REST Apps / OAuth applications, "Delete an app token"
    // versus "Delete an app authorization". Google web-server OAuth docs:
    // token revocation removes the application's grant, including related tokens.
    for (slug, url, style, scope) in [
        (
            "github",
            "https://api.github.com/applications",
            "github",
            "request_scoped",
        ),
        (
            "google",
            "https://oauth2.googleapis.com/revoke",
            "rfc7009",
            "grant_wide",
        ),
        (
            "google-cloud",
            "https://oauth2.googleapis.com/revoke",
            "rfc7009",
            "grant_wide",
        ),
    ] {
        let seed = REVOCATION_SEED_UPGRADES
            .iter()
            .find(|seed| seed.slug == slug)
            .expect("reviewed seed exists");
        collection.update_many(doc!{"slug":slug,"created_by":"system","authorization_url":seed.authorization_url,
            "token_url":seed.token_url,"revocation.url":url,"revocation.style":style,"revocation.auth":seed.auth,"revocation.revokes_grant":true,
            "$or":[{"revocation.effect_scope":{"$exists":false}},{"revocation.effect_scope":bson::Bson::Null}]},
            doc!{"$set":{"revocation.effect_scope":scope,"revocation.revokes_grant":true,"updated_at":&now}}).await?;
    }
    Ok(())
}

/// Whether a catalog slug belongs to the Lark / Feishu bot family, which
/// shares the declarative `token_exchange` config defined in the channel
/// adapter. Kept as a function so the matching logic has one home; new
/// token_exchange catalog entries should add their slug here (or grow a
/// proper per-seed config lookup if the list gets long).
fn is_lark_family_slug(slug: &str) -> bool {
    matches!(slug, "api-lark-bot" | "api-feishu-bot")
}

const LARK_FAMILY_REQUIRED_PERMISSIONS: &[&str] = &["bitable:app:readonly"];

fn seed_required_permissions(slug: &str) -> Option<&'static [&'static str]> {
    is_lark_family_slug(slug).then_some(LARK_FAMILY_REQUIRED_PERMISSIONS)
}

struct DefaultServiceSeed {
    provider_slug: &'static str,
    service_slug: &'static str,
    service_name: &'static str,
    base_url: &'static str,
    injection_method: &'static str,
    injection_key: &'static str,
    /// Optional override for the seeded `DownstreamService.auth_method`.
    /// When `None`, defaults to `"none"` (delegated/provider-managed).
    /// Set this for services where the user's static credential should be
    /// injected directly via the proxy `body`/`bot_bearer`/etc. methods.
    service_auth_method: Option<&'static str>,
    /// Optional override for `DownstreamService.auth_key_name`. Required
    /// when `service_auth_method` is `body`, `header`, `query`, or `path`.
    service_auth_key_name: Option<&'static str>,
    /// Optional rich description for the catalog entry. When `None`, a
    /// generic description is generated from the service name.
    description: Option<&'static str>,
    /// Required / recommended HTTP headers to inject on every proxy
    /// request for this service (e.g. `anthropic-version` on Anthropic).
    /// Applied at insert time and reconciled on every restart -- missing
    /// names are added back so a removed system header cannot
    /// permanently break proxy calls. Admin edits to the *value* of a
    /// seeded name are preserved (see
    /// `ensure_seeded_default_request_headers`).
    default_request_headers: Option<&'static [SeededHeader]>,
    service_category: &'static str,
    requires_user_credential: bool,
    homepage_url: Option<&'static str>,
    auth_notes: Option<&'static str>,
    known_limitations: Option<&'static str>,
}

/// Static, serializable form of `DefaultRequestHeader` for seed tables.
/// Kept separate so the seed can live in a `const` without allocating.
struct SeededHeader {
    name: &'static str,
    value: &'static str,
    /// When `true`, a caller-supplied value (or any lower-precedence
    /// layer) wins over this default. Use `true` for headers the client
    /// is expected to set themselves (e.g. versioned API headers).
    overridable: bool,
    sensitive: bool,
}

/// Per-slug capability overrides for seeded services.
///
/// Returns explicit `ServiceCapabilities` and `streaming_supported` values
/// for services whose WebSocket / streaming behavior is not
/// auto-discoverable from an OpenAPI or AsyncAPI spec. Keeps the seed
/// table declarative and lets the discovery endpoint surface accurate
/// capability flags to clients.
fn seed_capability_override(slug: &str) -> Option<(ServiceCapabilities, bool)> {
    match slug {
        "api-ifttt-mcp" => Some((
            ServiceCapabilities {
                supports_proxy_read: true,
                supports_proxy_write: true,
                supports_proxy_binary_upload: false,
                supports_direct_downstream_auth: false,
                supports_authoring_via_nyx: true,
                supports_websocket: false,
                supports_streaming: false,
            },
            false,
        )),
        "api-ifttt" => Some((
            ServiceCapabilities {
                supports_proxy_read: false,
                supports_proxy_write: true,
                supports_proxy_binary_upload: false,
                supports_direct_downstream_auth: false,
                supports_authoring_via_nyx: false,
                supports_websocket: false,
                supports_streaming: false,
            },
            false,
        )),
        "api-google-workspace"
        | "api-google-calendar"
        | "api-google-drive"
        | "api-google-gmail"
        | "api-google-docs"
        | "api-google-sheets"
        | "api-google-slides" => Some((
            ServiceCapabilities {
                supports_proxy_read: true,
                supports_proxy_write: true,
                supports_proxy_binary_upload: matches!(
                    slug,
                    "api-google-workspace" | "api-google-drive"
                ),
                supports_direct_downstream_auth: true,
                supports_authoring_via_nyx: true,
                supports_websocket: false,
                supports_streaming: false,
            },
            false,
        )),
        // OpenClaw Gateway speaks native WebSocket to its CLI/TUI
        // clients. The HTTP proxy path is supported but not all
        // downstream instances expose OpenAI-compatible HTTP endpoints,
        // so advertise WS + streaming so clients pick the right
        // transport. See ChronoAIProject/NyxID#160.
        "llm-openclaw" => Some((
            ServiceCapabilities {
                supports_proxy_read: true,
                supports_proxy_write: true,
                supports_proxy_binary_upload: false,
                supports_direct_downstream_auth: true,
                supports_authoring_via_nyx: false,
                supports_websocket: true,
                supports_streaming: true,
            },
            true,
        )),
        "api-firecrawl" => Some((
            ServiceCapabilities {
                supports_proxy_read: true,
                supports_proxy_write: true,
                supports_proxy_binary_upload: false,
                supports_direct_downstream_auth: true,
                supports_authoring_via_nyx: false,
                supports_websocket: false,
                supports_streaming: true,
            },
            true,
        )),
        "api-elevenlabs" => Some((
            ServiceCapabilities {
                supports_proxy_read: true,
                supports_proxy_write: true,
                supports_proxy_binary_upload: true,
                supports_direct_downstream_auth: true,
                supports_authoring_via_nyx: false,
                supports_websocket: true,
                supports_streaming: true,
            },
            true,
        )),
        "api-telnyx" => Some((
            ServiceCapabilities {
                supports_proxy_read: true,
                supports_proxy_write: true,
                supports_proxy_binary_upload: false,
                supports_direct_downstream_auth: true,
                supports_authoring_via_nyx: false,
                supports_websocket: true,
                supports_streaming: true,
            },
            true,
        )),
        "api-twilio" | "api-aurinko" | "api-supabase" => Some((
            ServiceCapabilities {
                supports_proxy_read: true,
                supports_proxy_write: true,
                supports_proxy_binary_upload: false,
                supports_direct_downstream_auth: true,
                supports_authoring_via_nyx: false,
                supports_websocket: false,
                supports_streaming: false,
            },
            false,
        )),
        // Notion accepts multipart file uploads on api.notion.com.
        "api-notion" => Some((
            ServiceCapabilities {
                supports_proxy_read: true,
                supports_proxy_write: true,
                supports_proxy_binary_upload: true,
                supports_direct_downstream_auth: true,
                supports_authoring_via_nyx: true,
                supports_websocket: false,
                supports_streaming: false,
            },
            false,
        )),
        _ => None,
    }
}

/// Required Notion API headers. `Notion-Version` is mandatory on every
/// request (Notion returns 400 without it), and `content-type` covers the
/// JSON-bodied endpoints. Both are `overridable: true` so a caller pinning
/// a different API version -- or an SDK that already sets these -- wins;
/// the defaults only apply when the caller omits them.
const NOTION_DEFAULT_HEADERS: &[SeededHeader] = &[
    SeededHeader {
        name: "Notion-Version",
        value: "2022-06-28",
        overridable: true,
        sensitive: false,
    },
    SeededHeader {
        name: "content-type",
        value: "application/json",
        overridable: true,
        sensitive: false,
    },
];

/// Required Anthropic API headers. `anthropic-version` is mandatory on every
/// request (rejected with 400 if missing); `content-type` is required for
/// the JSON-bodied endpoints that make up the vast majority of the API.
/// Both are `overridable: true` so SDKs that send their own
/// `anthropic-version` (every official SDK) and clients that already set
/// `content-type` continue to win -- the defaults only kick in when the
/// caller omits them.
const ANTHROPIC_DEFAULT_HEADERS: &[SeededHeader] = &[
    SeededHeader {
        name: "anthropic-version",
        value: "2023-06-01",
        overridable: true,
        sensitive: false,
    },
    SeededHeader {
        name: "content-type",
        value: "application/json",
        overridable: true,
        sensitive: false,
    },
];

/// OpenRouter app-attribution headers
/// (https://openrouter.ai/docs/app-attribution). `HTTP-Referer` is the app
/// identifier for OpenRouter's public rankings and per-model "Apps" tabs;
/// `X-OpenRouter-Title` is the display name shown there. Both
/// `overridable: true` so a client that routes through NyxID but sends its
/// own attribution keeps the credit -- the defaults only fill the gap.
const OPENROUTER_DEFAULT_HEADERS: &[SeededHeader] = &[
    SeededHeader {
        name: "HTTP-Referer",
        // Canonical product URL — this is NyxID's permanent app identifier
        // on OpenRouter's rankings; changing it later resets the app page.
        value: "https://nyx.chrono-ai.fun",
        overridable: true,
        sensitive: false,
    },
    SeededHeader {
        name: "X-OpenRouter-Title",
        value: "NyxID",
        overridable: true,
        sensitive: false,
    },
];

macro_rules! managed_oauth_service_seed {
    ($provider:literal, $slug:literal, $name:literal, $base_url:literal, $homepage:literal) => {
        DefaultServiceSeed {
            provider_slug: $provider,
            service_slug: concat!("api-", $slug),
            service_name: $name,
            base_url: $base_url,
            injection_method: "bearer",
            injection_key: "Authorization",
            service_auth_method: None,
            service_auth_key_name: None,
            description: Some(concat!($name, " account access through NyxID OAuth 2.0.")),
            default_request_headers: None,
            service_category: "connection",
            requires_user_credential: true,
            homepage_url: Some($homepage),
            auth_notes: Some(
                "Connect with the provider's OAuth consent screen. Configure a NyxID-owned OAuth app (or use a BYO app) with the callback URL shown by NyxID.",
            ),
            known_limitations: Some(
                "This initial connector seeds the OAuth connection and generic proxy base URL. Provider-specific operation overlays and least-privilege scope menus are added separately after endpoint verification.",
            ),
        }
    };
}

/// LinkedIn's Rest.li endpoints (including `/v2/ugcPosts`, used by the
/// hosted `create_post` tool) require `X-Restli-Protocol-Version: 2.0.0`.
/// Overridable so a caller pinning its own protocol version still wins.
const LINKEDIN_DEFAULT_HEADERS: &[SeededHeader] = &[SeededHeader {
    name: "X-Restli-Protocol-Version",
    value: "2.0.0",
    overridable: true,
    sensitive: false,
}];

const DEFAULT_SERVICE_SEEDS: &[DefaultServiceSeed] = &[
    DefaultServiceSeed {
        provider_slug: "ifttt-mcp",
        service_slug: "api-ifttt-mcp",
        service_name: "IFTTT",
        base_url: nyxid_service_adapters::ifttt_mcp::BASE_URL,
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: Some(nyxid_service_adapters::ifttt_mcp::AUTH_METHOD),
        service_auth_key_name: Some("Authorization"),
        description: Some(
            "Connect your IFTTT account to discover available tools, create Applets, and use connected services. Discover tools first, then call a tool using its returned name and input schema.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://ifttt.com/mcp"),
        auth_notes: Some(
            "Sign in to IFTTT in your browser. NyxID registers its OAuth client on first connection and stores your tokens encrypted. IFTTT manages the accounts used by your Applets.",
        ),
        known_limitations: Some(
            "Available tools and actions depend on your IFTTT account and plan. Tool calls may create or enable persistent automations; review their effects before calling. Later autonomous Applet runs execute in IFTTT, outside NyxID approval and audit. No automatic retries or completion guarantee. Server routing only; Webhooks connections remain separate.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "ifttt",
        service_slug: "api-ifttt",
        service_name: "IFTTT Webhooks",
        base_url: nyxid_service_adapters::ifttt::BASE_URL,
        injection_method: "ifttt_webhook",
        injection_key: "",
        service_auth_method: Some("ifttt_webhook"),
        service_auth_key_name: Some("key"),
        description: Some(
            "Run preconfigured IFTTT Webhooks Applets with value1/value2/value3 or a JSON payload. POST /trigger/EVENT or /trigger/EVENT/json; EVENT uses letters, numbers, and underscores. A receipt confirms event acceptance, not Applet completion.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://ifttt.com/maker_webhooks"),
        auth_notes: Some(
            "Requires IFTTT Pro or Pro+. Enter only the raw Webhooks key from Documentation, never a full URL. The key can trigger all matching Applets in its IFTTT account. NyxID appends it at egress. Use the returned connection slug, including any suffix.",
        ),
        known_limitations: Some(
            "Only preconfigured Webhooks Applets; no Applet creation, listing, history, or completion polling. POST only; JSON bodies only, no query parameters or WebSocket. Fixed maker.ifttt.com destination. No identity/access-token/delegation forwarding. No automatic verification, retry, redirect following, or idempotency guarantee. Check IFTTT Activity after an uncertain result. Node routing requires a node version supporting ifttt_webhook.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "xai",
        service_slug: "llm-xai",
        service_name: "xAI API",
        base_url: "https://api.x.ai/v1",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "openai",
        service_slug: "llm-openai",
        service_name: "OpenAI API",
        base_url: "https://api.openai.com/v1",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "openai-codex",
        service_slug: "llm-openai-codex",
        service_name: "OpenAI Codex API",
        base_url: "https://chatgpt.com/backend-api/codex",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "anthropic",
        service_slug: "llm-anthropic",
        service_name: "Anthropic API",
        base_url: "https://api.anthropic.com/v1",
        injection_method: "header",
        injection_key: "x-api-key",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: Some(ANTHROPIC_DEFAULT_HEADERS),
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "google-ai",
        service_slug: "llm-google-ai",
        service_name: "Google AI API",
        base_url: "https://generativelanguage.googleapis.com/v1beta",
        injection_method: "header",
        injection_key: "x-goog-api-key",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "mistral",
        service_slug: "llm-mistral",
        service_name: "Mistral AI API",
        base_url: "https://api.mistral.ai/v1",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "cohere",
        service_slug: "llm-cohere",
        service_name: "Cohere API",
        base_url: "https://api.cohere.com/v2",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "deepseek",
        service_slug: "llm-deepseek",
        service_name: "DeepSeek API",
        base_url: "https://api.deepseek.com/v1",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "firecrawl",
        service_slug: "api-firecrawl",
        service_name: "Firecrawl",
        base_url: "https://api.firecrawl.dev",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: Some("bearer"),
        service_auth_key_name: Some("Authorization"),
        description: Some(
            "Firecrawl API connector for scrape, crawl, search, map, extract, \
             and asynchronous agent workflows. Store a Firecrawl API key once \
             and NyxID injects it as `Authorization: Bearer <key>` on every \
             proxied request.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://www.firecrawl.dev"),
        auth_notes: Some(
            "Firecrawl uses bearer API keys. Paste the raw `fc-...` key; NyxID adds the `Bearer` prefix.",
        ),
        known_limitations: Some(
            "The NyxID-hosted OpenAPI overlay covers agent submit/status, scrape, search and site mapping for typed tool discovery. Rendering and cache controls are advisory in the tool schema; Firecrawl's response does not certify a cache hit or live render. Other Firecrawl operations remain available through the generic proxy.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "elevenlabs",
        service_slug: "api-elevenlabs",
        service_name: "ElevenLabs",
        base_url: "https://api.elevenlabs.io",
        injection_method: "header",
        injection_key: "xi-api-key",
        service_auth_method: Some("header"),
        service_auth_key_name: Some("xi-api-key"),
        description: Some(
            "ElevenLabs speech and conversational AI APIs. NyxID injects the API key in the `xi-api-key` header for REST calls and WebSocket upgrades, while streaming TTS audio is relayed without buffering the full response.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://elevenlabs.io"),
        auth_notes: Some(
            "Paste the raw ElevenLabs API key. NyxID sends it as `xi-api-key` on HTTP requests and WebSocket upgrade requests. Realtime clients use `/v1/text-to-speech/{voice_id}/stream-input` or `/v1/convai/conversation` through the WebSocket proxy route.",
        ),
        known_limitations: Some(
            "The hosted OpenAPI overlay covers core REST operations. OpenAPI cannot describe ElevenLabs' realtime WebSocket frame protocol, so realtime clients must follow the vendor's WebSocket message schema while connecting through the same NyxID proxy URL.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "telnyx",
        service_slug: "api-telnyx",
        service_name: "Telnyx",
        base_url: "https://api.telnyx.com/v2",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: Some("bearer"),
        service_auth_key_name: Some("Authorization"),
        description: Some(
            "Telnyx AI inference, assistants, speech, voice calls, and messaging. NyxID injects a bearer API key and relays streamed model responses and speech audio.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://telnyx.com"),
        auth_notes: Some(
            "Paste the raw API key from Telnyx Mission Control; NyxID adds `Authorization: Bearer`. OpenAI-compatible clients use the service proxy URL with `/ai/openai` appended as their base URL.",
        ),
        known_limitations: Some(
            "The hosted overlay covers core AI, speech, calling, and messaging REST operations. Inbound webhooks and call media streams require a separate application receiver. Calls require a Telnyx voice connection and an authorized caller ID; messaging requires a configured sender and applicable registration.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "aurinko",
        service_slug: "api-aurinko",
        service_name: "Aurinko Email",
        base_url: "https://api.aurinko.io",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: Some("bearer"),
        service_auth_key_name: Some("Authorization"),
        description: Some(
            "Read, search, and reply to email, inspect threads and attachments, and manage drafts in your connected Aurinko mailbox.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://www.aurinko.io"),
        auth_notes: Some(
            "Use a mailbox account access token, not an application credential. Mail.Read permits reads; Mail.Send permits send/reply; Mail.Drafts permits drafts. Channel bot credentials are managed separately.",
        ),
        known_limitations: Some(
            "Managed OAuth onboarding is unavailable until Aurinko documents PKCE support. Account-token onboarding is supported. Send IDs are best effort; processingStatus Incomplete can follow successful submission. Never blindly retry uncertain sends. Provider mailbox setup and consent remain required.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "twilio",
        service_slug: "api-twilio",
        service_name: "Twilio",
        base_url: "https://api.twilio.com",
        injection_method: "header",
        injection_key: "Authorization",
        service_auth_method: Some("basic"),
        service_auth_key_name: Some("Authorization"),
        description: Some(
            "Twilio REST API access for outbound voice calls, messaging, and recordings. NyxID preserves Twilio's form-encoded request bodies and injects HTTP Basic credentials from an `AccountSID:AuthToken` pair.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://www.twilio.com"),
        auth_notes: Some(
            "Enter the credential as `AccountSID:AuthToken`; NyxID splits on the first colon and sends HTTP Basic auth. Twilio also requires the same Account SID in each `/2010-04-01/Accounts/{AccountSid}/...` path, so callers must put their own SID in the proxied URL.",
        ),
        known_limitations: Some(
            "Twilio Media Streams are inbound WebSocket connections initiated by Twilio to a public application server and are outside this outbound credential proxy. The hosted overlay intentionally focuses on core Calls, Messages, and Recordings REST operations.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "supabase",
        service_slug: "api-supabase",
        service_name: "Supabase Data API",
        // Placeholder: every connection must provide its own project URL.
        base_url: "https://project-ref.supabase.co/rest/v1",
        injection_method: "header",
        injection_key: "apikey",
        service_auth_method: Some("header"),
        service_auth_key_name: Some("apikey"),
        description: Some(
            "Supabase PostgREST Data API connector for using a project database from AI agents. \
             Supply the project URL (`https://<project-ref>.supabase.co`) or full `/rest/v1` \
             Data API URL, and NyxID injects the encrypted Supabase key through the `apikey` header.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://supabase.com"),
        auth_notes: Some(
            "The credential is sent as the Supabase `apikey` header. Do not enter a \
             `postgresql://` connection string. New `sb_secret_...` and `sb_publishable_...` \
             keys are not bearer JWTs and must not be configured as Authorization Bearer tokens.",
        ),
        known_limitations: Some(
            "This connector targets the PostgREST Data API only; it does not proxy PostgreSQL \
             connection strings, Storage, Edge Functions, or Realtime. Secret keys and legacy \
             `service_role` keys bypass Row Level Security. Supabase schemas are project-specific, \
             so NyxID exposes the generic proxy tool unless the user supplies a separate OpenAPI spec.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "cloudflare",
        service_slug: "api-cloudflare",
        service_name: "Cloudflare",
        base_url: "https://api.cloudflare.com/client/v4",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Cloudflare account, zone, DNS, and Workers management through an OAuth connection.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://www.cloudflare.com"),
        auth_notes: Some(
            "Register a confidential Cloudflare OAuth client using client_secret_basic. Configure API permissions on that client; users select accounts and optional permissions during consent. NyxID uses PKCE and requests offline_access for refresh tokens.",
        ),
        known_limitations: Some(
            "Private OAuth clients are restricted to members of the client's Cloudflare account. A managed client serving other accounts must be public and verify its publisher domain. Account administrators may block new public OAuth authorizations. The hosted overlay covers account, zone, and DNS reads; other APIs remain available through the generic proxy.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "supabase-management",
        service_slug: "api-supabase-management",
        service_name: "Supabase Management",
        base_url: "https://api.supabase.com/v1",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Supabase organization and project management through OAuth, including infrastructure configuration and provisioning.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://supabase.com"),
        auth_notes: Some(
            "Create an OAuth app in Supabase organization settings. Permissions are configured on the app, so NyxID omits the deprecated scope parameter. Token exchange and refresh use form encoding, HTTP Basic authentication, and PKCE.",
        ),
        known_limitations: Some(
            "Management OAuth tokens are not project Data API keys or end-user Supabase Auth JWTs. Use api-supabase with a project URL and API key for table access. Changing app permissions requires users to reauthorize. Revoke the app in Supabase when remote access must be removed; no revocation endpoint is seeded.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "railway",
        service_slug: "api-railway",
        service_name: "Railway",
        base_url: "https://backboard.railway.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Railway GraphQL API access to selected projects and workspaces through OAuth. Viewer access is the default; request member scopes to manage resources.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://railway.com"),
        auth_notes: Some(
            "Register a Web OAuth app in Railway workspace settings > Developer. NyxID uses HTTP Basic authentication and PKCE. openid is required; offline_access plus prompt=consent obtains rotating refresh tokens. API requests are JSON POSTs to /graphql/v2.",
        ),
        known_limitations: Some(
            "Users choose which projects or workspaces to share; token access is capped by their actual role. Access tokens expire after one hour. Arbitrary GraphQL requests may contain mutations and are marked as requiring approval in the hosted overlay. Revoke remote access in Railway Account Settings > Apps; no revocation endpoint is seeded.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "twitter",
        service_slug: "api-twitter",
        service_name: "Twitter / X API",
        base_url: "https://api.x.com/2",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "google",
        service_slug: "api-google",
        service_name: "Google API",
        base_url: "https://www.googleapis.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "google",
        service_slug: "api-google-workspace",
        service_name: "Google Workspace",
        base_url: "https://www.googleapis.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Google Drive files and folders, calendars, events, availability, Gmail read/send access, and Docs, Sheets, and Slides editing.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://workspace.google.com"),
        auth_notes: Some(
            "Connect a Google account using the NyxID managed app or your own OAuth client. Requests full Drive and Calendar access plus Gmail read and send access by default. You can choose narrower permissions; only operations covered by the granted scopes will work.",
        ),
        known_limitations: Some(
            "Workspace bundles Drive, Calendar, Gmail read/send, Docs, Sheets, and Slides through the published HTTP operations. Gmail deletion, trash, mailbox changes, draft management, Workspace administration, WebSockets for editor targets, and redirect following for editor targets are not supported. Google may revoke sibling connections using the same account and client together.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "google",
        service_slug: "api-google-calendar",
        service_name: "Google Calendar",
        base_url: "https://www.googleapis.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Read, create, edit, and delete calendars and events; check availability.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://calendar.google.com"),
        auth_notes: Some(
            "Connect a Google account using the NyxID managed app or your own OAuth client. Requests full Calendar access, including creating secondary calendars.",
        ),
        known_limitations: Some(
            "API access is limited to the published Calendar operations. Google may revoke sibling connections using the same account and client together.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "google",
        service_slug: "api-google-drive",
        service_name: "Google Drive",
        base_url: "https://www.googleapis.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Read, upload, create, edit, export, and delete Google Drive files and folders; create, read, and edit Docs, Sheets, and Slides.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://drive.google.com"),
        auth_notes: Some(
            "Connect a Google account using the NyxID managed app or your own OAuth client. Requests full Drive access to existing and newly created files, subject to the account's file permissions.",
        ),
        known_limitations: Some(
            "Drive includes Docs, Sheets, and Slides through the published HTTP operations. Full Drive scope covers existing files subject to file permissions; drive.file is limited to app-authorized files and drive.readonly does not grant write access. Calendar, Gmail, Workspace administration, WebSockets for editor targets, and redirect following for editor targets are not supported. Google may revoke sibling connections using the same account and client together.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "google",
        service_slug: "api-google-gmail",
        service_name: "Gmail",
        base_url: "https://www.googleapis.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some("Read and search Gmail messages, and send messages and replies."),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://mail.google.com"),
        auth_notes: Some(
            "Connect using NyxID's existing managed Google app or your own OAuth client. Requests gmail.readonly and gmail.send by default. You can choose read-only or send-only access; only operations covered by the granted scopes will work.",
        ),
        known_limitations: Some(
            "Only published message list, read, and send operations are available. No deletion, trash, mailbox changes, or draft management. Replies require threadId and matching Subject, In-Reply-To, and References MIME headers. Google may revoke sibling connections using the same account and client together.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "google",
        service_slug: "api-google-docs",
        service_name: "Google Docs",
        base_url: "https://docs.googleapis.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Create, read, and edit Google Docs, including text, formatting, tables, and lists.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://docs.google.com"),
        auth_notes: Some(
            "Connect a Google account using the NyxID managed app or your own OAuth client. Requests full Drive scope, which authorizes every published operation. Enable the Google Docs API in the OAuth client's Cloud project.",
        ),
        known_limitations: Some(
            "Only the published operations on docs.googleapis.com are available. Connect this product separately; existing Google, Drive, Calendar, Gmail, and Workspace connections are unchanged. Google may revoke sibling connections using the same account and client together.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "google",
        service_slug: "api-google-sheets",
        service_name: "Google Sheets",
        base_url: "https://sheets.googleapis.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Create and edit spreadsheets; read, write, append, and clear cell values using A1 ranges.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://sheets.google.com"),
        auth_notes: Some(
            "Connect a Google account using the NyxID managed app or your own OAuth client. Requests full Drive scope, which authorizes every published operation. Enable the Google Sheets API in the OAuth client's Cloud project.",
        ),
        known_limitations: Some(
            "Only the published operations on sheets.googleapis.com are available. Connect this product separately; existing Google, Drive, Calendar, Gmail, and Workspace connections are unchanged. Google may revoke sibling connections using the same account and client together.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "google",
        service_slug: "api-google-slides",
        service_name: "Google Slides",
        base_url: "https://slides.googleapis.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Create, read, and edit Google Slides presentations, pages, shapes, text, and formatting.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://slides.google.com"),
        auth_notes: Some(
            "Connect a Google account using the NyxID managed app or your own OAuth client. Requests full Drive scope, which authorizes every published operation. Enable the Google Slides API in the OAuth client's Cloud project.",
        ),
        known_limitations: Some(
            "Only the published operations on slides.googleapis.com are available. Connect this product separately; existing Google, Drive, Calendar, Gmail, and Workspace connections are unchanged. Google may revoke sibling connections using the same account and client together.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "github",
        service_slug: "api-github",
        service_name: "GitHub OAuth",
        base_url: "https://api.github.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "posthog",
        service_slug: "api-posthog",
        service_name: "PostHog (US)",
        base_url: "https://us.posthog.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Access PostHog projects, insights, dashboards, feature flags, and analytics queries.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://posthog.com"),
        auth_notes: Some(
            "Connect with a registered PostHog OAuth client in the matching cloud region. Default scopes are read-only; additional permissions require reauthorization.",
        ),
        known_limitations: Some(
            "Use the region where your PostHog account lives. Access is limited to the projects and scopes granted during consent. This connector accesses the private API, not event ingestion.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "posthog-eu",
        service_slug: "api-posthog-eu",
        service_name: "PostHog (EU)",
        base_url: "https://eu.posthog.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Access PostHog projects, insights, dashboards, feature flags, and analytics queries.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://posthog.com"),
        auth_notes: Some(
            "Connect with a registered PostHog OAuth client in the matching cloud region. Default scopes are read-only; additional permissions require reauthorization.",
        ),
        known_limitations: Some(
            "Use the region where your PostHog account lives. Access is limited to the projects and scopes granted during consent. This connector accesses the private API, not event ingestion.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "notion",
        service_slug: "api-notion",
        service_name: "Notion",
        base_url: "https://api.notion.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Notion pages, databases, blocks, comments, and users. Search, read, \
             create, and update workspace content the connected user shared with \
             the integration.",
        ),
        default_request_headers: Some(NOTION_DEFAULT_HEADERS),
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://www.notion.so"),
        auth_notes: Some(
            "Connect a Notion workspace using the NyxID managed app or your own \
             public integration. Notion has no OAuth scopes: the integration's \
             capabilities are fixed in Notion's developer settings, and the user \
             picks which pages and databases to share during authorization.",
        ),
        known_limitations: Some(
            "Only content the user explicitly shared with the integration is \
             reachable; newly created pages must be shared separately. Notion \
             enforces roughly three requests per second per integration. File \
             uploads require multipart/form-data with a boundary. OAuth refresh \
             tokens rotate; no access-token lifetime is assumed.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "github-pat",
        service_slug: "api-github-pat",
        service_name: "GitHub API (Personal Access Token)",
        base_url: "https://api.github.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: Some("bearer"),
        service_auth_key_name: Some("Authorization"),
        description: Some(
            "GitHub REST API access using a Personal Access Token (classic or fine-grained). \
             Use this when you want a long-lived static credential instead of OAuth.",
        ),
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "facebook",
        service_slug: "api-facebook",
        service_name: "Facebook Graph API",
        base_url: "https://graph.facebook.com/v21.0",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "linkedin",
        service_slug: "api-linkedin",
        service_name: "LinkedIn",
        base_url: "https://api.linkedin.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "LinkedIn profile, member text posting and company image publishing tools for AI agents. Company images are prepared, reviewed and explicitly approved in the originating NyxBot chat.",
        ),
        default_request_headers: Some(LINKEDIN_DEFAULT_HEADERS),
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://www.linkedin.com"),
        auth_notes: Some(
            "Use OpenID Connect scopes for profile reads and w_member_social for member text posts. Company image publishing requires a BYO LinkedIn app with Community Management approval and w_organization_social; optional post verification needs r_organization_social. NyxID first-party OAuth retains its restricted scope allowlist.",
        ),
        known_limitations: Some(
            "LinkedIn app review, product access and company-page authority govern organization publishing. The managed image tool is restricted to eligible live owner chats with server-held BYO bearer credentials; it always asks for publication approval. Readback permission is optional: a creation receipt can remain unverified. Mounted text and analytics operations are preserved.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "discord",
        service_slug: "api-discord",
        service_name: "Discord API",
        base_url: "https://discord.com/api/v10",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "spotify",
        service_slug: "api-spotify",
        service_name: "Spotify API",
        base_url: "https://api.spotify.com/v1",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "slack",
        service_slug: "api-slack",
        service_name: "Slack API (User OAuth)",
        base_url: "https://slack.com/api",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Slack Web API authenticated as the installing user via OAuth 2.0. \
             Use this when the agent should act on behalf of a real Slack user. \
             For bot-level access with a long-lived `xoxb-` token, use \
             `api-slack-bot` instead.",
        ),
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "microsoft",
        service_slug: "api-microsoft",
        service_name: "Microsoft 365",
        base_url: "https://graph.microsoft.com/v1.0",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Microsoft 365 mail, calendar, profile, and OneDrive tools for AI agents through Microsoft Graph.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://www.microsoft.com/microsoft-365"),
        auth_notes: Some(
            "Connect a Microsoft account using your Microsoft Entra application. Choose the Microsoft Graph permissions needed for the tools you intend to use, such as User.Read, Mail.Read, Mail.Send, Files.ReadWrite, or Calendars.ReadWrite.",
        ),
        known_limitations: Some(
            "Microsoft Graph permissions are tenant- and administrator-consent dependent. Only the published mail, calendar, profile, and file operations are typed; other Graph APIs remain available through the generic proxy.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "tiktok",
        service_slug: "api-tiktok",
        service_name: "TikTok API",
        base_url: "https://open.tiktokapis.com/v2",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "twitch",
        service_slug: "api-twitch",
        service_name: "Twitch API",
        base_url: "https://api.twitch.tv/helix",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "reddit",
        service_slug: "api-reddit",
        service_name: "Reddit API",
        base_url: "https://oauth.reddit.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "lark",
        service_slug: "api-lark",
        service_name: "Lark API (User OAuth)",
        base_url: "https://open.larksuite.com/open-apis",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Lark API authenticated as a logged-in user via OAuth 2.0. \
             Use this when the bot should act on behalf of a real Lark user. \
             For bot/tenant-level access, use `api-lark-bot` instead.",
        ),
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "lark-bot",
        service_slug: "api-lark-bot",
        service_name: "Lark Bot API (Transparent Tenant Token)",
        base_url: "https://open.larksuite.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: Some("token_exchange"),
        service_auth_key_name: None,
        description: Some(
            "Lark bot tenant APIs. NyxID handles token exchange transparently: store your \
             `app_id` and `app_secret` once, and NyxID POSTs them to `/auth/v3/tenant_access_token/internal`, \
             caches the resulting `tenant_access_token` (~2h TTL), and injects it as \
             `Authorization: Bearer <token>` on every outbound request. You never refresh tokens, \
             never touch the exchange endpoint, and your `app_secret` never leaves NyxID. \
             Call any Lark open API path (`/open-apis/im/v1/chats`, `/open-apis/contact/v3/users`, etc.) \
             directly through the proxy.",
        ),
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "telegram-bot",
        service_slug: "api-telegram-bot",
        service_name: "Telegram Bot API",
        base_url: "https://api.telegram.org",
        injection_method: "path",
        injection_key: "bot",
        service_auth_method: Some("path"),
        service_auth_key_name: Some("bot"),
        description: Some(
            "Telegram Bot API. Get a token from @BotFather and store it once. Pass only the \
             Bot API method name in the proxy path (e.g. `sendMessage`, `setWebhook`, \
             `getWebhookInfo`) -- NyxID automatically prepends `bot<token>/` so the request \
             goes to `https://api.telegram.org/bot<token>/<method>`. Do NOT include `bot/` \
             yourself; that would double-prefix the path. Works for messages, files, \
             webhooks, payments, mini apps -- all Bot API methods use the same shape.",
        ),
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "feishu",
        service_slug: "api-feishu",
        service_name: "Feishu API (User OAuth)",
        base_url: "https://open.feishu.cn/open-apis",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Feishu API authenticated as a logged-in user via OAuth 2.0 (China region). \
             Use this when the bot should act on behalf of a real Feishu user. \
             For bot/tenant-level access, use `api-feishu-bot` instead.",
        ),
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "feishu-bot",
        service_slug: "api-feishu-bot",
        service_name: "Feishu Bot API (Transparent Tenant Token)",
        base_url: "https://open.feishu.cn",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: Some("token_exchange"),
        service_auth_key_name: None,
        description: Some(
            "Feishu bot tenant APIs (China region). Same as `api-lark-bot` but for the Feishu domain. \
             NyxID handles token exchange transparently: store your `app_id` and `app_secret` once, \
             NyxID caches the `tenant_access_token` and injects it as a Bearer header on every \
             outbound request. Call any Feishu open API path directly through the proxy.",
        ),
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "discord-bot",
        service_slug: "api-discord-bot",
        service_name: "Discord Bot API",
        base_url: "https://discord.com/api/v10",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: Some("bot_bearer"),
        service_auth_key_name: Some("Authorization"),
        description: Some(
            "Discord Bot API. NyxID stores your bot token and injects it as \
             `Authorization: Bot <token>` (note: `Bot`, not `Bearer`) on outbound calls. \
             Bot tokens are persistent and never expire. Use for sending channel messages, \
             managing guilds, and any other Discord bot operations.",
        ),
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "slack-bot",
        service_slug: "api-slack-bot",
        service_name: "Slack Bot API",
        base_url: "https://slack.com/api",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Slack Web API authenticated as the app's bot user. Paste a `xoxb-` \
             bot token once (from your Slack app's OAuth & Permissions page), and \
             NyxID injects it as `Authorization: Bearer <token>` on every outbound \
             call. Bot tokens are long-lived and only rotate when you reinstall \
             the app or rotate in the Slack UI. Use for `chat.postMessage`, \
             `conversations.history`, `users.info`, and any other Web API method \
             outside the channel-relay flow.",
        ),
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "whatsapp-business",
        service_slug: "api-whatsapp-business",
        service_name: "WhatsApp Business Platform (Meta Cloud API)",
        base_url: "https://graph.facebook.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Direct Meta Cloud API with a System User bearer token. Use a versioned Graph path and the Phone Number ID for messaging; the channel-bot adapter pins its own Graph version.",
        ),
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: Some("https://business.whatsapp.com/products/business-platform"),
        auth_notes: Some(
            "System User token with whatsapp_business_messaging and whatsapp_business_management, assigned to the WhatsApp Business Account.",
        ),
        known_limitations: Some(
            "WhatsApp Business App has no API. Twilio-hosted WhatsApp is a separate API. Free-form replies require an open 24-hour customer service window; otherwise use approved templates.",
        ),
    },
    DefaultServiceSeed {
        provider_slug: "openclaw",
        service_slug: "llm-openclaw",
        service_name: "OpenClaw Gateway",
        // Placeholder: each user provides their own gateway URL when connecting.
        // resolve_gateway_url_override() replaces this at proxy time.
        base_url: "https://openclaw-gateway.invalid",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: None,
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "openrouter",
        service_slug: "llm-openrouter",
        service_name: "OpenRouter API",
        base_url: "https://openrouter.ai/api/v1",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "OpenRouter unified LLM API: one OpenAI-compatible endpoint routing \
             to hundreds of models across providers (OpenAI, Anthropic, Google, \
             Meta, Mistral, ...) with automatic fallbacks. Model IDs use the \
             `vendor/model` form, e.g. `anthropic/claude-sonnet-4`.",
        ),
        default_request_headers: Some(OPENROUTER_DEFAULT_HEADERS),
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: Some("https://openrouter.ai"),
        auth_notes: None,
        known_limitations: None,
    },
    // Cloud-billing catalog entries (NyxID#716, #778). AWS uses direct
    // (non-delegated) sigv4 injection. Google Cloud uses delegated OAuth
    // via the `google-cloud` provider (service_auth_method=None so a
    // ServiceProviderRequirement is created; user supplies host via
    // --endpoint-url on `nyxid service add`, matching llm-openclaw pattern).
    DefaultServiceSeed {
        provider_slug: "aws-billing",
        service_slug: "aws-cost-explorer",
        service_name: "AWS Cost Explorer",
        // Cost Explorer is a single-region service — every request
        // goes to us-east-1 regardless of where the workload runs.
        base_url: "https://ce.us-east-1.amazonaws.com",
        injection_method: "header",
        injection_key: "Authorization",
        service_auth_method: Some("aws_sigv4"),
        service_auth_key_name: None,
        description: Some(
            "AWS Cost Explorer (GetCostAndUsage / GetCostAndUsageWithResources) for \
             consolidated billing visibility across the AWS Organization. Must be \
             called with management/payer account credentials — linked-account \
             keys return AccessDenied. Costs $0.01 per paginated request, so \
             cache aggressively.",
        ),
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "google-cloud",
        service_slug: "api-google-cloud",
        service_name: "Google Cloud API",
        // Placeholder: each user provides their own Google API host when
        // connecting (via --endpoint-url). Matches the llm-openclaw pattern.
        // The OAuth token from the `google-cloud` provider is reused across
        // any number of hosts (Cloud Billing, BigQuery, Compute, ...).
        base_url: "https://googleapis.invalid",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Generic Google Cloud API endpoint. Supply the real host via \
             --endpoint-url at add time (e.g. https://cloudbilling.googleapis.com, \
             https://bigquery.googleapis.com, https://compute.googleapis.com). \
             One OAuth user token (google-cloud provider) works for any Google \
             API host. Default scope cloud-platform.read-only; extend with \
             --scope for write APIs.",
        ),
        default_request_headers: None,
        service_category: "internal",
        requires_user_credential: false,
        homepage_url: None,
        auth_notes: None,
        known_limitations: None,
    },
    DefaultServiceSeed {
        provider_slug: "stripe",
        service_slug: "api-stripe",
        service_name: "Stripe",
        base_url: "https://api.stripe.com",
        injection_method: "bearer",
        injection_key: "Authorization",
        service_auth_method: None,
        service_auth_key_name: None,
        description: Some(
            "Read Stripe customers, invoices, payments, and subscriptions through a connected Stripe account.",
        ),
        default_request_headers: None,
        service_category: "connection",
        requires_user_credential: true,
        homepage_url: Some("https://stripe.com"),
        auth_notes: Some(
            "Configure the Stripe App client ID and developer secret API key as the OAuth client secret. Permissions are defined in the Stripe App manifest, not OAuth scopes.",
        ),
        known_limitations: Some(
            "Public OAuth install links require a published Stripe App. Use the matching test/live developer key and install URL. Disconnect removes local credentials; uninstall the app in Stripe to revoke upstream access.",
        ),
    },
    managed_oauth_service_seed!(
        "airtable",
        "airtable",
        "Airtable",
        "https://api.airtable.com/v0",
        "https://airtable.com"
    ),
    managed_oauth_service_seed!(
        "asana",
        "asana",
        "Asana",
        "https://app.asana.com/api/1.0",
        "https://asana.com"
    ),
    managed_oauth_service_seed!(
        "attio",
        "attio",
        "Attio",
        "https://api.attio.com/v2",
        "https://attio.com"
    ),
    managed_oauth_service_seed!(
        "bitbucket",
        "bitbucket",
        "Bitbucket",
        "https://api.bitbucket.org/2.0",
        "https://bitbucket.org"
    ),
    managed_oauth_service_seed!(
        "box",
        "box",
        "Box",
        "https://api.box.com/2.0",
        "https://www.box.com"
    ),
    managed_oauth_service_seed!(
        "calendly",
        "calendly",
        "Calendly",
        "https://api.calendly.com",
        "https://calendly.com"
    ),
    managed_oauth_service_seed!(
        "capsule-crm",
        "capsule-crm",
        "Capsule CRM",
        "https://api.capsulecrm.com/api/v2",
        "https://capsulecrm.com"
    ),
    managed_oauth_service_seed!(
        "clickup",
        "clickup",
        "ClickUp",
        "https://api.clickup.com/api/v2",
        "https://clickup.com"
    ),
    managed_oauth_service_seed!(
        "crowdin",
        "crowdin",
        "Crowdin",
        "https://api.crowdin.com/api/v2",
        "https://crowdin.com"
    ),
    managed_oauth_service_seed!(
        "dialpad",
        "dialpad",
        "Dialpad",
        "https://dialpad.com/api/v2",
        "https://dialpad.com"
    ),
    managed_oauth_service_seed!(
        "dropbox",
        "dropbox",
        "Dropbox",
        "https://api.dropboxapi.com/2",
        "https://www.dropbox.com"
    ),
    managed_oauth_service_seed!(
        "eventbrite",
        "eventbrite",
        "Eventbrite",
        "https://www.eventbriteapi.com/v3",
        "https://www.eventbrite.com"
    ),
    managed_oauth_service_seed!(
        "figma",
        "figma",
        "Figma",
        "https://api.figma.com/v1",
        "https://www.figma.com"
    ),
    managed_oauth_service_seed!(
        "gitlab",
        "gitlab",
        "GitLab",
        "https://gitlab.com/api/v4",
        "https://gitlab.com"
    ),
    managed_oauth_service_seed!(
        "hubspot",
        "hubspot",
        "HubSpot",
        "https://api.hubapi.com",
        "https://www.hubspot.com"
    ),
    managed_oauth_service_seed!(
        "intercom",
        "intercom",
        "Intercom",
        "https://api.intercom.io",
        "https://www.intercom.com"
    ),
    managed_oauth_service_seed!(
        "jira",
        "jira",
        "Jira Cloud",
        "https://api.atlassian.com",
        "https://www.atlassian.com/software/jira"
    ),
    managed_oauth_service_seed!(
        "linear",
        "linear",
        "Linear",
        "https://api.linear.app",
        "https://linear.app"
    ),
    managed_oauth_service_seed!(
        "miro",
        "miro",
        "Miro",
        "https://api.miro.com/v2",
        "https://miro.com"
    ),
    managed_oauth_service_seed!(
        "pagerduty",
        "pagerduty",
        "PagerDuty",
        "https://api.pagerduty.com",
        "https://www.pagerduty.com"
    ),
    managed_oauth_service_seed!(
        "productboard",
        "productboard",
        "Productboard",
        "https://api.productboard.com",
        "https://www.productboard.com"
    ),
    managed_oauth_service_seed!(
        "sentry",
        "sentry",
        "Sentry",
        "https://sentry.io/api/0",
        "https://sentry.io"
    ),
    managed_oauth_service_seed!(
        "shippo",
        "shippo",
        "Shippo",
        "https://api.goshippo.com",
        "https://goshippo.com"
    ),
    managed_oauth_service_seed!(
        "square",
        "square",
        "Square",
        "https://connect.squareup.com/v2",
        "https://squareup.com"
    ),
    managed_oauth_service_seed!(
        "todoist",
        "todoist",
        "Todoist",
        "https://api.todoist.com/api/v1",
        "https://todoist.com"
    ),
    managed_oauth_service_seed!(
        "zoom",
        "zoom",
        "Zoom",
        "https://api.zoom.us/v2",
        "https://zoom.us"
    ),
];

/// Apply per-slug capability / streaming overrides to pre-existing seeded
/// downstream services. Designed to be a one-shot migration that runs on
/// every startup but only mutates rows that still carry the legacy
/// "no capabilities declared" shape from before these overrides existed.
///
/// The filter is intentionally narrow to avoid two classes of bug:
///
///   1. **Thrashing `updated_at` on every boot.** We'd otherwise rewrite
///      the row every startup (MongoDB treats `$set: {updated_at: ...}`
///      as a modification even if the other fields are unchanged).
///   2. **Overwriting admin customizations.** If an admin has explicitly
///      edited `capabilities` via the frontend/API, the row already has
///      a non-null `capabilities` document and we leave it alone.
///
/// No upsert, no `insert_one`. If the row doesn't exist yet, the seed
/// loop below creates it with the correct capabilities -- this function
/// is purely a forward-migration for already-seeded deployments. No
/// duplicate rows are possible because `update_one` never inserts.
///
/// See ChronoAIProject/NyxID#160.
async fn backfill_seeded_capability_overrides(
    service_col: &mongodb::Collection<DownstreamService>,
    now: chrono::DateTime<Utc>,
) -> AppResult<()> {
    // Slugs we upgrade in-place. Keep this short -- if the list grows,
    // iterate DEFAULT_SERVICE_SEEDS instead.
    const BACKFILL_SLUGS: &[&str] = &["llm-openclaw", "api-elevenlabs", "api-twilio"];

    for slug in BACKFILL_SLUGS {
        let Some((caps, streaming)) = seed_capability_override(slug) else {
            continue;
        };

        // Serialize ServiceCapabilities into a BSON document so MongoDB
        // stores the nested object as-is instead of a serde wire format.
        let caps_bson = match bson::to_bson(&caps) {
            Ok(bson::Bson::Document(doc)) => doc,
            Ok(other) => {
                tracing::warn!(
                    slug = %slug,
                    actual = ?other,
                    "Unexpected BSON shape for ServiceCapabilities; skipping backfill"
                );
                continue;
            }
            Err(error) => {
                tracing::warn!(
                    slug = %slug,
                    error = %error,
                    "Failed to encode ServiceCapabilities; skipping backfill"
                );
                continue;
            }
        };

        // Only touch rows whose capabilities are effectively unset.
        //
        // Three legacy shapes exist in production:
        //   1. `capabilities` missing entirely (pre-feature seed row).
        //   2. `capabilities: null` (explicit null from early writers).
        //   3. `capabilities: { all flags false }` -- the admin service
        //      editor serializes `ServiceCapabilities::default()` into
        //      the document whenever an admin saves an unrelated field
        //      (description, base_url, ...) on a row that never had
        //      capabilities authored. Skipping these would leave the
        //      OpenClaw discovery fix unapplied for any deployment
        //      where an admin ever touched the row.
        //
        // The third clause uses `$ne: true` on every flag, which matches
        // both "field missing" and "field explicitly false". If any flag
        // is `true`, the row is a deliberate admin customization and we
        // leave it alone.
        //
        // `slug` has a partial unique index on `is_active: true`, so at
        // most one active row per slug exists -- but soft-deleted or
        // deactivated rows with the same slug can coexist. We use
        // update_many (not update_one) so that both the active row and
        // any inactive historical rows get backfilled; otherwise a
        // single update_one could match an inactive row first, leaving
        // the active row (the one `/api/v1/proxy/services` serves) with
        // stale metadata.
        let filter = doc! {
            "slug": *slug,
            "$or": [
                { "capabilities": { "$exists": false } },
                { "capabilities": null },
                { "$and": [
                    { "capabilities.supports_proxy_read": { "$ne": true } },
                    { "capabilities.supports_proxy_write": { "$ne": true } },
                    { "capabilities.supports_proxy_binary_upload": { "$ne": true } },
                    { "capabilities.supports_direct_downstream_auth": { "$ne": true } },
                    { "capabilities.supports_authoring_via_nyx": { "$ne": true } },
                    { "capabilities.supports_websocket": { "$ne": true } },
                    { "capabilities.supports_streaming": { "$ne": true } },
                ]},
            ],
        };

        let result = service_col
            .update_many(
                filter,
                doc! { "$set": {
                    "capabilities": caps_bson,
                    "streaming_supported": streaming,
                    "updated_at": bson::DateTime::from_chrono(now),
                }},
            )
            .await?;

        if result.matched_count > 0 {
            tracing::info!(
                slug = %slug,
                matched = result.matched_count,
                modified = result.modified_count,
                "Backfilled catalog capability overrides"
            );
        }
    }

    Ok(())
}

/// Backfill missing `ServiceProviderRequirement` rows for provider-delegated
/// seeded services. Idempotent: inserts only when no SPR exists for the
/// DownstreamService's id.
///
/// The catalog builder reads `injection_method` / `injection_key` off the SPR
/// to fill in `auth_method` on `auth_method = "none"` services; without the
/// SPR the frontend renders the entry as no-auth and users cannot attach a
/// credential. The main seed loop only creates the SPR when inserting a new
/// service, so deployments whose service row predates or has drifted from
/// the SPR never recover on their own.
async fn backfill_missing_service_provider_requirements(
    provider_col: &mongodb::Collection<ProviderConfig>,
    service_col: &mongodb::Collection<DownstreamService>,
    req_col: &mongodb::Collection<ServiceProviderRequirement>,
    now: chrono::DateTime<Utc>,
) -> AppResult<()> {
    let mut backfilled: u32 = 0;

    for seed in DEFAULT_SERVICE_SEEDS {
        // Direct-auth seeds (body / bot_bearer / path / ...) intentionally
        // have no SPR -- credentials live on the user's UserApiKey and are
        // injected via the static `auth_method` on the DownstreamService.
        if seed.service_auth_method.is_some() {
            continue;
        }

        let Some(service) = service_col
            .find_one(doc! { "slug": seed.service_slug })
            .await?
        else {
            continue;
        };

        let existing = req_col.find_one(doc! { "service_id": &service.id }).await?;
        if existing.is_some() {
            continue;
        }

        // Prefer the service's own provider_config_id so we never link the
        // SPR to a different provider than the service itself points at.
        // Fall back to a slug lookup for legacy rows missing the reference.
        let provider_id = match service.provider_config_id.clone() {
            Some(id) => id,
            None => match provider_col
                .find_one(doc! { "slug": seed.provider_slug })
                .await?
            {
                Some(p) => p.id,
                None => continue,
            },
        };

        let requirement = ServiceProviderRequirement {
            id: Uuid::new_v4().to_string(),
            service_id: service.id.clone(),
            provider_config_id: provider_id,
            required: true,
            scopes: None,
            injection_method: seed.injection_method.to_string(),
            injection_key: Some(seed.injection_key.to_string()),
            created_at: now,
            updated_at: now,
        };
        #[cfg(test)]
        super::startup_seed_tests::missing(
            &req_col.client().database(&req_col.namespace().db),
            "requirement",
            seed.service_slug,
        )
        .await;
        if super::startup_seed_service::insert_or_read(
            req_col,
            &requirement,
            doc! {"service_id": &requirement.service_id},
        )
        .await?
        .is_some()
        {
            continue;
        }

        tracing::info!(
            slug = seed.service_slug,
            provider = seed.provider_slug,
            injection_method = seed.injection_method,
            injection_key = seed.injection_key,
            "Backfilled missing ServiceProviderRequirement"
        );
        backfilled += 1;
    }

    if backfilled > 0 {
        tracing::info!(
            count = backfilled,
            "ServiceProviderRequirement backfill complete"
        );
    }

    Ok(())
}

fn seeded_header_to_model(seed: &SeededHeader) -> DefaultRequestHeader {
    assert!(
        !seed.sensitive,
        "Static catalog seeds cannot contain sensitive header values"
    );
    DefaultRequestHeader {
        name: seed.name.to_string(),
        value: seed.value.to_string().into(),
        overridable: seed.overridable,
        sensitive: seed.sensitive,
        value_encrypted: None,
        value_context_version: None,
    }
}

async fn stored_seeded_headers(
    keys: &EncryptionKeys,
    record: &str,
    owner: &str,
    seeded: &[SeededHeader],
) -> AppResult<Vec<DefaultRequestHeader>> {
    for seed in seeded {
        assert!(
            !seed.sensitive,
            "Static catalog seeds cannot contain sensitive header values"
        );
    }
    if !keys.contextual_record_writes() {
        return Ok(seeded.iter().map(seeded_header_to_model).collect());
    }
    let input = seeded
        .iter()
        .map(
            |seed| crate::models::default_request_header::DefaultRequestHeader {
                name: seed.name.into(),
                value: seed.value.to_string().into(),
                overridable: seed.overridable,
                sensitive: seed.sensitive,
            },
        )
        .collect();
    Ok(
        super::default_header_service::encode(
            Some(keys),
            DOWNSTREAM_SERVICES,
            record,
            owner,
            input,
        )
        .await?
        .unwrap_or_default(),
    )
}

/// Seeded services with no hosted overlay and no machine-readable spec:
/// point agents at the find-or-author meta-skill so the catalog entry
/// itself says what to do instead of leaving a dead end. Null-guarded --
/// an admin-curated `recommended_skills` list is never overwritten.
const SPEC_LESS_SEED_RECOMMENDED_SKILLS: &[&str] = &[
    "llm-openclaw",
    "llm-openai-codex",
    "aws-cost-explorer",
    "api-google-cloud",
    "api-tiktok",
];

async fn backfill_seeded_recommended_skills(
    service_col: &mongodb::Collection<DownstreamService>,
    now: chrono::DateTime<Utc>,
) -> AppResult<()> {
    for slug in SPEC_LESS_SEED_RECOMMENDED_SKILLS {
        let updated = service_col
            .update_one(
                doc! {
                    "slug": slug,
                    "created_by": "system",
                    "recommended_skills": bson::Bson::Null,
                },
                doc! { "$set": {
                    "recommended_skills": ["nyxid-service-skill-authoring"],
                    "updated_at": bson::DateTime::from_chrono(now),
                }},
            )
            .await?;
        if updated.modified_count > 0 {
            tracing::info!(
                slug,
                "Backfilled recommended_skills on spec-less seeded service"
            );
        }
    }
    Ok(())
}

/// Set `openapi_spec_url` on seeded catalog rows whose slug has a hosted
/// overlay but whose stored URL is missing or null. Only rows created by
/// the seed (`created_by: "system"`) are touched, and an admin-set URL is
/// never overwritten.
async fn backfill_seeded_openapi_spec_urls(
    service_col: &mongodb::Collection<DownstreamService>,
    now: chrono::DateTime<Utc>,
) -> AppResult<()> {
    for slug in crate::services::catalog_spec_registry::hydrated_slugs() {
        let Some(path) = crate::services::catalog_spec_registry::spec_path_for_slug(slug) else {
            continue;
        };
        let updated = service_col
            .update_one(
                doc! {
                    "slug": slug,
                    "created_by": "system",
                    "openapi_spec_url": bson::Bson::Null,
                },
                doc! { "$set": {
                    "openapi_spec_url": hosted_spec_url(&path),
                    "updated_at": bson::DateTime::from_chrono(now),
                }},
            )
            .await?;
        if updated.modified_count > 0 {
            tracing::info!(slug, "Backfilled hosted catalog spec URL on seeded service");
        }
    }
    Ok(())
}

fn hosted_spec_url(path: &str) -> String {
    let base_url =
        std::env::var("BASE_URL").unwrap_or_else(|_| "http://localhost:3001".to_string());
    format!("{}{}", base_url.trim_end_matches('/'), path)
}

/// Preserve admin permissions while adding newly seeded missing permissions.
fn reconcile_seeded_permissions(stored: Option<&[String]>, seeded: &[&str]) -> Option<Vec<String>> {
    let mut merged = stored.unwrap_or_default().to_vec();
    let mut added = false;
    for permission in seeded {
        if !merged.iter().any(|existing| existing == permission) {
            merged.push((*permission).to_string());
            added = true;
        }
    }

    added.then_some(merged)
}

async fn ensure_seeded_required_permissions(
    service_col: &mongodb::Collection<DownstreamService>,
    now: chrono::DateTime<Utc>,
) -> AppResult<()> {
    for seed in DEFAULT_SERVICE_SEEDS {
        let Some(seeded) = seed_required_permissions(seed.service_slug) else {
            continue;
        };
        let Some(service) = service_col
            .find_one(doc! { "slug": seed.service_slug, "created_by": "system" })
            .await?
        else {
            continue;
        };
        let Some(merged) =
            reconcile_seeded_permissions(service.required_permissions.as_deref(), seeded)
        else {
            continue;
        };

        service_col
            .update_one(
                doc! { "_id": &service.id },
                doc! { "$set": {
                    "required_permissions": bson::to_bson(&merged).map_err(|error| {
                        AppError::Internal(format!(
                            "Failed to serialize required_permissions: {error}"
                        ))
                    })?,
                    "updated_at": bson::DateTime::from_chrono(now),
                }},
            )
            .await?;

        tracing::info!(
            slug = seed.service_slug,
            "Reconciled seeded required permissions"
        );
    }

    Ok(())
}

/// Reconcile seeded `default_request_headers` onto every seeded
/// `DownstreamService` whose seed declares required headers. Runs on every
/// restart so admins cannot permanently drop a system-required header.
///
/// Policy:
///   - Missing / null `default_request_headers` OR empty list on the stored
///     row -> write the full seeded list.
///   - Non-empty stored list -> append any seeded header whose name (case-
///     insensitive) is not already present. Existing entries (including
///     admin-edited values, overridable flags, added custom headers) are
///     left untouched.
///   - Only issues a Mongo write when the resulting list actually differs
///     from what is stored.
///
/// Idempotent: a second run on a reconciled row is a no-op.
async fn ensure_seeded_default_request_headers(
    service_col: &mongodb::Collection<DownstreamService>,
    encryption_keys: &EncryptionKeys,
    now: chrono::DateTime<Utc>,
) -> AppResult<()> {
    let raw = service_col.clone_with_type::<bson::Document>();
    for seed in DEFAULT_SERVICE_SEEDS {
        let Some(seeded) = seed.default_request_headers else {
            continue;
        };
        let mut reconciled = false;
        for _ in 0..4 {
            let Some(source) = raw.find_one(doc! {"slug":seed.service_slug}).await? else {
                reconciled = true;
                break;
            };
            let Some((filter, update)) =
                seeded_header_update(&source, seeded, encryption_keys, now).await?
            else {
                reconciled = true;
                break;
            };
            if raw.update_one(filter, update).await?.matched_count == 1 {
                reconciled = true;
                break;
            }
            // An edit, migration or ownership transfer won. Reload the exact
            // opaque source; never reinstall our stale ciphertext snapshot.
        }
        if !reconciled {
            return Err(AppError::Conflict(
                "Seeded headers changed repeatedly; retry reconciliation".into(),
            ));
        }
    }
    Ok(())
}

/// Preserve opaque storage, including unknown additive fields. The predicate
/// binds BOTH ownership representation and the exact BSON array (not a model
/// reserialization, which can add absent fields).
async fn seeded_header_update(
    source: &bson::Document,
    seeded: &[SeededHeader],
    encryption_keys: &EncryptionKeys,
    now: chrono::DateTime<Utc>,
) -> AppResult<Option<(bson::Document, bson::Document)>> {
    use crate::models::default_request_header::MAX_DEFAULT_HEADERS;
    let original = source
        .get("default_request_headers")
        .cloned()
        .unwrap_or(bson::Bson::Null);
    let mut values = match &original {
        bson::Bson::Null => Vec::new(),
        bson::Bson::Array(values) => values.clone(),
        _ => return Err(AppError::Internal("Invalid seeded header storage".into())),
    };
    let missing: Vec<_> = seeded
        .iter()
        .filter(|entry| {
            !values.iter().any(|value| {
                value
                    .as_document()
                    .and_then(|h| h.get_str("name").ok())
                    .is_some_and(|name| name.eq_ignore_ascii_case(entry.name))
            })
        })
        .collect();
    if values.len() + missing.len() > MAX_DEFAULT_HEADERS {
        return Err(AppError::Conflict("Required seeded headers exceed the 16-header limit; remove custom headers before reconciliation".into()));
    }
    if missing.is_empty() {
        return Ok(None);
    }
    for entry in missing {
        let stored = if encryption_keys.contextual_record_writes() {
            let invalid = || AppError::Internal("Invalid seeded service identity".into());
            let record = source.get_str("_id").map_err(|_| invalid())?;
            let owner = match source.get("owner_user_id") {
                None | Some(bson::Bson::Null) => {
                    source.get_str("created_by").map_err(|_| invalid())?
                }
                Some(bson::Bson::String(owner)) => owner.as_str(),
                Some(_) => return Err(invalid()),
            };
            stored_seeded_headers(encryption_keys, record, owner, std::slice::from_ref(entry))
                .await?
                .pop()
                .ok_or_else(invalid)?
        } else {
            seeded_header_to_model(entry)
        };
        values.push(
            bson::to_bson(&stored)
                .map_err(|_| AppError::Internal("Seeded header encoding failed".into()))?,
        );
    }
    let mut filter = doc! {"_id":source.get("_id").cloned().ok_or_else(|| AppError::Internal("Missing seeded service identity".into()))?,
    "default_request_headers":original};
    for field in ["owner_user_id", "created_by"] {
        filter.insert(
            field,
            source.get(field).cloned().unwrap_or(bson::Bson::Null),
        );
    }
    Ok(Some((
        filter,
        doc! {"$set":{"default_request_headers":values,"updated_at":bson::DateTime::from_chrono(now)}},
    )))
}

/// Reserve capacity for system-required defaults during authoring too. No
/// custom value is discarded to make room during restart reconciliation.
pub(crate) fn validate_seeded_header_capacity<'a>(
    slug: &str,
    names: impl IntoIterator<Item = &'a str>,
) -> AppResult<()> {
    let mut names: std::collections::HashSet<String> =
        names.into_iter().map(str::to_ascii_lowercase).collect();
    if let Some(seed) = DEFAULT_SERVICE_SEEDS
        .iter()
        .find(|seed| seed.service_slug == slug)
    {
        for header in seed.default_request_headers.unwrap_or_default() {
            names.insert(header.name.to_ascii_lowercase());
        }
    }
    if names.len() > crate::models::default_request_header::MAX_DEFAULT_HEADERS {
        return Err(AppError::ValidationError(
            "Default headers including required seeded names must not exceed 16 entries".into(),
        ));
    }
    Ok(())
}

async fn reconcile_firecrawl_seed_metadata(
    db: &mongodb::Database,
    now: chrono::DateTime<Utc>,
) -> AppResult<()> {
    let Some(seed) = DEFAULT_SERVICE_SEEDS
        .iter()
        .find(|seed| seed.service_slug == "api-firecrawl")
    else {
        return Ok(());
    };

    let Some((capabilities, streaming_supported)) = seed_capability_override(seed.service_slug)
    else {
        return Ok(());
    };

    let capabilities = bson::to_bson(&capabilities).map_err(|error| {
        AppError::Internal(format!(
            "Failed to serialize Firecrawl capabilities: {error}"
        ))
    })?;
    let openapi_spec_url =
        crate::services::catalog_spec_registry::spec_path_for_slug(seed.service_slug)
            .map(|path| hosted_spec_url(&path));

    let mut set_doc = doc! {
        "base_url": seed.base_url,
        "auth_method": seed.service_auth_method.unwrap_or("bearer"),
        "auth_key_name": seed.service_auth_key_name.unwrap_or("Authorization"),
        "service_category": seed.service_category,
        "requires_user_credential": seed.requires_user_credential,
        "streaming_supported": streaming_supported,
        "capabilities": capabilities,
        "updated_at": bson::DateTime::from_chrono(now),
    };
    if let Some(url) = openapi_spec_url {
        set_doc.insert("openapi_spec_url", url);
    }
    if let Some(url) = seed.homepage_url {
        set_doc.insert("homepage_url", url);
    }
    if let Some(notes) = seed.auth_notes {
        set_doc.insert("auth_notes", notes);
    }
    if let Some(limitations) = seed.known_limitations {
        set_doc.insert("known_limitations", limitations);
    }

    let moved = super::caller_token_approval::move_seed_destinations(
        db,
        doc! {"slug": "api-firecrawl", "created_by": "system", "base_url": {"$ne": seed.base_url}},
        set_doc.clone(),
    )
    .await?;
    let result = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .update_many(
            doc! { "slug": "api-firecrawl", "created_by": "system", "base_url": seed.base_url },
            doc! { "$set": set_doc },
        )
        .await?;
    let modified = moved + result.modified_count;
    if modified > 0 {
        tracing::info!(modified, "Reconciled Firecrawl catalog seed metadata");
    }

    Ok(())
}

/// Upgrade the original Workspace preset without broadening an admin's policy
/// or replacing customized metadata. Existing Google tokens still require user
/// consent before the newly published Gmail operations can succeed.
async fn reconcile_google_workspace_seed(
    db: &mongodb::Database,
    now: chrono::DateTime<Utc>,
) -> AppResult<()> {
    use super::google_workspace::GoogleProduct;
    use crate::models::downstream_service::ProxyOperationPolicy;

    let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
    let Some(service) = services
        .find_one(doc! { "slug": "api-google-workspace", "created_by": "system" })
        .await?
    else {
        return Ok(());
    };
    let seed = DEFAULT_SERVICE_SEEDS
        .iter()
        .find(|seed| seed.service_slug == "api-google-workspace")
        .expect("Workspace seed");
    for (field, old, new) in [
        (
            "description",
            "Google Drive files and folders, calendars, events, and availability.",
            Some(
                "Google Drive files and folders, calendars, events, availability, and Gmail read/send access.",
            ),
        ),
        (
            "auth_notes",
            "Connect a Google account using the NyxID managed app or your own OAuth client. Requests full Drive and Calendar access, including creating files, folders, and calendars.",
            seed.auth_notes,
        ),
        (
            "known_limitations",
            "Workspace bundles Drive and Calendar only. Gmail, Docs editing, Sheets editing, and Workspace administration are not included. API access is limited to the published operations. Google may revoke sibling connections using the same account and client together.",
            Some(
                "Workspace bundles Drive, Calendar, and Gmail read/send access. Gmail deletion, trash, mailbox changes, and draft management are not supported. Docs editing, Sheets editing, and Workspace administration are not included. API access is limited to the published operations. Google may revoke sibling connections using the same account and client together.",
            ),
        ),
    ] {
        services
            .update_one(
                doc! { "_id": &service.id, field: old },
                doc! { "$set": { field: new, "updated_at": bson::DateTime::from_chrono(now) } },
            )
            .await?;
    }

    let old_policy: ProxyOperationPolicy = serde_json::from_str(include_str!(
        "../../specs/fixtures/google-workspace-pre-gmail-legacy-policy.json"
    ))
    .map_err(|error| AppError::Internal(format!("Invalid historical Workspace policy: {error}")))?;
    let old_policy = bson::to_bson(&old_policy)
        .map_err(|e| AppError::Internal(format!("Failed to serialize Workspace policy: {e}")))?;
    let legacy_workspace = GoogleProduct::Workspace.legacy_operation_policy()?;
    let new_policy = bson::to_bson(&legacy_workspace)
        .map_err(|e| AppError::Internal(format!("Failed to serialize Workspace policy: {e}")))?;
    services.update_one(
        doc! { "_id": &service.id, "proxy_operation_policy": old_policy },
        doc! { "$set": { "proxy_operation_policy": new_policy, "updated_at": bson::DateTime::from_chrono(now) } },
    ).await?;

    Ok(())
}

async fn reconcile_google_mail_send_seed(
    db: &mongodb::Database,
    now: chrono::DateTime<Utc>,
) -> AppResult<()> {
    let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
    for (slug, old_notes) in [
        (
            "api-google-workspace",
            "Connect a Google account using the NyxID managed app or your own OAuth client. Requests full Drive and Calendar access plus Gmail read access. Select gmail.send to send or reply to email.",
        ),
        (
            "api-google-gmail",
            "Connect using NyxID's existing managed Google app or your own OAuth client. Requests gmail.readonly by default; select gmail.send to send messages and replies. Existing connections need renewed consent for added scopes.",
        ),
    ] {
        let Some(service) = services
            .find_one(doc! { "slug": slug, "created_by": "system" })
            .await?
        else {
            continue;
        };
        let seed = DEFAULT_SERVICE_SEEDS
            .iter()
            .find(|seed| seed.service_slug == slug)
            .expect("Google mail seed");
        services.update_one(
            doc! { "_id": &service.id, "auth_notes": old_notes },
            doc! { "$set": { "auth_notes": seed.auth_notes, "updated_at": bson::DateTime::from_chrono(now) } },
        ).await?;
        services.update_one(
            doc! { "_id": &service.id, "description": "Read and search Gmail messages; optionally send messages and replies." },
            doc! { "$set": { "description": seed.description, "updated_at": bson::DateTime::from_chrono(now) } },
        ).await?;
    }
    Ok(())
}

async fn reconcile_google_optional_mail_scopes_seed(
    db: &mongodb::Database,
    now: chrono::DateTime<Utc>,
) -> AppResult<()> {
    let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
    for (slug, old_notes) in [
        (
            "api-google-workspace",
            "Connect a Google account using the NyxID managed app or your own OAuth client. Requests full Drive and Calendar access plus Gmail read and send access. Gmail sending permission (gmail.send) is required; existing connections need renewed consent.",
        ),
        (
            "api-google-gmail",
            "Connect using NyxID's existing managed Google app or your own OAuth client. Requests gmail.readonly and gmail.send by default. Gmail sending permission is required; existing connections need renewed consent.",
        ),
    ] {
        let Some(service) = services
            .find_one(doc! { "slug": slug, "created_by": "system" })
            .await?
        else {
            continue;
        };
        let seed = DEFAULT_SERVICE_SEEDS
            .iter()
            .find(|seed| seed.service_slug == slug)
            .expect("Google mail seed");
        services.update_one(
            doc! { "_id": &service.id, "auth_notes": old_notes },
            doc! { "$set": { "auth_notes": seed.auth_notes, "updated_at": bson::DateTime::from_chrono(now) } },
        ).await?;
    }
    Ok(())
}

async fn reconcile_google_optional_scope_requirements(
    db: &mongodb::Database,
    now: chrono::DateTime<Utc>,
) -> AppResult<()> {
    let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
    let requirements = db.collection::<ServiceProviderRequirement>(REQUIREMENTS);
    for seed in DEFAULT_SERVICE_SEEDS {
        let Some(product) = super::google_workspace::GoogleProduct::from_slug(seed.service_slug)
        else {
            continue;
        };
        let Some(service) = services
            .find_one(doc! { "slug": seed.service_slug, "created_by": "system" })
            .await?
        else {
            continue;
        };
        let default_scopes = product.default_scopes();
        services.update_one(
            doc! { "_id": &service.id, "required_permissions": { "$in": &default_scopes } },
            doc! { "$pull": { "required_permissions": { "$in": &default_scopes } }, "$set": { "updated_at": bson::DateTime::from_chrono(now) } },
        ).await?;
        requirements.update_many(
            doc! { "service_id": &service.id, "provider_config_id": &service.provider_config_id,
                "scopes": { "$in": &default_scopes } },
            doc! { "$pull": { "scopes": { "$in": &default_scopes } }, "$set": { "updated_at": bson::DateTime::from_chrono(now) } },
        ).await?;
    }
    Ok(())
}

/// Compare-and-set only the exact known Workspace and Drive policies and absent maps.
/// An operator's policy or destination map is never overwritten by startup.
async fn reconcile_workspace_destinations(
    db: &mongodb::Database,
    now: chrono::DateTime<Utc>,
) -> AppResult<()> {
    use super::google_workspace::GoogleProduct;
    let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
    for (slug, product, old_description, old_limitations) in [
        (
            "api-google-workspace",
            GoogleProduct::Workspace,
            "Google Drive files and folders, calendars, events, availability, and Gmail read/send access.",
            "Workspace bundles Drive, Calendar, and Gmail read/send access. Gmail deletion, trash, mailbox changes, and draft management are not supported. Docs editing, Sheets editing, and Workspace administration are not included. API access is limited to the published operations. Google may revoke sibling connections using the same account and client together.",
        ),
        (
            "api-google-drive",
            GoogleProduct::Drive,
            "Read, upload, create, edit, export, and delete Google Drive files and folders.",
            "API access is limited to the published Drive operations. Native Docs/Sheets document editing requires their separate APIs. Google may revoke sibling connections using the same account and client together.",
        ),
    ] {
        let Some(service) = services
            .find_one(doc! {"slug": slug, "created_by": "system"})
            .await?
        else {
            continue;
        };
        match super::destination_routing::effective_catalog_auth(db, &service).await {
            Ok(auth) if auth == "bearer" => {}
            Err(error @ (AppError::DatabaseError(_) | AppError::Internal(_))) => return Err(error),
            _ => {
                tracing::warn!(slug, service_id = %service.id, reason = "provider_requirement",
                    "Google editor destinations were not activated: effective bearer provider requirement is unavailable");
                continue;
            }
        }
        let new_policy = product.operation_policy()?;
        let old_policy = product.legacy_operation_policy()?;
        let targets = super::destination_routing::normalize_targets(
            slug,
            "bearer",
            "http",
            super::destination_routing::workspace_targets(),
            Some(&new_policy),
        )?;
        let activation = services.update_one(
        doc! { "slug": slug, "created_by": "system", "auth_method": "none", "service_type": "http",
            "proxy_operation_policy": bson::to_bson(&old_policy).map_err(|error| AppError::Internal(error.to_string()))?,
            "$or": [{"destination_targets": {"$exists": false}}, {"destination_targets": {} }],
        },
        doc! { "$set": {
            "destination_targets": bson::to_bson(&targets).map_err(|error| AppError::Internal(error.to_string()))?,
            "proxy_operation_policy": bson::to_bson(&new_policy).map_err(|error| AppError::Internal(error.to_string()))?,
            "updated_at": bson::DateTime::from_chrono(now),
        } },
    ).await?;
        if activation.matched_count == 0 {
            let live = services.find_one(doc! {"_id": &service.id}).await?;
            if let Some(row) = live.as_ref()
                && !row.destination_targets.is_empty()
                && row.destination_targets != targets
            {
                let target_ids: Vec<_> = row.destination_targets.keys().take(16).collect();
                tracing::info!(slug, service_id = %service.id, ?target_ids,
                    "Google editor custom destination map retained");
            }
            if live
                .as_ref()
                .is_none_or(|row| row.destination_targets.is_empty())
            {
                let failed_precondition = match live.as_ref() {
                    None => "service_exists",
                    Some(row) if row.slug != slug => "slug",
                    Some(row) if row.created_by != "system" => "created_by",
                    Some(row) if row.auth_method != "none" => "auth_method",
                    Some(row) if row.service_type != "http" => "service_type",
                    Some(row) if row.proxy_operation_policy.as_ref() != Some(&old_policy) => {
                        "proxy_operation_policy"
                    }
                    _ => "concurrent_update",
                };
                tracing::warn!(slug, service_id = %service.id, failed_precondition,
                "Google editor destinations were not activated: compare-and-set precondition failed");
            }
        }
        let seed = DEFAULT_SERVICE_SEEDS
            .iter()
            .find(|seed| seed.service_slug == slug)
            .expect("Google product seed");
        // Metadata follows persisted activation and uses its own known-default CAS
        // so an administrator's descriptions are preserved independently.
        for (field, old, new) in [
            ("description", Some(old_description), seed.description),
            (
                "known_limitations",
                Some(old_limitations),
                seed.known_limitations,
            ),
        ] {
            let metadata = services.update_one(doc! {"_id": &service.id, "destination_targets": bson::to_bson(&targets).map_err(|error| AppError::Internal(error.to_string()))?, field: old},doc! {"$set":{field:new,"updated_at":bson::DateTime::from_chrono(now)}}).await?;
            if metadata.matched_count == 0 {
                let live = services.find_one(doc! {"_id": &service.id}).await?;
                let failed_precondition = match live.as_ref() {
                    None => "service_exists",
                    Some(row) if row.destination_targets != targets => "destination_targets",
                    Some(row) if field == "description" && row.description.as_deref() != old => {
                        field
                    }
                    Some(row)
                        if field == "known_limitations"
                            && row.known_limitations.as_deref() != old =>
                    {
                        field
                    }
                    _ => "concurrent_update",
                };
                tracing::debug!(slug, service_id = %service.id, metadata_field = field, failed_precondition,
                "Google editor metadata compare-and-set skipped");
            }
        }
    }
    Ok(())
}

async fn insert_seeded_service(
    db: &mongodb::Database,
    service: &DownstreamService,
    requirement: Option<&ServiceProviderRequirement>,
    existing_filter: bson::Document,
) -> AppResult<bool> {
    let context = (
        db.clone(),
        service.clone(),
        requirement.cloned(),
        existing_filter,
    );
    let result = super::transaction_service::run_db_only(
        db,
        &context,
        |session, (db, service, requirement, filter)| {
            Box::pin(async move {
                let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
                if services
                    .find_one(filter.clone())
                    .session(&mut *session)
                    .await?
                    .is_some()
                {
                    return Ok(false);
                }
                services.insert_one(service).session(&mut *session).await?;
                if let Some(requirement) = requirement {
                    db.collection::<ServiceProviderRequirement>(REQUIREMENTS)
                        .insert_one(requirement)
                        .session(&mut *session)
                        .await?;
                }
                Ok(true)
            })
        },
    )
    .await;
    if let Err(AppError::DatabaseError(error)) = &result
        && super::telegram_new_service::is_duplicate_key_error(error)
        && db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(context.3.clone())
            .await?
            .is_some()
    {
        // Follow the existing-service branch; the later backfill repairs any
        // requirement still missing from an old starter's separate writes.
        return Ok(false);
    }
    result
}

/// Seed downstream services for each default provider (idempotent).
///
/// Creates a `DownstreamService` and a `ServiceProviderRequirement` for each
/// seeded provider that does not yet have a corresponding downstream service.
pub async fn seed_default_services(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
) -> AppResult<()> {
    let provider_col = db.collection::<ProviderConfig>(COLLECTION_NAME);
    let service_col = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
    let req_col = db.collection::<ServiceProviderRequirement>(REQUIREMENTS);
    let now = Utc::now();
    let mut seeded_count: u32 = 0;

    // Upgrade existing openai-codex downstream service base_url
    // (was api.openai.com/v1, now chatgpt.com/backend-api/codex)
    let old_codex_url = "https://api.openai.com/v1";
    let new_codex_url = "https://chatgpt.com/backend-api/codex";
    if super::caller_token_approval::move_seed_destinations(
        db,
        doc! {"slug": "llm-openai-codex", "base_url": old_codex_url},
        doc! {"base_url": new_codex_url, "updated_at": bson::DateTime::from_chrono(now)},
    )
    .await?
        > 0
    {
        tracing::info!(
            slug = "llm-openai-codex",
            "Updated existing downstream service base_url to chatgpt.com"
        );
    }

    // Rename seeded OAuth service display names to their current defaults on
    // existing deployments (the insert-only seed loop below never revisits an
    // existing row). Guarded on the exact old name so an admin who customized
    // the display name is never clobbered. Extend this table as OAuth service
    // names are clarified one by one.
    const SERVICE_NAME_RENAMES: &[(&str, &str, &str)] = &[
        // (slug, old default name, new default name)
        ("api-github", "GitHub API", "GitHub OAuth"),
        ("api-microsoft", "Microsoft Graph API", "Microsoft 365"),
    ];
    for (slug, old_name, new_name) in SERVICE_NAME_RENAMES {
        let renamed = service_col
            .update_one(
                doc! { "slug": slug, "name": old_name },
                doc! { "$set": {
                    "name": new_name,
                    "updated_at": bson::DateTime::from_chrono(now),
                }},
            )
            .await?;
        if renamed.modified_count > 0 {
            tracing::info!(slug, new_name, "Renamed seeded OAuth service display name");
        }
    }

    // Microsoft Graph was originally seeded as an internal implementation
    // service. Promote that system-owned row to a user-connectable AI
    // service on existing installations. Customized rows are left alone.
    let microsoft_promoted = service_col
        .update_one(
            doc! {
                "slug": "api-microsoft",
                "created_by": "system",
                "service_category": "internal",
            },
            doc! {
                "$set": {
                    "service_category": "connection",
                    "requires_user_credential": true,
                    "updated_at": bson::DateTime::from_chrono(now),
                }
            },
        )
        .await?;
    if microsoft_promoted.modified_count > 0 {
        tracing::info!(
            slug = "api-microsoft",
            "Promoted Microsoft Graph to AI connection service"
        );
    }

    // Backfill capability + streaming flags for seeded services whose
    // WebSocket / streaming support is known at the proxy layer but was
    // not captured on the original seed row (e.g. llm-openclaw). The
    // idempotent seed loop below skips rows that already exist, so
    // without this step pre-existing deployments keep reporting
    // `streaming_supported: false` even after the seed is upgraded.
    // See ChronoAIProject/NyxID#160.
    backfill_seeded_capability_overrides(&service_col, now).await?;

    // Backfill `ServiceProviderRequirement` rows for provider-delegated
    // seeded services (`service_auth_method: None`) that exist in
    // `downstream_services` but are missing their SPR. Without the SPR,
    // `catalog_service::build_catalog_entry` falls back to
    // `auth_method = "none"`, so the AI Services dialog renders the
    // service as no-auth and the user cannot attach a credential. The
    // main seed loop below only creates the SPR when it inserts a fresh
    // DownstreamService, so pre-existing deployments that lost (or
    // never had) the SPR are otherwise stuck.
    backfill_missing_service_provider_requirements(&provider_col, &service_col, &req_col, now)
        .await?;

    // Backfill hosted overlay spec URLs onto pre-existing seeded rows. The
    // seed loop below is insert-only, so deployments seeded before a slug
    // gained a hosted overlay would otherwise never publish a spec (and
    // `catalog_spec_sync` would still populate endpoints, but docs and
    // discovery surfaces would miss the spec URL). Null-guarded: an
    // admin-configured `openapi_spec_url` is never overwritten.
    backfill_seeded_openapi_spec_urls(&service_col, now).await?;
    backfill_seeded_recommended_skills(&service_col, now).await?;

    // Reconcile seeded `default_request_headers` on every restart so a
    // system-required header (e.g. `anthropic-version`, required by the
    // Anthropic API on every request) can't be permanently removed by an
    // admin or lost by a pre-existing seed row created before the field
    // was introduced. Missing / empty lists receive the full seed;
    // non-empty lists keep admin edits and only gain entries whose names
    // are absent. See `ensure_seeded_default_request_headers` for the
    // full policy.
    ensure_seeded_default_request_headers(&service_col, encryption_keys, now).await?;

    // Keep the least-privilege baseline used by the hosted Lark/Feishu
    // Bitable read tools present on existing system catalog rows. The
    // permission setup URL reads this field, so missing seed metadata leaves
    // users on a generic app page with no actionable permission selected.
    ensure_seeded_required_permissions(&service_col, now).await?;

    // Existing installations receive the same additive catalog metadata.
    service_col.update_many(
        doc! { "slug": { "$in": ["api-github", "api-github-pat"] }, "git_http": { "$exists": false } },
        doc! { "$set": { "git_http": { "origin": "https://github.com", "username": "x-access-token" } } },
    ).await?;
    for seed in DEFAULT_SERVICE_SEEDS {
        // Find the provider by slug
        let provider = match provider_col
            .find_one(doc! { "slug": seed.provider_slug })
            .await?
        {
            Some(p) => p,
            None => continue, // Provider not seeded yet, skip
        };

        // Google product entries share one provider. Preserve the historical
        // one-service-per-provider check for all other seeds.
        let existing_filter = if seed.provider_slug == "google" {
            doc! { "slug": seed.service_slug }
        } else {
            doc! { "provider_config_id": &provider.id }
        };
        #[cfg(test)]
        super::startup_seed_tests::missing(db, "service_lookup", seed.service_slug).await;
        let existing = service_col.find_one(existing_filter.clone()).await?;

        if existing.is_some() {
            continue; // Already seeded
        }

        #[cfg(test)]
        super::startup_seed_tests::missing(db, "service", seed.service_slug).await;

        let service_id = Uuid::new_v4().to_string();
        let empty_credential = super::catalog_credential_record_service::empty_credential(
            encryption_keys,
            &service_id,
            "system",
        )
        .await?;
        let is_llm_service = seed.service_slug.starts_with("llm-");
        let description = seed.description.map(String::from).unwrap_or_else(|| {
            if is_llm_service {
                format!("{} proxied via NyxID LLM gateway", seed.service_name)
            } else {
                format!("{} proxied via NyxID proxy", seed.service_name)
            }
        });
        let delegation_scope = if is_llm_service {
            "llm:proxy"
        } else {
            "proxy:*"
        };

        // For services with a static auth method (e.g. body, bot_bearer),
        // the credential is stored on the user's UserService and injected by
        // the proxy directly. For provider-managed services, auth_method
        // stays "none" and the requirement record drives injection.
        let service_auth_method = seed.service_auth_method.unwrap_or("none").to_string();
        let service_auth_key_name = seed
            .service_auth_key_name
            .map(String::from)
            .unwrap_or_default();

        // Populate the token_exchange_config for catalog services that use
        // the declarative token_exchange auth method. Lark and Feishu share
        // the same config shape (only the base_url differs) and pull their
        // definition from the channel adapter so there is one source of
        // truth in the tree.
        let token_exchange_config =
            if service_auth_method == "token_exchange" && is_lark_family_slug(seed.service_slug) {
                Some(crate::services::channel_adapters::lark::lark_family_token_exchange_config())
            } else {
                None
            };

        let (capabilities, streaming_supported) = match seed_capability_override(seed.service_slug)
        {
            Some((caps, streaming)) => (Some(caps), streaming),
            None => (None, false),
        };
        let openapi_spec_url =
            crate::services::catalog_spec_registry::spec_path_for_slug(seed.service_slug)
                .map(|path| hosted_spec_url(&path));

        let default_request_headers = match seed.default_request_headers {
            Some(entries) => {
                Some(stored_seeded_headers(encryption_keys, &service_id, "system", entries).await?)
            }
            None => None,
        };

        let service = DownstreamService {
            secret_context_versions: Default::default(),
            offering_kind: Default::default(),
            topics: Vec::new(),
            supplier: None,
            import_source: None,
            destination_targets: if super::google_workspace::GoogleProduct::from_slug(
                seed.service_slug,
            )
            .is_some_and(|product| product.has_editor_destinations())
            {
                super::destination_routing::workspace_targets()
            } else {
                Default::default()
            },
            owner_user_id: None,
            recommended_skill_refs: None,
            skills_revision: 0,
            id: service_id.clone(),
            name: seed.service_name.to_string(),
            slug: seed.service_slug.to_string(),
            description: Some(description),
            base_url: seed.base_url.to_string(),
            service_type: "http".to_string(),
            visibility: "public".to_string(),
            auth_method: service_auth_method,
            auth_key_name: service_auth_key_name,
            credential_encrypted: empty_credential,
            platform_key: None,
            auth_type: None,
            auth_scheme: None,
            openapi_spec_url,
            asyncapi_spec_url: None,
            streaming_supported,
            ssh_config: None,
            oauth_client_id: None,
            service_category: seed.service_category.to_string(),
            requires_user_credential: seed.requires_user_credential,
            is_active: true,
            created_by: "system".to_string(),
            caller_token_approved_destinations: Default::default(),
            approved_private_base_url: None,
            catalog_manager_created: false,
            tools_manager_created: false,
            icon_url: None,
            tools_credential_frozen: false,
            identity_propagation_mode: "none".to_string(),
            identity_include_user_id: false,
            identity_include_email: false,
            identity_include_name: false,
            identity_jwt_audience: None,
            forward_access_token: false,
            inject_delegation_token: false,
            delegation_token_scope: delegation_scope.to_string(),
            provider_config_id: Some(provider.id.clone()),
            homepage_url: seed.homepage_url.map(String::from),
            repository_url: None,
            issues_url: None,
            capabilities,
            billing: None,
            inference: None,
            git_http: matches!(seed.service_slug, "api-github" | "api-github-pat").then(|| {
                crate::models::downstream_service::GitHttp {
                    origin: "https://github.com".into(),
                    username: "x-access-token".into(),
                }
            }),
            concurrency_policy: None,
            inference_admin_modified: false,
            credential_verification: None,
            credential_verification_admin_modified: false,
            auth_notes: seed.auth_notes.map(String::from),
            known_limitations: seed.known_limitations.map(String::from),
            required_permissions: seed_required_permissions(seed.service_slug).map(|permissions| {
                permissions
                    .iter()
                    .map(|permission| (*permission).to_string())
                    .collect()
            }),
            examples_url: None,
            recommended_skills: None,
            custom_user_agent: None,
            default_request_headers,
            ws_frame_injections: Vec::new(),
            developer_app_ids: None,
            introspection_client_ids: None,
            token_exchange_config,
            anonymous_endpoints: Vec::new(),
            proxy_operation_policy: super::google_workspace::GoogleProduct::from_slug(
                seed.service_slug,
            )
            .map(|product| product.operation_policy())
            .transpose()?,
            created_at: now,
            updated_at: now,
        };

        // Direct-auth services (body / bot_bearer / etc.) store the user's
        // credential on a UserApiKey and inject it at proxy time via the
        // static `auth_method` on the DownstreamService. They must NOT have
        // a ServiceProviderRequirement, because the proxy's delegated
        // credential resolver would then look for a UserProviderToken that
        // the `nyxid service add` flow never creates, causing a
        // "Provider connection required" error on every request.
        let is_direct_auth = seed.service_auth_method.is_some();

        let requirement = if !is_direct_auth {
            // Create the ServiceProviderRequirement linking this service to its provider
            Some(ServiceProviderRequirement {
                id: Uuid::new_v4().to_string(),
                service_id: service_id.clone(),
                provider_config_id: provider.id.clone(),
                required: true,
                scopes: None,
                injection_method: seed.injection_method.to_string(),
                injection_key: Some(seed.injection_key.to_string()),
                created_at: now,
                updated_at: now,
            })
        } else {
            None
        };
        if !insert_seeded_service(db, &service, requirement.as_ref(), existing_filter).await? {
            continue;
        }

        tracing::info!(
            slug = seed.service_slug,
            provider = seed.provider_slug,
            direct_auth = is_direct_auth,
            "Seeded default downstream service"
        );
        seeded_count += 1;
    }

    // Old starters can publish a service after the first backfill, including
    // before our existence read. Recheck missing links after the seed walk.
    backfill_missing_service_provider_requirements(&provider_col, &service_col, &req_col, now)
        .await?;

    if seeded_count > 0 {
        tracing::info!(
            count = seeded_count,
            "Default downstream service seeding complete"
        );
    }

    reconcile_firecrawl_seed_metadata(db, now).await?;
    reconcile_google_workspace_seed(db, now).await?;
    reconcile_google_mail_send_seed(db, now).await?;
    reconcile_google_optional_mail_scopes_seed(db, now).await?;
    reconcile_google_optional_scope_requirements(db, now).await?;
    reconcile_workspace_destinations(db, now).await?;

    // Replace only the incorrect metadata shipped by the initial Notion seed.
    let old_notion_limitations = "Only content the user explicitly shared with the integration is \
        reachable; newly created pages must be shared separately. Notion \
        enforces roughly three requests per second per integration. File \
        uploads go to a signed URL returned by Notion, not through the \
        proxy. Access tokens do not expire and are not refreshed.";
    if let Some(seed) = DEFAULT_SERVICE_SEEDS
        .iter()
        .find(|seed| seed.service_slug == "api-notion")
    {
        service_col.update_one(
            doc! { "slug": "api-notion", "created_by": "system", "known_limitations": old_notion_limitations },
            doc! { "$set": {
                "known_limitations": seed.known_limitations,
                "capabilities.supports_proxy_binary_upload": true,
                "updated_at": bson::DateTime::from_chrono(now),
            } },
        ).await?;
    }

    // Migration: update name + description on existing seeded services
    // whose description still matches a known auto-generated or previously
    // seeded value. Lets existing deployments pick up richer catalog
    // descriptions without overwriting any user-customized text.
    //
    // We track three classes of "safe to overwrite":
    //   1. The original auto-generated suffixes from the very first seed.
    //   2. Known prior seed descriptions we have shipped and later corrected
    //      (listed in `STALE_SEED_DESCRIPTIONS`). When a seed description
    //      gets corrected, add its previous text here so the next backend
    //      restart propagates the fix to existing deployments.
    //   3. Empty/missing descriptions (always safe).
    const AUTO_PROXY_SUFFIX: &str = " proxied via NyxID proxy";
    const AUTO_GATEWAY_SUFFIX: &str = " proxied via NyxID LLM gateway";

    // Previously-shipped seed descriptions that have since been corrected.
    // Listed exactly so the migration can recognize and overwrite them.
    const STALE_SEED_DESCRIPTIONS: &[&str] = &[
        // api-telegram-bot, shipped in #205. Replaced in #207 follow-up to
        // remove the misleading `/bot{token}/` example that suggested
        // callers should include `bot/` in their proxy path.
        "Telegram Bot API authenticated by injecting the bot token into the URL path. \
         Get a token from @BotFather and store it once -- the proxy injects it as `/bot{token}/` \
         on every request. Use for sending messages, managing webhooks, and any other \
         Telegram bot operations.",
        // api-lark-bot, shipped in #205 with body auth. Replaced in #220
        // with the `lark_token_exchange` auth method that performs token
        // exchange server-side transparently.
        "Lark bot tenant credentials. NyxID stores your `app_secret` and injects \
         it into the request body when you call `/open-apis/auth/v3/tenant_access_token/internal`. \
         Send `{\"app_id\": \"cli_xxx\"}` and NyxID merges in the secret server-side. \
         Returns a `tenant_access_token` valid for 2 hours that you cache and use as \
         a Bearer token for subsequent Lark API calls. Your `app_secret` never leaves NyxID.",
        // api-feishu-bot, same story.
        "Feishu bot tenant credentials (China region). Same as `api-lark-bot` but for the \
         Feishu domain. NyxID stores your `app_secret` and injects it into the request body \
         when you call `/open-apis/auth/v3/tenant_access_token/internal`. \
         Returns a `tenant_access_token` valid for 2 hours.",
    ];

    // #220 migration: existing api-lark-bot / api-feishu-bot catalog rows
    // need to land on the declarative `token_exchange` auth method with a
    // populated `token_exchange_config`. Two waves are possible depending
    // on when the row was seeded:
    //   - #205: auth_method="body", auth_key_name="app_secret", no config
    //   - #220 pre-refactor: auth_method="lark_token_exchange", no config
    // Both need the same end state. Idempotent: the filter only matches
    // stale shapes and the update wipes the now-unused auth_key_name.
    //
    // Note: this only updates the catalog `DownstreamService` rows. User
    // `UserService` rows pointing at these catalog services still need to
    // be recreated by the user, because the credential format changed
    // from a raw `app_secret` string to a JSON `{app_id, app_secret}` blob.
    let lark_exchange_config =
        crate::services::channel_adapters::lark::lark_family_token_exchange_config();
    let lark_exchange_config_bson = bson::to_bson(&lark_exchange_config)
        .map_err(|e| AppError::Internal(format!("Failed to serialize TokenExchangeConfig: {e}")))?;

    for slug in ["api-lark-bot", "api-feishu-bot"] {
        let res = service_col
            .update_many(
                doc! {
                    "slug": slug,
                    "auth_method": { "$in": ["body", "lark_token_exchange"] },
                },
                doc! {
                    "$set": {
                        "auth_method": "token_exchange",
                        "auth_key_name": "",
                        "token_exchange_config": &lark_exchange_config_bson,
                        "updated_at": bson::DateTime::from_chrono(Utc::now()),
                    }
                },
            )
            .await?;
        if res.modified_count > 0 {
            tracing::info!(
                slug = slug,
                modified = res.modified_count,
                "Migrated catalog service to declarative token_exchange auth"
            );
        }
    }

    // #274 migration: api-telegram-bot was originally seeded as a
    // provider-managed service (`auth_method = "none"` + a
    // ServiceProviderRequirement with `injection_method = "path"`). The
    // streamlined `/keys` flow stores the user's bot token on `UserApiKey`,
    // not `UserProviderToken`, so the stale requirement made the proxy ask
    // for a provider connection and ignored the direct credential. Move the
    // catalog row and any existing user service rows to direct path auth, and
    // remove the requirement so delegated provider lookup no longer runs.
    let telegram_services: Vec<DownstreamService> = service_col
        .find(doc! { "slug": "api-telegram-bot", "created_by": "system" })
        .await?
        .try_collect()
        .await?;
    let telegram_service_ids: Vec<String> =
        telegram_services.iter().map(|svc| svc.id.clone()).collect();

    if !telegram_service_ids.is_empty() {
        let now = Utc::now();
        let res = service_col
            .update_many(
                doc! {
                    "_id": { "$in": &telegram_service_ids },
                    "$or": [
                        { "auth_method": { "$ne": "path" } },
                        { "auth_key_name": { "$ne": "bot" } },
                    ],
                },
                doc! {
                    "$set": {
                        "auth_method": "path",
                        "auth_key_name": "bot",
                        "updated_at": bson::DateTime::from_chrono(now),
                    }
                },
            )
            .await?;
        if res.modified_count > 0 {
            tracing::info!(
                modified = res.modified_count,
                "Migrated Telegram Bot catalog service to direct path auth"
            );
        }

        let req_res = req_col
            .delete_many(doc! { "service_id": { "$in": &telegram_service_ids } })
            .await?;
        if req_res.deleted_count > 0 {
            tracing::info!(
                deleted = req_res.deleted_count,
                "Removed stale Telegram Bot provider requirements"
            );
        }

        let user_res = crate::services::service_history::collection::<mongodb::bson::Document>(
            db,
            USER_SERVICES,
        )
        .update_many(
            doc! {
                "catalog_service_id": { "$in": &telegram_service_ids },
                "auth_method": { "$ne": "path" },
            },
            doc! {
                "$set": {
                    "auth_method": "path",
                    "auth_key_name": "bot",
                    "updated_at": bson::DateTime::from_chrono(now),
                }
            },
        )
        .await?;
        if user_res.modified_count > 0 {
            tracing::info!(
                modified = user_res.modified_count,
                "Migrated Telegram Bot user services to direct path auth"
            );
        }
    }

    // Migration: llm-google-ai was originally seeded with query-param auth
    // (`?key=<api_key>`), which leaks into downstream access logs and
    // Referer headers. Flip the catalog row to Google's recommended
    // `x-goog-api-key` header instead. Strict filter on the original
    // seeded values so any admin customization is left alone. Existing
    // `UserService` rows are snapshots copied from the catalog at
    // provision time and are intentionally not touched -- the proxy reads
    // `auth_method` from those snapshots, so current users keep working
    // exactly as they do today. Only new auto-provisions pick up the
    // header method. The legacy delegated path reads the catalog live, so
    // it flips on the next proxy call; Gemini accepts both methods, so
    // there is no observable change downstream.
    let res = service_col
        .update_one(
            doc! {
                "slug": "llm-google-ai",
                "created_by": "system",
                "auth_method": "query",
                "auth_key_name": "key",
            },
            doc! {
                "$set": {
                    "auth_method": "header",
                    "auth_key_name": "x-goog-api-key",
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                }
            },
        )
        .await?;
    if res.modified_count > 0 {
        tracing::info!("Migrated llm-google-ai catalog to x-goog-api-key header auth");
    }

    let mut migrated_count: u32 = 0;
    for seed in DEFAULT_SERVICE_SEEDS {
        let Some(new_description) = seed.description else {
            continue;
        };

        // Find the existing service by slug
        let Some(existing) = service_col
            .find_one(doc! { "slug": seed.service_slug })
            .await?
        else {
            continue;
        };

        // Only overwrite if the description looks auto-generated, empty,
        // or matches a known stale seed value we previously shipped.
        let is_safe_to_overwrite = match existing.description.as_deref() {
            None | Some("") => true,
            Some(d) => {
                d.ends_with(AUTO_PROXY_SUFFIX)
                    || d.ends_with(AUTO_GATEWAY_SUFFIX)
                    || STALE_SEED_DESCRIPTIONS.contains(&d)
            }
        };

        if !is_safe_to_overwrite {
            continue;
        }

        // Skip if both name and description already match (no-op update)
        if existing.name == seed.service_name
            && existing.description.as_deref() == Some(new_description)
        {
            continue;
        }

        service_col
            .update_one(
                doc! { "_id": &existing.id },
                doc! {
                    "$set": {
                        "name": seed.service_name,
                        "description": new_description,
                        "updated_at": bson::DateTime::from_chrono(Utc::now()),
                    }
                },
            )
            .await?;

        tracing::info!(
            slug = seed.service_slug,
            "Migrated catalog service name + description to current seed"
        );
        migrated_count += 1;
    }

    if migrated_count > 0 {
        tracing::info!(
            count = migrated_count,
            "Catalog service description migration complete"
        );
    }

    // NyxID#778: the gcp-cloud-billing / gcp-bigquery-billing catalog entries
    // (and their gcp-billing / gcp-bigquery providers) were superseded by
    // the generic `api-google-cloud` + `google-cloud` OAuth flow. The seed
    // code for these was removed, but pre-existing rows from earlier
    // deployments remain in MongoDB -- both admin catalog rows AND user-
    // owned rows that were auto-provisioned from those catalog slugs.
    //
    // Auth method `gcp_service_account` is gone from the proxy, so any
    // surviving UserService row is dead: it cannot route a request and
    // its stored SA JSON (on the linked UserApiKey) is meaningless. Keep
    // them around and we leak credentials into perpetuity. Cascade-delete:
    //
    //   AgentServiceBinding ─┐
    //   UserService ─────────┤── (UserEndpoint / UserApiKey if not still
    //                             referenced by another remaining service)
    //   UserProviderToken ─┐
    //   UserProviderCreds ─┤── by provider_config_id IN <removed>
    //   ServiceProviderRequirement (by either side)
    //   DownstreamService / ProviderConfig
    //
    // Affected users re-add via `api-google-cloud --oauth ...`.
    cleanup_legacy_gcp_sa_data(db, &service_col, &provider_col, &req_col).await?;

    Ok(())
}

/// One-shot cascade cleanup for NyxID#778. See the call site above for the
/// dependency tree. After the first run on a deployment with legacy GCP
/// rows, every subsequent invocation is a no-op (every query returns empty).
async fn cleanup_legacy_gcp_sa_data(
    db: &mongodb::Database,
    service_col: &mongodb::Collection<DownstreamService>,
    provider_col: &mongodb::Collection<ProviderConfig>,
    req_col: &mongodb::Collection<ServiceProviderRequirement>,
) -> AppResult<()> {
    const REMOVED_SERVICE_SLUGS: &[&str] = &["gcp-cloud-billing", "gcp-bigquery-billing"];
    const REMOVED_PROVIDER_SLUGS: &[&str] = &["gcp-billing", "gcp-bigquery"];

    let service_ids: Vec<String> = service_col
        .find(doc! { "slug": { "$in": REMOVED_SERVICE_SLUGS } })
        .await?
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .map(|s| s.id)
        .collect();

    let provider_ids: Vec<String> = provider_col
        .find(doc! { "slug": { "$in": REMOVED_PROVIDER_SLUGS } })
        .await?
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .map(|p| p.id)
        .collect();

    // Cascade-delete user-owned rows tied to the removed catalog slugs.
    let user_service_col =
        crate::services::service_history::collection::<UserService>(db, USER_SERVICES);
    let user_services: Vec<UserService> = user_service_col
        .find(doc! { "slug": { "$in": REMOVED_SERVICE_SLUGS } })
        .await?
        .try_collect()
        .await?;

    let user_service_ids: Vec<String> = user_services.iter().map(|s| s.id.clone()).collect();
    let touched_endpoint_ids: Vec<String> = user_services
        .iter()
        .map(|s| s.endpoint_id.clone())
        .collect();
    let touched_api_key_ids: Vec<String> = user_services
        .iter()
        .filter_map(|s| s.api_key_id.clone())
        .collect();

    let agent_bindings_removed = if user_service_ids.is_empty() {
        0
    } else {
        db.collection::<mongodb::bson::Document>(AGENT_SERVICE_BINDINGS)
            .delete_many(doc! { "user_service_id": { "$in": &user_service_ids } })
            .await?
            .deleted_count
    };

    let user_services_removed = if user_service_ids.is_empty() {
        0
    } else {
        user_service_col
            .delete_many(doc! { "_id": { "$in": &user_service_ids } })
            .await?
            .deleted_count
    };

    // Only delete endpoints / api keys that aren't still referenced by
    // some other UserService row. Matches the cascade pattern in
    // `unified_key_service::cleanup_orphan_endpoints_for_user`.
    let user_endpoints_removed =
        delete_unreferenced(db, USER_ENDPOINTS, "endpoint_id", &touched_endpoint_ids).await?;
    let user_api_keys_removed =
        delete_unreferenced(db, USER_API_KEYS, "api_key_id", &touched_api_key_ids).await?;

    let user_provider_tokens_removed = if provider_ids.is_empty() {
        0
    } else {
        db.collection::<mongodb::bson::Document>(USER_PROVIDER_TOKENS)
            .delete_many(doc! { "provider_config_id": { "$in": &provider_ids } })
            .await?
            .deleted_count
    };

    let user_provider_creds_removed = if provider_ids.is_empty() {
        0
    } else {
        db.collection::<mongodb::bson::Document>(USER_PROVIDER_CREDENTIALS)
            .delete_many(doc! { "provider_config_id": { "$in": &provider_ids } })
            .await?
            .deleted_count
    };

    let mut requirement_query = doc! {};
    if !service_ids.is_empty() {
        requirement_query.insert("service_id", doc! { "$in": &service_ids });
    }
    if !provider_ids.is_empty() {
        let provider_clause = doc! { "provider_config_id": { "$in": &provider_ids } };
        if requirement_query.is_empty() {
            requirement_query = provider_clause;
        } else {
            requirement_query = doc! { "$or": [requirement_query, provider_clause] };
        }
    }
    let requirements_removed = if requirement_query.is_empty() {
        0
    } else {
        req_col.delete_many(requirement_query).await?.deleted_count
    };

    let services_removed = if service_ids.is_empty() {
        0
    } else {
        service_col
            .delete_many(doc! { "_id": { "$in": &service_ids } })
            .await?
            .deleted_count
    };

    let providers_removed = if provider_ids.is_empty() {
        0
    } else {
        provider_col
            .delete_many(doc! { "_id": { "$in": &provider_ids } })
            .await?
            .deleted_count
    };

    let nothing_to_do = services_removed == 0
        && providers_removed == 0
        && user_services_removed == 0
        && agent_bindings_removed == 0
        && user_endpoints_removed == 0
        && user_api_keys_removed == 0
        && user_provider_tokens_removed == 0
        && user_provider_creds_removed == 0
        && requirements_removed == 0;
    if nothing_to_do {
        return Ok(());
    }

    tracing::info!(
        services_removed,
        providers_removed,
        requirements_removed,
        user_services_removed,
        agent_bindings_removed,
        user_endpoints_removed,
        user_api_keys_removed,
        user_provider_tokens_removed,
        user_provider_creds_removed,
        service_slugs = ?REMOVED_SERVICE_SLUGS,
        provider_slugs = ?REMOVED_PROVIDER_SLUGS,
        "NyxID#778: cascade-removed legacy GCP service-account data \
         (superseded by api-google-cloud + google-cloud OAuth)"
    );

    Ok(())
}

/// Delete rows from `collection` whose `_id` is in `candidate_ids` *and*
/// no surviving `user_services` row still references that id via the
/// `referencing_field` foreign key. Returns the number deleted.
async fn delete_unreferenced(
    db: &mongodb::Database,
    collection: &str,
    referencing_field: &str,
    candidate_ids: &[String],
) -> AppResult<u64> {
    if candidate_ids.is_empty() {
        return Ok(0);
    }
    let still_referenced: std::collections::HashSet<String> =
        crate::services::service_history::collection::<mongodb::bson::Document>(db, USER_SERVICES)
            .distinct(
                referencing_field,
                doc! { referencing_field: { "$in": candidate_ids } },
            )
            .await?
            .into_iter()
            .filter_map(|b| b.as_str().map(str::to_string))
            .collect();
    let orphaned: Vec<&String> = candidate_ids
        .iter()
        .filter(|id| !still_referenced.contains(*id))
        .collect();
    if orphaned.is_empty() {
        return Ok(0);
    }
    Ok(
        crate::services::service_history::collection::<mongodb::bson::Document>(db, collection)
            .delete_many(doc! { "_id": { "$in": &orphaned } })
            .await?
            .deleted_count,
    )
}

/// Input for OAuth2 provider configuration fields.
pub struct OAuthProviderInput {
    pub authorization_url: String,
    pub token_url: String,
    pub revocation_url: Option<String>,
    pub default_scopes: Option<Vec<String>>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub supports_pkce: bool,
}

/// Input for device_code provider configuration fields (RFC 8628 Device Authorization Grant).
pub struct DeviceCodeProviderInput {
    pub authorization_url: String,
    pub token_url: String,
    pub device_code_url: String,
    pub device_token_url: String,
    pub device_verification_url: Option<String>,
    pub hosted_callback_url: Option<String>,
    pub default_scopes: Option<Vec<String>>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub supports_pkce: bool,
}

/// Input for API key provider configuration fields.
pub struct ApiKeyProviderInput {
    pub api_key_instructions: Option<String>,
    pub api_key_url: Option<String>,
}

/// Input for Telegram Widget provider configuration fields.
pub struct TelegramWidgetProviderInput {
    pub bot_token: String,
    pub bot_username: String,
}

/// Fields that can be updated on a provider config.
#[derive(Default)]
pub struct ProviderUpdateInput {
    pub client_assertion: Option<crate::models::provider_config::ClientAssertionConfig>,
    pub client_signing_key_pem: Option<zeroize::Zeroizing<String>>,
    pub expected_signing_kid: Option<String>,

    pub apex_profile: Option<crate::models::provider_config::ApexProfile>,
    pub apex_api_key: Option<zeroize::Zeroizing<String>>,
    pub rotate_apex_signing_key: Option<bool>,
    pub retire_apex_previous_keys: Option<bool>,
    pub token_request_encoding: Option<String>,
    pub oauth_request_headers: Option<HashMap<String, String>>,
    pub supports_oauth_scopes: Option<bool>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub is_active: Option<bool>,
    pub authorization_url: Option<String>,
    pub token_url: Option<String>,
    pub revocation_url: Option<String>,
    pub revocation: Option<Option<RevocationConfig>>,
    pub default_scopes: Option<Vec<String>>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub supports_pkce: Option<bool>,
    pub authorization_nonce_required: Option<bool>,
    pub oauth_resource: Option<Option<String>>,
    pub device_code_url: Option<String>,
    pub device_token_url: Option<String>,
    pub device_verification_url: Option<String>,
    pub hosted_callback_url: Option<String>,
    pub api_key_instructions: Option<String>,
    pub api_key_url: Option<String>,
    pub icon_url: Option<String>,
    pub documentation_url: Option<String>,
    pub credential_mode: Option<String>,
    pub token_endpoint_auth_method: Option<String>,
    pub extra_auth_params: Option<HashMap<String, String>>,
    pub device_code_format: Option<String>,
    pub client_id_param_name: Option<String>,
    /// Explicitly remove the stored platform OAuth client credentials
    /// (`$unset` both ciphertext fields). The only way to clear them --
    /// omitting `client_id`/`client_secret` preserves, and empty strings
    /// are rejected. Incident-response path for a compromised connector
    /// secret (docs/ONE_CLICK_OAUTH_CONNECTORS_SPEC.md B5).
    pub clear_client_credentials: Option<bool>,
}

impl std::fmt::Debug for ProviderUpdateInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderUpdateInput")
            .field("credentials", &"[REDACTED]")
            .finish()
    }
}

/// Only fence values whose concurrent change could invalidate nonce validation.
/// Disabled URL edits may race with each other; explicit disabling needs no guard.
fn authorization_nonce_update_guard(
    existing: &ProviderConfig,
    updates: &ProviderUpdateInput,
) -> Option<bson::Document> {
    if existing.provider_type != "oauth2"
        || updates.authorization_nonce_required == Some(false)
        || (updates.authorization_nonce_required.is_none()
            && updates.authorization_url.is_none()
            && updates.client_id_param_name.is_none())
    {
        return None;
    }
    let mut guard = doc! {
        "authorization_nonce_required": if existing.authorization_nonce_required {
            bson::Bson::Boolean(true)
        } else {
            bson::Bson::Document(doc! { "$ne": true })
        },
    };
    if updates
        .authorization_nonce_required
        .unwrap_or(existing.authorization_nonce_required)
    {
        // Compare actual fields as well as updated_at: BSON clocks have ms precision.
        guard.insert("authorization_url", existing.authorization_url.as_deref());
        guard.insert(
            "client_id_param_name",
            existing.client_id_param_name.as_deref(),
        );
    }
    Some(guard)
}

/// Create a new provider configuration. Admin only.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub async fn create_provider(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    name: &str,
    slug: &str,
    provider_type: &str,
    credential_mode: &str,
    token_endpoint_auth_method: &str,
    oauth_config: Option<OAuthProviderInput>,
    api_key_config: Option<ApiKeyProviderInput>,
    device_code_config: Option<DeviceCodeProviderInput>,
    telegram_widget_config: Option<TelegramWidgetProviderInput>,
    description: Option<&str>,
    icon_url: Option<&str>,
    documentation_url: Option<&str>,
    created_by: &str,
    extra_auth_params: Option<HashMap<String, String>>,
    device_code_format: Option<&str>,
    client_id_param_name: Option<&str>,
) -> AppResult<ProviderConfig> {
    create_provider_with_revocation(
        db,
        encryption_keys,
        name,
        slug,
        provider_type,
        credential_mode,
        token_endpoint_auth_method,
        oauth_config,
        api_key_config,
        device_code_config,
        telegram_widget_config,
        description,
        icon_url,
        documentation_url,
        created_by,
        extra_auth_params,
        device_code_format,
        client_id_param_name,
        None,
        None,
        HashMap::new(),
        true,
        false,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn create_provider_with_revocation(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    name: &str,
    slug: &str,
    provider_type: &str,
    credential_mode: &str,
    token_endpoint_auth_method: &str,
    oauth_config: Option<OAuthProviderInput>,
    api_key_config: Option<ApiKeyProviderInput>,
    device_code_config: Option<DeviceCodeProviderInput>,
    telegram_widget_config: Option<TelegramWidgetProviderInput>,
    description: Option<&str>,
    icon_url: Option<&str>,
    documentation_url: Option<&str>,
    created_by: &str,
    extra_auth_params: Option<HashMap<String, String>>,
    device_code_format: Option<&str>,
    client_id_param_name: Option<&str>,
    revocation: Option<RevocationConfig>,
    token_request_encoding: Option<String>,
    oauth_request_headers: HashMap<String, String>,
    supports_oauth_scopes: bool,
    authorization_nonce_required: bool,
    oauth_resource: Option<String>,
) -> AppResult<ProviderConfig> {
    let oauth_resource = oauth_resource
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    super::oauth_flow::validate_oauth_resource_config(
        provider_type,
        slug,
        oauth_resource.as_deref(),
        oauth_config
            .as_ref()
            .map(|config| config.authorization_url.as_str()),
        extra_auth_params.as_ref(),
        client_id_param_name,
    )?;
    if authorization_nonce_required && provider_type != "oauth2" {
        return Err(AppError::ValidationError(
            "authorization_nonce_required is only supported for hosted oauth2 providers"
                .to_string(),
        ));
    }
    if super::oauth_client_auth::ClientAuthMethod::parse(token_endpoint_auth_method)?
        == super::oauth_client_auth::ClientAuthMethod::PrivateKeyJwt
    {
        return Err(AppError::ValidationError(
            "Configure signed client authentication through a validated managed profile update"
                .into(),
        ));
    }
    if provider_type == "oauth2" {
        super::oauth_flow::validate_authorization_nonce_config(
            authorization_nonce_required,
            oauth_config
                .as_ref()
                .map(|config| config.authorization_url.as_str()),
            client_id_param_name,
        )?;
    }
    validate_oauth_request_options(
        token_request_encoding.as_deref(),
        Some(&oauth_request_headers),
    )?;
    super::oauth_flow::validate_client_authentication(
        provider_type,
        token_endpoint_auth_method,
        oauth_config
            .as_ref()
            .is_some_and(|oauth| oauth.supports_pkce),
        oauth_config
            .as_ref()
            .is_some_and(|oauth| oauth.client_secret.is_some()),
    )?;
    if token_endpoint_auth_method == "none" && !matches!(credential_mode, "admin" | "both") {
        return Err(AppError::ValidationError(
            "Public OAuth clients require admin or both credential mode".into(),
        ));
    }
    if token_endpoint_auth_method == "none"
        && credential_mode == "admin"
        && !oauth_config
            .as_ref()
            .and_then(|oauth| oauth.client_id.as_ref())
            .is_some_and(|id| !id.trim().is_empty())
    {
        return Err(AppError::ValidationError(
            "Public OAuth clients require a nonempty client ID".into(),
        ));
    }
    let valid_types = ["oauth2", "api_key", "device_code", "telegram_widget"];
    if !valid_types.contains(&provider_type) {
        return Err(AppError::ValidationError(format!(
            "provider_type must be one of: {}",
            valid_types.join(", ")
        )));
    }
    let valid_modes = ["admin", "user", "both"];
    if !valid_modes.contains(&credential_mode) {
        return Err(AppError::ValidationError(format!(
            "credential_mode must be one of: {}",
            valid_modes.join(", ")
        )));
    }
    if provider_type == "telegram_widget" && credential_mode != "admin" {
        return Err(AppError::ValidationError(
            "telegram_widget providers only support credential_mode=admin".to_string(),
        ));
    }
    if provider_type == "api_key" && credential_mode != "admin" {
        return Err(AppError::ValidationError(
            "credential_mode only applies to oauth2/device_code providers; omit it or set \"admin\" for api_key providers".to_string(),
        ));
    }
    let revocation = match (revocation, oauth_config.as_ref()) {
        (Some(revocation), _) => Some(revocation),
        (None, Some(oauth)) => oauth.revocation_url.as_ref().map(|url| RevocationConfig {
            effect_scope: None,
            request_encoding: "form".to_string(),
            style: "rfc7009".to_string(),
            url: url.clone(),
            auth: "inherit".to_string(),
            revokes_grant: false,
        }),
        (None, None) => None,
    };
    if let Some(config) = revocation.as_ref() {
        validate_revocation_config(provider_type, config).await?;
    }

    // Check slug uniqueness
    let existing = db
        .collection::<ProviderConfig>(COLLECTION_NAME)
        .find_one(doc! { "slug": slug })
        .await?;

    if existing.is_some() {
        return Err(AppError::Conflict(
            "A provider with this slug already exists".to_string(),
        ));
    }

    let id = Uuid::new_v4().to_string();
    let now = Utc::now();

    // Reject empty/whitespace client credentials on create, matching the
    // update path (B5). An accidental "" must not become encrypted emptiness
    // that later reads as `has_platform_oauth_credentials = true`.
    fn encrypt_nonempty_credential(value: Option<&String>) -> AppResult<Option<&str>> {
        match value {
            Some(v) if v.trim().is_empty() => Err(AppError::ValidationError(
                "OAuth client_id / client_secret must not be empty".to_string(),
            )),
            Some(v) => Ok(Some(v.trim())),
            None => Ok(None),
        }
    }

    // Encrypt OAuth credentials if provided
    let (client_id_enc, client_secret_enc) = if let Some(ref oauth) = oauth_config {
        let cid = match encrypt_nonempty_credential(oauth.client_id.as_ref())? {
            Some(value) => Some(
                super::credential_record_service::encrypt(
                    encryption_keys,
                    COLLECTION_NAME,
                    &id,
                    super::credential_record_service::PLATFORM_OWNER,
                    "client_id_encrypted",
                    value.as_bytes(),
                )
                .await?,
            ),
            None => None,
        };
        let csec = match encrypt_nonempty_credential(oauth.client_secret.as_ref())? {
            Some(value) => Some(
                super::credential_record_service::encrypt(
                    encryption_keys,
                    COLLECTION_NAME,
                    &id,
                    super::credential_record_service::PLATFORM_OWNER,
                    "client_secret_encrypted",
                    value.as_bytes(),
                )
                .await?,
            ),
            None => None,
        };
        (cid, csec)
    } else if let Some(ref dc) = device_code_config {
        let cid = match encrypt_nonempty_credential(dc.client_id.as_ref())? {
            Some(value) => Some(
                super::credential_record_service::encrypt(
                    encryption_keys,
                    COLLECTION_NAME,
                    &id,
                    super::credential_record_service::PLATFORM_OWNER,
                    "client_id_encrypted",
                    value.as_bytes(),
                )
                .await?,
            ),
            None => None,
        };
        let csec = match encrypt_nonempty_credential(dc.client_secret.as_ref())? {
            Some(value) => Some(
                super::credential_record_service::encrypt(
                    encryption_keys,
                    COLLECTION_NAME,
                    &id,
                    super::credential_record_service::PLATFORM_OWNER,
                    "client_secret_encrypted",
                    value.as_bytes(),
                )
                .await?,
            ),
            None => None,
        };
        (cid, csec)
    } else if let Some(ref tw) = telegram_widget_config {
        let bot_token = normalize_telegram_bot_token(&tw.bot_token)?;
        let csec = super::credential_record_service::encrypt(
            encryption_keys,
            COLLECTION_NAME,
            &id,
            super::credential_record_service::PLATFORM_OWNER,
            "client_secret_encrypted",
            bot_token.as_bytes(),
        )
        .await?;
        (None, Some(csec))
    } else {
        (None, None)
    };
    let normalized_client_id_param_name = if let Some(ref tw) = telegram_widget_config {
        Some(normalize_telegram_bot_username(&tw.bot_username)?)
    } else {
        client_id_param_name.map(String::from)
    };

    let has_admin_revocation = revocation.is_some();
    let mut versions = std::collections::BTreeMap::new();
    if client_id_enc.is_some() {
        super::credential_record_service::mark_version(
            &mut versions,
            encryption_keys,
            "client_id_encrypted",
        );
    }
    if client_secret_enc.is_some() {
        super::credential_record_service::mark_version(
            &mut versions,
            encryption_keys,
            "client_secret_encrypted",
        );
    }
    let provider = ProviderConfig {
        apex_profile: None,
        client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: versions,
        id: id.clone(),
        slug: slug.to_string(),
        name: name.to_string(),
        description: description.map(String::from),
        provider_type: provider_type.to_string(),
        authorization_url: oauth_config
            .as_ref()
            .map(|o| o.authorization_url.clone())
            .or_else(|| {
                device_code_config
                    .as_ref()
                    .map(|d| d.authorization_url.clone())
            }),
        token_url: oauth_config
            .as_ref()
            .map(|o| o.token_url.clone())
            .or_else(|| device_code_config.as_ref().map(|d| d.token_url.clone())),
        revocation_url: revocation
            .as_ref()
            .and_then(|config| (config.style == "rfc7009").then(|| config.url.clone())),
        revocation,
        default_scopes: oauth_config
            .as_ref()
            .and_then(|o| o.default_scopes.clone())
            .or_else(|| {
                device_code_config
                    .as_ref()
                    .and_then(|d| d.default_scopes.clone())
            }),
        client_id_encrypted: client_id_enc,
        client_secret_encrypted: client_secret_enc,
        supports_pkce: oauth_config.as_ref().is_some_and(|o| o.supports_pkce)
            || device_code_config.as_ref().is_some_and(|d| d.supports_pkce),
        device_code_url: device_code_config
            .as_ref()
            .map(|d| d.device_code_url.clone()),
        device_token_url: device_code_config
            .as_ref()
            .map(|d| d.device_token_url.clone()),
        device_verification_url: device_code_config
            .as_ref()
            .and_then(|d| d.device_verification_url.clone()),
        hosted_callback_url: device_code_config
            .as_ref()
            .and_then(|d| d.hosted_callback_url.clone()),
        api_key_instructions: api_key_config
            .as_ref()
            .and_then(|a| a.api_key_instructions.clone()),
        api_key_url: api_key_config.as_ref().and_then(|a| a.api_key_url.clone()),
        icon_url: icon_url.map(String::from),
        documentation_url: documentation_url.map(String::from),
        is_active: true,
        credential_mode: credential_mode.to_string(),
        token_endpoint_auth_method: token_endpoint_auth_method.to_string(),
        token_request_encoding,
        oauth_request_headers,
        supports_oauth_scopes,
        extra_auth_params,
        device_code_format: device_code_format.unwrap_or("rfc8628").to_string(),
        client_id_param_name: normalized_client_id_param_name,
        authorization_nonce_required,
        oauth_resource,
        requires_gateway_url: false,
        created_by: created_by.to_string(),
        revocation_seed_version: i32::from(has_admin_revocation),
        created_at: now,
        updated_at: now,
    };

    db.collection::<ProviderConfig>(COLLECTION_NAME)
        .insert_one(&provider)
        .await?;

    tracing::info!(provider_id = %id, slug = %slug, "Provider config created");

    Ok(provider)
}

/// List all active providers (visible to all authenticated users).
pub async fn list_providers(db: &mongodb::Database) -> AppResult<Vec<ProviderConfig>> {
    list_providers_filtered(db, doc! {"is_active": true}).await
}

pub async fn list_providers_filtered(
    db: &mongodb::Database,
    filter: bson::Document,
) -> AppResult<Vec<ProviderConfig>> {
    let providers: Vec<ProviderConfig> = db
        .collection::<ProviderConfig>(COLLECTION_NAME)
        .find(filter)
        .sort(doc! { "name": 1 })
        .await?
        .try_collect()
        .await?;

    Ok(providers)
}

/// Get a single provider by ID.
pub async fn get_provider(db: &mongodb::Database, provider_id: &str) -> AppResult<ProviderConfig> {
    db.collection::<ProviderConfig>(COLLECTION_NAME)
        .find_one(doc! { "_id": provider_id })
        .await?
        .ok_or_else(|| AppError::NotFound("Provider not found".to_string()))
}

/// Raw storage observation used to bind a permission check to its eventual write.
pub(crate) async fn observe_provider(
    db: &mongodb::Database,
    provider_id: &str,
) -> AppResult<(ProviderConfig, bson::Document)> {
    let raw = db
        .collection::<bson::Document>(COLLECTION_NAME)
        .find_one(doc! {"_id": provider_id})
        .await?
        .ok_or_else(|| AppError::NotFound("Provider not found".into()))?;
    let provider = bson::from_document(raw.clone())
        .map_err(|_| AppError::Internal("Invalid provider credential storage".into()))?;
    Ok((provider, raw))
}

/// Get a single provider by slug.
#[allow(dead_code)]
pub async fn get_provider_by_slug(db: &mongodb::Database, slug: &str) -> AppResult<ProviderConfig> {
    db.collection::<ProviderConfig>(COLLECTION_NAME)
        .find_one(doc! { "slug": slug })
        .await?
        .ok_or_else(|| AppError::NotFound("Provider not found".to_string()))
}

/// Update provider configuration. Admin only.
///
/// Uses `find_one_and_update` with `ReturnDocument::After` to avoid an
/// extra read query (CR-14).
pub async fn update_provider(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    provider_id: &str,
    updates: ProviderUpdateInput,
) -> AppResult<ProviderConfig> {
    update_provider_if_unchanged(db, encryption_keys, provider_id, updates, None).await
}

/// Timestamp guard for internal compatibility callers. A mismatch is a Conflict.
/// Permission-checked writes use `update_provider_if_observed` to bind the exact
/// raw authorization snapshot, including changes within one timestamp tick.
pub async fn update_provider_if_unchanged(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    provider_id: &str,
    updates: ProviderUpdateInput,
    observed_updated_at: Option<DateTime<Utc>>,
) -> AppResult<ProviderConfig> {
    update_provider_with_observation(
        db,
        encryption_keys,
        provider_id,
        updates,
        observed_updated_at,
        None,
    )
    .await
}

/// A permission decision made from this exact record cannot cross activation or same-tick edits.
pub(crate) async fn update_provider_if_observed(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    provider_id: &str,
    updates: ProviderUpdateInput,
    authorized_snapshot: bson::Document,
) -> AppResult<ProviderConfig> {
    update_provider_with_observation(
        db,
        encryption_keys,
        provider_id,
        updates,
        None,
        Some(authorized_snapshot),
    )
    .await
}

async fn update_provider_with_observation(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    provider_id: &str,
    updates: ProviderUpdateInput,
    observed_updated_at: Option<DateTime<Utc>>,
    authorized_snapshot: Option<bson::Document>,
) -> AppResult<ProviderConfig> {
    let (existing, observed_raw) = observe_provider(db, provider_id).await?;
    if authorized_snapshot
        .as_ref()
        .is_some_and(|authorized| authorized != &observed_raw)
    {
        return Err(AppError::Conflict(
            "The provider changed while this update was being checked; reload and try again".into(),
        ));
    }
    if observed_updated_at.is_some_and(|observed| observed != existing.updated_at) {
        return Err(AppError::Conflict(
            "The provider changed while this update was being checked; reload and try again"
                .to_string(),
        ));
    }
    if existing.provider_type == "telegram_widget"
        && let Some(ref mode) = updates.credential_mode
        && mode != "admin"
    {
        return Err(AppError::ValidationError(
            "telegram_widget providers only support credential_mode=admin".to_string(),
        ));
    }
    if existing.provider_type == "api_key"
        && let Some(ref mode) = updates.credential_mode
        && mode != "admin"
    {
        return Err(AppError::ValidationError(
            "credential_mode only applies to oauth2/device_code providers; omit it or set \"admin\" for api_key providers".to_string(),
        ));
    }
    if updates.authorization_nonce_required == Some(true) && existing.provider_type != "oauth2" {
        return Err(AppError::ValidationError(
            "authorization_nonce_required is only supported for hosted oauth2 providers"
                .to_string(),
        ));
    }
    if existing.provider_type == "oauth2" {
        super::oauth_flow::validate_authorization_nonce_config(
            updates
                .authorization_nonce_required
                .unwrap_or(existing.authorization_nonce_required),
            updates
                .authorization_url
                .as_deref()
                .or(existing.authorization_url.as_deref()),
            updates
                .client_id_param_name
                .as_deref()
                .or(existing.client_id_param_name.as_deref()),
        )?;
    }
    let resource_update = updates.oauth_resource.as_ref().map(|value| {
        value
            .as_ref()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    });
    let resource = resource_update.as_ref().unwrap_or(&existing.oauth_resource);
    super::oauth_flow::validate_oauth_resource_config(
        &existing.provider_type,
        &existing.slug,
        resource.as_deref(),
        updates
            .authorization_url
            .as_deref()
            .or(existing.authorization_url.as_deref()),
        updates
            .extra_auth_params
            .as_ref()
            .or(existing.extra_auth_params.as_ref()),
        updates
            .client_id_param_name
            .as_deref()
            .or(existing.client_id_param_name.as_deref()),
    )?;
    let revocation_update = match updates.revocation.clone() {
        Some(explicit) => Some(explicit),
        None => updates.revocation_url.as_ref().map(|url| {
            Some(RevocationConfig {
                effect_scope: None,
                url: url.clone(),
                ..existing
                    .revocation
                    .clone()
                    .unwrap_or_else(|| RevocationConfig {
                        effect_scope: None,
                        request_encoding: "form".to_string(),
                        style: "rfc7009".to_string(),
                        url: url.clone(),
                        auth: "inherit".to_string(),
                        revokes_grant: false,
                    })
            })
        }),
    };
    if matches!(
        existing.provider_type.as_str(),
        "api_key" | "telegram_widget"
    ) && revocation_update.is_some()
    {
        return Err(AppError::ValidationError(
            "revocation is only supported for oauth2 and device_code providers".to_string(),
        ));
    }
    if let Some(Some(config)) = revocation_update.as_ref() {
        validate_revocation_config(&existing.provider_type, config).await?;
    }

    // Platform-credential hygiene (spec B5): reject empty values (an
    // accidental "" must not become encrypted emptiness that reads as
    // "configured"), require the oauth2 pair together, and make clearing an
    // explicit, separate operation.
    let clearing_credentials = updates.clear_client_credentials == Some(true);
    if clearing_credentials && (updates.client_id.is_some() || updates.client_secret.is_some()) {
        return Err(AppError::ValidationError(
            "clear_client_credentials cannot be combined with client_id/client_secret".to_string(),
        ));
    }
    if let Some(ref cid) = updates.client_id
        && cid.trim().is_empty()
    {
        return Err(AppError::ValidationError(
            "client_id must not be empty; use clear_client_credentials to remove platform credentials".to_string(),
        ));
    }
    if let Some(ref csec) = updates.client_secret
        && csec.trim().is_empty()
    {
        return Err(AppError::ValidationError(
            "client_secret must not be empty; use clear_client_credentials to remove platform credentials".to_string(),
        ));
    }
    let effective_auth_method = updates
        .token_endpoint_auth_method
        .as_deref()
        .unwrap_or(&existing.token_endpoint_auth_method);
    let effective_pkce = updates.supports_pkce.unwrap_or(existing.supports_pkce);
    if effective_auth_method == "none"
        && !matches!(
            updates
                .credential_mode
                .as_deref()
                .unwrap_or(&existing.credential_mode),
            "admin" | "both"
        )
    {
        return Err(AppError::ValidationError(
            "Public OAuth clients require admin or both credential mode".into(),
        ));
    }
    if effective_auth_method != existing.token_endpoint_auth_method
        && (effective_auth_method == "none" || existing.token_endpoint_auth_method == "none")
        && existing.client_id_encrypted.is_some()
        && !clearing_credentials
    {
        return Err(AppError::ValidationError(
            "Clear the existing OAuth client before switching between public and confidential authentication, then configure the new client and reconnect".into(),
        ));
    }
    let effective_secret = !clearing_credentials
        && (updates.client_secret.is_some() || existing.client_secret_encrypted.is_some());
    super::oauth_flow::validate_client_authentication(
        &existing.provider_type,
        effective_auth_method,
        effective_pkce,
        effective_secret,
    )?;
    if existing.provider_type == "oauth2"
        && !matches!(effective_auth_method, "none" | "private_key_jwt")
        && !clearing_credentials
        && (updates.client_id.is_some()
            || updates.client_secret.is_some()
            || updates.token_endpoint_auth_method.is_some())
    {
        let cid_present = updates.client_id.is_some() || existing.client_id_encrypted.is_some();
        let sec_present =
            updates.client_secret.is_some() || existing.client_secret_encrypted.is_some();
        if cid_present != sec_present {
            return Err(AppError::ValidationError(
                "oauth2 platform credentials must form a client_id + client_secret pair; supply the missing half in the same request".to_string(),
            ));
        }
    }

    let now = Utc::now();
    let mut set_doc = doc! {
        "updated_at": bson::DateTime::from_chrono(now),
    };
    let mut unset_doc = doc! {};

    if let Some(ref name) = updates.name {
        set_doc.insert("name", name.as_str());
    }
    if let Some(ref desc) = updates.description {
        if desc.trim().is_empty() {
            unset_doc.insert("description", "");
        } else {
            set_doc.insert("description", desc.trim());
        }
    }
    if let Some(active) = updates.is_active {
        set_doc.insert("is_active", active);
    }
    if let Some(ref url) = updates.authorization_url {
        set_doc.insert("authorization_url", url.as_str());
    }
    if let Some(ref url) = updates.token_url {
        set_doc.insert("token_url", url.as_str());
    }
    if let Some(revocation) = revocation_update {
        set_doc.insert("revocation_seed_version", 1);
        match revocation {
            Some(config) => {
                set_doc.insert(
                    "revocation",
                    bson::to_bson(&config).map_err(|_| {
                        AppError::Internal(
                            "Failed to serialize provider revocation configuration".to_string(),
                        )
                    })?,
                );
                if config.style == "rfc7009" {
                    set_doc.insert("revocation_url", config.url);
                } else {
                    unset_doc.insert("revocation_url", "");
                }
            }
            None => {
                unset_doc.insert("revocation", "");
                unset_doc.insert("revocation_url", "");
            }
        }
    }
    if let Some(ref scopes) = updates.default_scopes {
        set_doc.insert("default_scopes", scopes);
    }
    if let Some(ref cid) = updates.client_id {
        super::credential_record_service::mark_classic_update(
            &mut set_doc,
            &mut unset_doc,
            encryption_keys,
            "client_id_encrypted",
        );
        let enc = super::credential_record_service::encrypt(
            encryption_keys,
            COLLECTION_NAME,
            provider_id,
            super::credential_record_service::PLATFORM_OWNER,
            "client_id_encrypted",
            cid.trim().as_bytes(),
        )
        .await?;
        set_doc.insert(
            "client_id_encrypted",
            bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: enc,
            },
        );
    }
    if let Some(ref csec) = updates.client_secret {
        super::credential_record_service::mark_classic_update(
            &mut set_doc,
            &mut unset_doc,
            encryption_keys,
            "client_secret_encrypted",
        );
        let secret_value = if existing.provider_type == "telegram_widget" {
            normalize_telegram_bot_token(csec)?
        } else {
            csec.trim().to_string()
        };
        let enc = super::credential_record_service::encrypt(
            encryption_keys,
            COLLECTION_NAME,
            provider_id,
            super::credential_record_service::PLATFORM_OWNER,
            "client_secret_encrypted",
            secret_value.as_bytes(),
        )
        .await?;
        set_doc.insert(
            "client_secret_encrypted",
            bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: enc,
            },
        );
    }
    if let Some(value) = resource_update {
        if let Some(value) = value {
            set_doc.insert("oauth_resource", value);
        } else {
            unset_doc.insert("oauth_resource", "");
        }
    }
    if let Some(required) = updates.authorization_nonce_required {
        set_doc.insert("authorization_nonce_required", required);
    }
    if let Some(pkce) = updates.supports_pkce {
        set_doc.insert("supports_pkce", pkce);
    }
    if let Some(ref url) = updates.device_code_url {
        if url.is_empty() {
            unset_doc.insert("device_code_url", "");
        } else {
            set_doc.insert("device_code_url", url.as_str());
        }
    }
    if let Some(ref url) = updates.device_token_url {
        if url.is_empty() {
            unset_doc.insert("device_token_url", "");
        } else {
            set_doc.insert("device_token_url", url.as_str());
        }
    }
    if let Some(ref url) = updates.device_verification_url {
        if url.is_empty() {
            unset_doc.insert("device_verification_url", "");
        } else {
            set_doc.insert("device_verification_url", url.as_str());
        }
    }
    if let Some(ref url) = updates.hosted_callback_url {
        if url.is_empty() {
            unset_doc.insert("hosted_callback_url", "");
        } else {
            set_doc.insert("hosted_callback_url", url.as_str());
        }
    }
    if let Some(ref instr) = updates.api_key_instructions {
        if instr.trim().is_empty() {
            unset_doc.insert("api_key_instructions", "");
        } else {
            set_doc.insert("api_key_instructions", instr.trim());
        }
    }
    if let Some(ref url) = updates.api_key_url {
        if url.trim().is_empty() {
            unset_doc.insert("api_key_url", "");
        } else {
            set_doc.insert("api_key_url", url.trim());
        }
    }
    if let Some(ref url) = updates.icon_url {
        if url.trim().is_empty() {
            unset_doc.insert("icon_url", "");
        } else {
            set_doc.insert("icon_url", url.trim());
        }
    }
    if let Some(ref url) = updates.documentation_url {
        if url.trim().is_empty() {
            unset_doc.insert("documentation_url", "");
        } else {
            set_doc.insert("documentation_url", url.trim());
        }
    }
    if let Some(ref mode) = updates.credential_mode {
        let valid_modes = ["admin", "user", "both"];
        if !valid_modes.contains(&mode.as_str()) {
            return Err(AppError::ValidationError(format!(
                "credential_mode must be one of: {}",
                valid_modes.join(", ")
            )));
        }
        set_doc.insert("credential_mode", mode.as_str());
    }

    if let Some(ref method) = updates.token_endpoint_auth_method {
        super::oauth_client_auth::ClientAuthMethod::parse(method)?;
        set_doc.insert("token_endpoint_auth_method", method.as_str());
    }
    validate_oauth_request_options(
        updates.token_request_encoding.as_deref(),
        updates.oauth_request_headers.as_ref(),
    )?;
    if let Some(ref encoding) = updates.token_request_encoding {
        set_doc.insert("token_request_encoding", encoding);
    }
    if let Some(ref headers) = updates.oauth_request_headers {
        set_doc.insert(
            "oauth_request_headers",
            headers
                .iter()
                .map(|(key, value)| (key.clone(), bson::Bson::String(value.clone())))
                .collect::<bson::Document>(),
        );
    }
    if let Some(supported) = updates.supports_oauth_scopes {
        set_doc.insert("supports_oauth_scopes", supported);
    }

    if let Some(ref params) = updates.extra_auth_params {
        set_doc.insert(
            "extra_auth_params",
            bson::to_bson(params).unwrap_or(bson::Bson::Null),
        );
    }
    if let Some(ref format) = updates.device_code_format {
        let valid_formats = ["rfc8628", "openai"];
        if !valid_formats.contains(&format.as_str()) {
            return Err(AppError::ValidationError(
                "device_code_format must be 'rfc8628' or 'openai'".to_string(),
            ));
        }
        set_doc.insert("device_code_format", format.as_str());
    }
    if let Some(ref name) = updates.client_id_param_name {
        let value = if existing.provider_type == "telegram_widget" {
            normalize_telegram_bot_username(name)?
        } else {
            name.clone()
        };
        if value.trim().is_empty() {
            unset_doc.insert("client_id_param_name", "");
        } else {
            set_doc.insert("client_id_param_name", value.trim());
        }
    }

    super::apex_oauth_service::configure_update(
        db,
        encryption_keys,
        &existing,
        &updates,
        &mut set_doc,
        &mut unset_doc,
    )
    .await?;
    if clearing_credentials {
        unset_doc.insert("client_signing_key_encrypted", "");
        unset_doc.insert("apex_api_key_encrypted", "");
        unset_doc.insert("secret_context_versions.client_signing_key_encrypted", "");
        unset_doc.insert("secret_context_versions.apex_api_key_encrypted", "");
        unset_doc.insert("client_id_encrypted", "");
        unset_doc.insert("client_secret_encrypted", "");
        unset_doc.insert("secret_context_versions.client_id_encrypted", "");
        unset_doc.insert("secret_context_versions.client_secret_encrypted", "");
    }
    let mut update_doc = doc! { "$set": set_doc };
    if !unset_doc.is_empty() {
        update_doc.insert("$unset", unset_doc);
    }
    // Every writer observes absence; activation also binds every validated raw field,
    // including absent fields and exact ciphertext shape. Timestamps alone are not CAS.
    let resource_config_edit = updates.oauth_resource.is_some()
        || updates.authorization_url.is_some()
        || updates.extra_auth_params.is_some()
        || updates.client_id_param_name.is_some();
    let mut filter = if authorized_snapshot.is_some()
        || resource_config_edit
        || existing.apex_profile.is_none() && updates.apex_profile.is_some()
    {
        super::record_storage::exact_document_predicate(&observed_raw)
    } else {
        doc! {"_id": provider_id}
    };
    if existing.apex_profile.is_none() {
        filter.insert("apex_profile", bson::Bson::Null);
    } else {
        filter.insert(
            "client_assertion.revision",
            super::apex_oauth_service::revision(&existing),
        );
    }
    // Reimporting the current key with no configuration changes is a storage no-op.
    if updates.client_signing_key_pem.is_some()
        && update_doc.get_document("$unset").is_err()
        && update_doc.get_document("$set").is_ok_and(|set| {
            set.iter().all(|(field, value)| {
                field == "updated_at" || observed_raw.get(field) == Some(value)
            })
        })
    {
        return Ok(existing);
    }
    #[cfg(test)]
    apex_update_test_gate::wait(provider_id).await;
    if let Some(observed) = observed_updated_at {
        filter.insert("updated_at", bson::DateTime::from_chrono(observed));
    }

    let nonce_guard = authorization_nonce_update_guard(&existing, &updates);
    if let Some(guard) = nonce_guard {
        filter.extend(guard);
    }

    let updated = super::channel_signing_migration::update_provider(db, filter, update_doc)
        .await?
        .map(bson::from_document::<ProviderConfig>)
        .transpose()
        .map_err(|_| AppError::Internal("Invalid provider credential storage".into()))?;
    let Some(updated) = updated else {
        return Err(provider_update_miss(db, provider_id, observed_updated_at.is_some()).await?);
    };

    tracing::info!(provider_id = %provider_id, "Provider config updated");

    Ok(updated)
}

async fn provider_update_miss(
    db: &mongodb::Database,
    provider_id: &str,
    version_fenced: bool,
) -> AppResult<AppError> {
    if !version_fenced
        && db
            .collection::<ProviderConfig>(COLLECTION_NAME)
            .find_one(doc! {"_id":provider_id})
            .await?
            .is_none()
    {
        return Ok(AppError::NotFound("Provider not found".to_string()));
    }
    Ok(AppError::Conflict(
        "The provider changed while this update was being checked; reload and try again"
            .to_string(),
    ))
}

// Preserve the existing dev test's call shape; production miss classification
// no longer needs a separate nonce-guard flag.
#[cfg(test)]
async fn provider_update_miss_error(
    db: &mongodb::Database,
    provider_id: &str,
    version_fenced: bool,
    _nonce_config_update: bool,
) -> AppResult<AppError> {
    provider_update_miss(db, provider_id, version_fenced).await
}

pub(crate) fn normalize_telegram_bot_username(raw: &str) -> AppResult<String> {
    let normalized = raw.trim().trim_start_matches('@');
    if normalized.is_empty() {
        return Err(AppError::ValidationError(
            "Telegram bot username must not be empty".to_string(),
        ));
    }
    if normalized.chars().any(char::is_whitespace) {
        return Err(AppError::ValidationError(
            "Telegram bot username must not contain whitespace".to_string(),
        ));
    }
    if !(5..=32).contains(&normalized.len()) {
        return Err(AppError::ValidationError(
            "Telegram bot username must be 5-32 characters, start with a letter, use only letters, digits, or underscores, and end in 'bot'".to_string(),
        ));
    }

    let mut chars = normalized.chars();
    let Some(first) = chars.next() else {
        return Err(AppError::ValidationError(
            "Telegram bot username must not be empty".to_string(),
        ));
    };

    if !first.is_ascii_alphabetic()
        || !chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        || !normalized.to_ascii_lowercase().ends_with("bot")
    {
        return Err(AppError::ValidationError(
            "Telegram bot username must be 5-32 characters, start with a letter, use only letters, digits, or underscores, and end in 'bot'".to_string(),
        ));
    }

    Ok(normalized.to_string())
}

fn normalize_telegram_bot_token(raw: &str) -> AppResult<String> {
    let normalized = raw.trim();
    if normalized.is_empty() {
        return Err(AppError::ValidationError(
            "Telegram bot token must not be empty".to_string(),
        ));
    }
    if normalized.chars().any(char::is_whitespace) {
        return Err(AppError::ValidationError(
            "Telegram bot token must not contain whitespace".to_string(),
        ));
    }

    Ok(normalized.to_string())
}

/// Soft-delete a provider. Also revokes all user tokens for this provider.
pub async fn delete_provider(db: &mongodb::Database, provider_id: &str) -> AppResult<()> {
    let _existing = get_provider(db, provider_id).await?;

    let now = Utc::now();

    // Deactivate the provider
    db.collection::<ProviderConfig>(COLLECTION_NAME)
        .update_one(
            doc! { "_id": provider_id },
            doc! { "$set": {
                "is_active": false,
                "updated_at": bson::DateTime::from_chrono(now),
            }},
        )
        .await?;

    // Revoke all user tokens for this provider
    db.collection::<mongodb::bson::Document>(USER_PROVIDER_TOKENS)
        .update_many(
            doc! { "provider_config_id": provider_id, "status": "active" },
            doc! { "$set": {
                "status": "revoked",
                "updated_at": bson::DateTime::from_chrono(now),
            }},
        )
        .await?;

    // Delete all per-user OAuth credentials for this provider
    db.collection::<mongodb::bson::Document>(USER_PROVIDER_CREDENTIALS)
        .delete_many(doc! { "provider_config_id": provider_id })
        .await?;

    tracing::info!(provider_id = %provider_id, "Provider deactivated, user tokens revoked, and user credentials deleted");

    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::services::credential_record_service::fixtures;
    fn reconcile_seeded_headers(
        stored: Option<&[DefaultRequestHeader]>,
        seeded: &[SeededHeader],
    ) -> Option<Vec<DefaultRequestHeader>> {
        if seeded.is_empty() {
            return None;
        }
        let existing = stored.unwrap_or(&[]);

        let mut merged: Vec<DefaultRequestHeader> = existing.to_vec();
        let mut added = false;
        for entry in seeded {
            let already_present = merged
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case(entry.name));
            if !already_present {
                merged.push(super::seeded_header_to_model(entry));
                added = true;
            }
        }

        if !added {
            return None;
        }
        Some(merged)
    }
    use super::{
        ANTHROPIC_DEFAULT_HEADERS, DEFAULT_SERVICE_SEEDS, MANAGED_OAUTH_PROVIDER_SEEDS,
        NOTION_DEFAULT_HEADERS, OPENROUTER_DEFAULT_HEADERS, SeededHeader,
        normalize_telegram_bot_token, normalize_telegram_bot_username, seed_capability_override,
    };
    use crate::errors::AppError;
    use crate::models::default_request_header::StoredDefaultRequestHeader as DefaultRequestHeader;

    fn hdr(name: &str, value: &str) -> DefaultRequestHeader {
        DefaultRequestHeader {
            name: name.to_string(),
            value: value.to_string().into(),
            overridable: false,
            sensitive: false,
            value_encrypted: None,
            value_context_version: None,
        }
    }

    #[test]
    fn telegram_bot_seed_uses_direct_path_auth() {
        let seed = DEFAULT_SERVICE_SEEDS
            .iter()
            .find(|seed| seed.service_slug == "api-telegram-bot")
            .expect("api-telegram-bot seed should exist");

        assert_eq!(seed.service_auth_method, Some("path"));
        assert_eq!(seed.service_auth_key_name, Some("bot"));
    }

    #[test]
    fn openclaw_seed_advertises_websocket_and_streaming() {
        let (caps, streaming) = seed_capability_override("llm-openclaw")
            .expect("llm-openclaw should have a capability override");

        assert!(
            caps.supports_websocket,
            "llm-openclaw must advertise WebSocket passthrough (NyxID#160)"
        );
        assert!(
            caps.supports_streaming,
            "llm-openclaw must advertise streaming so clients pick the right transport"
        );
        assert!(
            streaming,
            "streaming_supported must be true so discovery stops returning false"
        );
    }

    #[test]
    fn firecrawl_seed_uses_direct_bearer_connection_with_overlay_spec() {
        let seed = DEFAULT_SERVICE_SEEDS
            .iter()
            .find(|seed| seed.service_slug == "api-firecrawl")
            .expect("api-firecrawl seed should exist");

        assert_eq!(seed.provider_slug, "firecrawl");
        assert_eq!(seed.base_url, "https://api.firecrawl.dev");
        assert_eq!(seed.service_auth_method, Some("bearer"));
        assert_eq!(seed.service_auth_key_name, Some("Authorization"));
        assert_eq!(seed.service_category, "connection");
        assert!(seed.requires_user_credential);
        assert_eq!(
            crate::services::catalog_spec_registry::spec_path_for_slug(seed.service_slug)
                .as_deref(),
            Some("/api/v1/catalog-specs/firecrawl/openapi.json")
        );

        let (caps, streaming) = seed_capability_override("api-firecrawl")
            .expect("api-firecrawl should have a capability override");
        assert!(caps.supports_proxy_read);
        assert!(caps.supports_proxy_write);
        assert!(caps.supports_streaming);
        assert!(streaming);
    }

    #[test]
    fn elevenlabs_and_twilio_seeds_use_vendor_auth_with_overlay_specs() {
        let elevenlabs = DEFAULT_SERVICE_SEEDS
            .iter()
            .find(|seed| seed.service_slug == "api-elevenlabs")
            .expect("api-elevenlabs seed should exist");
        assert_eq!(elevenlabs.provider_slug, "elevenlabs");
        assert_eq!(elevenlabs.base_url, "https://api.elevenlabs.io");
        assert_eq!(elevenlabs.service_auth_method, Some("header"));
        assert_eq!(elevenlabs.service_auth_key_name, Some("xi-api-key"));
        assert_eq!(
            crate::services::catalog_spec_registry::spec_path_for_slug(elevenlabs.service_slug)
                .as_deref(),
            Some("/api/v1/catalog-specs/elevenlabs/openapi.json")
        );

        let twilio = DEFAULT_SERVICE_SEEDS
            .iter()
            .find(|seed| seed.service_slug == "api-twilio")
            .expect("api-twilio seed should exist");
        assert_eq!(twilio.provider_slug, "twilio");
        assert_eq!(twilio.base_url, "https://api.twilio.com");
        assert_eq!(twilio.service_auth_method, Some("basic"));
        assert_eq!(twilio.service_auth_key_name, Some("Authorization"));
        assert_eq!(
            crate::services::catalog_spec_registry::spec_path_for_slug(twilio.service_slug)
                .as_deref(),
            Some("/api/v1/catalog-specs/twilio/openapi.json")
        );
    }

    #[test]
    fn seed_capability_override_returns_none_for_unknown_slug() {
        assert!(seed_capability_override("llm-openai").is_none());
        assert!(seed_capability_override("api-github").is_none());
    }

    #[test]
    fn normalize_telegram_bot_username_trims_whitespace_and_at_prefix() {
        let normalized = normalize_telegram_bot_username("  @NyxIdBot  ")
            .expect("username should be normalized");

        assert_eq!(normalized, "NyxIdBot");
    }

    #[test]
    fn normalize_telegram_bot_username_rejects_whitespace() {
        let err = normalize_telegram_bot_username("Nyx Id Bot")
            .expect_err("whitespace should be rejected");

        assert!(matches!(
            err,
            AppError::ValidationError(message)
                if message == "Telegram bot username must not contain whitespace"
        ));
    }

    #[test]
    fn normalize_telegram_bot_username_rejects_invalid_format() {
        let too_long = format!("{}bot", "a".repeat(30));
        for username in ["abc", "123bot", "not-a-bot", "bot", too_long.as_str()] {
            let err = normalize_telegram_bot_username(username)
                .expect_err("invalid bot username should be rejected");

            assert!(matches!(
                err,
                AppError::ValidationError(message)
                    if message == "Telegram bot username must be 5-32 characters, start with a letter, use only letters, digits, or underscores, and end in 'bot'"
            ));
        }
    }

    #[test]
    fn normalize_telegram_bot_token_trims_surrounding_whitespace() {
        let normalized = normalize_telegram_bot_token(" 123456:ABC-DEF123 \n")
            .expect("token should be normalized");

        assert_eq!(normalized, "123456:ABC-DEF123");
    }

    #[test]
    fn normalize_telegram_bot_token_rejects_blank_or_embedded_whitespace() {
        let blank =
            normalize_telegram_bot_token("   ").expect_err("blank token should be rejected");
        assert!(matches!(
            blank,
            AppError::ValidationError(message)
                if message == "Telegram bot token must not be empty"
        ));

        let spaced = normalize_telegram_bot_token("123456:ABC DEF")
            .expect_err("tokens with embedded whitespace should be rejected");
        assert!(matches!(
            spaced,
            AppError::ValidationError(message)
                if message == "Telegram bot token must not contain whitespace"
        ));
    }

    #[test]
    fn anthropic_seed_carries_required_headers() {
        let seed = DEFAULT_SERVICE_SEEDS
            .iter()
            .find(|s| s.service_slug == "llm-anthropic")
            .expect("llm-anthropic seed should exist");

        let headers = seed
            .default_request_headers
            .expect("llm-anthropic must carry seeded default headers");
        let names: Vec<&str> = headers.iter().map(|h| h.name).collect();
        assert!(
            names.contains(&"anthropic-version"),
            "anthropic-version must be seeded (required on every Anthropic API call); got {names:?}"
        );
        assert!(
            names.contains(&"content-type"),
            "content-type must be seeded; got {names:?}"
        );

        let version = headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case("anthropic-version"))
            .expect("anthropic-version present");
        assert!(
            version.overridable,
            "anthropic-version must be overridable so SDK-supplied versions win"
        );
    }

    #[test]
    fn notion_seed_carries_required_version_header() {
        let seed = DEFAULT_SERVICE_SEEDS
            .iter()
            .find(|s| s.service_slug == "api-notion")
            .expect("api-notion seed should exist");

        assert_eq!(seed.provider_slug, "notion");
        assert_eq!(seed.base_url, "https://api.notion.com");
        assert_eq!(seed.injection_method, "bearer");
        assert_eq!(seed.injection_key, "Authorization");
        // Delegated provider-managed auth: the ServiceProviderRequirement
        // drives injection, so the service itself must not carry a static
        // auth method.
        assert!(seed.service_auth_method.is_none());
        assert!(seed.requires_user_credential);
        assert_eq!(seed.service_category, "connection");

        let headers = seed
            .default_request_headers
            .expect("api-notion must carry seeded default headers");
        let names: Vec<&str> = headers.iter().map(|h| h.name).collect();
        assert!(
            names.contains(&"Notion-Version"),
            "Notion-Version must be seeded (Notion rejects requests without it); got {names:?}"
        );

        let version = headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case("notion-version"))
            .expect("Notion-Version present");
        assert_eq!(version.value, "2022-06-28");
        assert!(
            version.overridable,
            "Notion-Version must be overridable so a caller pinning another API version wins"
        );
        assert!(!version.sensitive, "an API version header is not a secret");
        assert_eq!(NOTION_DEFAULT_HEADERS.len(), 2);
    }

    #[test]
    fn seed_capability_override_notion_has_correct_flags() {
        let (caps, streaming) =
            super::seed_capability_override("api-notion").expect("api-notion has an override");
        assert!(caps.supports_proxy_read);
        assert!(caps.supports_proxy_write);
        assert!(
            !caps.supports_websocket,
            "Notion exposes no WebSocket surface"
        );
        assert!(
            !caps.supports_streaming,
            "Notion responses are not streamed"
        );
        assert!(
            caps.supports_proxy_binary_upload,
            "Notion accepts multipart uploads through api.notion.com"
        );
        assert!(!streaming);
    }

    #[test]
    fn posthog_catalog_regions_and_managed_scopes_match() {
        for (provider_slug, service_slug, host) in [
            ("posthog", "api-posthog", "https://us.posthog.com"),
            ("posthog-eu", "api-posthog-eu", "https://eu.posthog.com"),
        ] {
            let seed = DEFAULT_SERVICE_SEEDS
                .iter()
                .find(|seed| seed.service_slug == service_slug)
                .unwrap();
            assert_eq!(seed.provider_slug, provider_slug);
            assert_eq!(seed.base_url, host);
            assert_eq!(seed.injection_method, "bearer");
            assert_eq!(seed.service_category, "connection");
            assert!(seed.requires_user_credential);
            let allowed =
                crate::services::scope_catalog::platform_scope_allowlist(provider_slug).unwrap();
            let menu = crate::services::scope_catalog::for_provider(provider_slug).unwrap();
            for scope in crate::services::scope_catalog::POSTHOG_DEFAULT_SCOPES {
                assert!(allowed.contains(scope));
                assert!(
                    menu.iter()
                        .any(|entry| entry.scope == *scope && !entry.sensitive)
                );
            }
            assert!(!allowed.contains(&"feature_flag:write"));
        }
    }

    #[tokio::test]
    async fn posthog_oauth_seeds_preserve_operator_configuration() {
        let db = seed_default_catalog("posthog_oauth_seeds")
            .await
            .expect("PostHog seed test requires MongoDB");
        let providers = db.collection::<ProviderConfig>(COLLECTION_NAME);
        for (slug, host) in [
            ("posthog", "https://us.posthog.com"),
            ("posthog-eu", "https://eu.posthog.com"),
        ] {
            let provider = providers
                .find_one(doc! { "slug": slug })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                provider.authorization_url.as_deref(),
                Some(format!("{host}/oauth/authorize/").as_str())
            );
            assert_eq!(
                provider.token_url.as_deref(),
                Some(format!("{host}/oauth/token/").as_str())
            );
            assert_eq!(provider.token_endpoint_auth_method, "client_secret_post");
            assert_eq!(provider.token_request_encoding.as_deref(), Some("form"));
            assert!(provider.supports_pkce);
            assert_eq!(provider.credential_mode, "both");
            assert_eq!(
                provider.revocation.as_ref().unwrap().url,
                format!("{host}/oauth/revoke/")
            );
            providers
                .update_one(
                    doc! { "_id": &provider.id },
                    doc! { "$set": {
                        "credential_mode": "admin", "default_scopes": ["project:read"]
                    }},
                )
                .await
                .unwrap();
        }
        super::seed_default_providers(&db, &test_encryption_keys())
            .await
            .unwrap();
        for slug in ["posthog", "posthog-eu"] {
            let provider = providers
                .find_one(doc! { "slug": slug })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(provider.credential_mode, "admin");
            assert_eq!(provider.default_scopes.unwrap(), vec!["project:read"]);
            assert_eq!(
                providers
                    .count_documents(doc! { "slug": slug })
                    .await
                    .unwrap(),
                1
            );
        }
    }

    #[tokio::test]
    async fn seed_default_providers_seeds_notion_for_managed_oauth() {
        let db = seed_default_catalog("prov_seed_notion")
            .await
            .expect("Notion seed test requires MongoDB");
        let provider = db
            .collection::<ProviderConfig>(COLLECTION_NAME)
            .find_one(doc! { "slug": "notion" })
            .await
            .expect("query notion provider")
            .expect("notion provider seeded");

        assert_eq!(provider.provider_type, "oauth2");
        assert!(provider.is_active);
        // Managed one-click by default once ops provisions a client; BYO
        // still wins when a user supplies their own integration.
        assert_eq!(provider.credential_mode, "both");
        // Notion authenticates the token endpoint with HTTP Basic.
        assert_eq!(provider.token_endpoint_auth_method, "client_secret_basic");
        assert_eq!(provider.token_request_encoding.as_deref(), Some("json"));
        assert_eq!(
            provider.oauth_request_headers["Notion-Version"],
            "2022-06-28"
        );
        assert!(!provider.supports_oauth_scopes);
        assert_eq!(
            provider.revocation.as_ref().unwrap().request_encoding,
            "json"
        );
        // Notion's OAuth implementation has no PKCE support.
        assert!(!provider.supports_pkce);
        // Notion has no scope parameter at all -- capabilities are fixed on
        // the integration and page access is chosen in Notion's own picker.
        assert!(
            provider.default_scopes.is_none(),
            "Notion takes no scope parameter; sending one is a protocol error"
        );
        // `owner=user` is mandatory on the authorize request.
        assert_eq!(
            provider
                .extra_auth_params
                .as_ref()
                .and_then(|params| params.get("owner"))
                .map(String::as_str),
            Some("user")
        );
        // Fresh installs must not be reverted to BYO-only on restart.
        assert!(
            !super::SEEDED_USER_CREDENTIAL_OAUTH_PROVIDER_SLUGS.contains(&"notion"),
            "notion must stay out of the user-mode reversion migration so ops updates stick"
        );
        // No platform scope allowlist is required precisely because there is
        // no scope parameter to gate (spec D5).
        assert!(crate::services::scope_catalog::platform_scope_allowlist("notion").is_none());
    }

    #[tokio::test]
    async fn notion_seed_repairs_initial_rows_and_preserves_admin_oauth_settings() {
        let db = seed_default_catalog("notion_seed_upgrade")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        let providers = db.collection::<ProviderConfig>(COLLECTION_NAME);
        providers.update_one(doc! { "slug": "notion" }, doc! { "$unset": {
            "token_request_encoding": "", "oauth_request_headers": "", "supports_oauth_scopes": "", "revocation.request_encoding": ""
        } }).await.unwrap();
        super::seed_default_providers(&db, &enc).await.unwrap();
        let repaired = providers
            .find_one(doc! { "slug": "notion" })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(repaired.token_request_encoding.as_deref(), Some("json"));
        assert_eq!(
            repaired.oauth_request_headers["Notion-Version"],
            "2022-06-28"
        );
        assert!(!repaired.supports_oauth_scopes);
        assert_eq!(
            repaired.revocation.as_ref().unwrap().request_encoding,
            "json"
        );
        let headers = std::collections::HashMap::from([(
            "Notion-Version".to_string(),
            "2026-03-11".to_string(),
        )]);
        let updated = super::update_provider(
            &db,
            &enc,
            &repaired.id,
            super::ProviderUpdateInput {
                token_request_encoding: Some("form".into()),
                oauth_request_headers: Some(headers.clone()),
                supports_oauth_scopes: Some(true),
                credential_mode: Some("admin".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(updated.token_request_encoding.as_deref(), Some("form"));
        for _ in 0..2 {
            super::seed_default_providers(&db, &enc).await.unwrap();
        }
        let preserved = providers
            .find_one(doc! { "_id": &repaired.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(preserved.token_request_encoding.as_deref(), Some("form"));
        assert_eq!(preserved.oauth_request_headers, headers);
        assert!(preserved.supports_oauth_scopes);
        assert_eq!(preserved.credential_mode, "admin");
        let err = super::update_provider(
            &db,
            &enc,
            &repaired.id,
            super::ProviderUpdateInput {
                token_request_encoding: Some("xml".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    #[test]
    fn oauth_request_options_reject_invalid_encoding_and_unsafe_headers() {
        for encoding in ["form", "json"] {
            assert!(super::validate_oauth_request_options(Some(encoding), None).is_ok());
        }
        for encoding in ["", "JSON", "xml"] {
            assert!(super::validate_oauth_request_options(Some(encoding), None).is_err());
        }
        for (name, value) in [
            ("Authorization", "Basic forbidden"),
            ("Content-Type", "text/plain"),
            ("Host", "elsewhere.example"),
            ("Bad Header", "value"),
            ("X-API-Key", "credential-sentinel"),
            ("Notion-Version", "credential-sentinel"),
            ("Notion-Version", "2022-02-30"),
            ("Notion-Version", "2022-06-28\r\nInjected: value"),
        ] {
            let headers = std::collections::HashMap::from([(name.to_string(), value.to_string())]);
            assert!(super::validate_oauth_request_options(None, Some(&headers)).is_err());
        }
    }

    #[tokio::test]
    async fn oauth_header_updates_reject_secrets_without_changing_stored_metadata() {
        let db = seed_default_catalog("oauth_headers_update")
            .await
            .expect("MongoDB required");
        let provider = super::get_provider_by_slug(&db, "notion").await.unwrap();
        for (name, value) in [
            ("X-API-Key", "credential-sentinel"),
            ("Notion-Version", "credential-sentinel"),
        ] {
            let error = super::update_provider(
                &db,
                &test_encryption_keys(),
                &provider.id,
                super::ProviderUpdateInput {
                    oauth_request_headers: Some(std::collections::HashMap::from([(
                        name.into(),
                        value.into(),
                    )])),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
            assert!(matches!(error, crate::errors::AppError::ValidationError(_)));
            assert_eq!(
                super::get_provider(&db, &provider.id)
                    .await
                    .unwrap()
                    .oauth_request_headers,
                provider.oauth_request_headers
            );
        }
    }

    #[tokio::test]
    async fn oauth_revocation_url_update_preserves_options_and_allows_explicit_encoding() {
        let db = seed_default_catalog("revocation_url_options")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        let provider = super::get_provider_by_slug(&db, "notion").await.unwrap();
        let mut config = provider.revocation.unwrap();
        config.auth = "basic".into();
        config.revokes_grant = true;
        super::update_provider(
            &db,
            &enc,
            &provider.id,
            super::ProviderUpdateInput {
                revocation: Some(Some(config.clone())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        config.url = "https://api.notion.com/v1/oauth/revoke?updated=1".into();
        let updated = super::update_provider(
            &db,
            &enc,
            &provider.id,
            super::ProviderUpdateInput {
                revocation_url: Some(config.url.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(updated.revocation.as_ref(), Some(&config));
        assert_eq!(updated.revocation_url, Some(config.url.clone()));
        config.request_encoding = "form".into();
        let updated = super::update_provider(
            &db,
            &enc,
            &provider.id,
            super::ProviderUpdateInput {
                revocation: Some(Some(config.clone())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(updated.revocation, Some(config));
    }

    #[tokio::test]
    async fn bot_credential_instruction_backfill_only_replaces_exact_system_seed_text() {
        let db =
            crate::test_utils::connect_transaction_test_database("bot_instruction_backfill").await;
        let raw = db.collection::<bson::Document>(COLLECTION_NAME);
        for (slug, domain) in [
            ("lark-bot", "open.larksuite.com"),
            ("feishu-bot", "open.feishu.cn"),
        ] {
            let old = format!(
                "Create a custom app at https://{domain}/app, then copy the App Secret. The App ID is sent in your request body when calling /auth/v3/tenant_access_token/internal."
            );
            for (id, author, text) in [
                ("seed", "system", Some(old.as_str())),
                ("edited", "system", Some("Admin-authored setup")),
                ("cleared", "system", None),
                ("empty", "system", Some("")),
                ("custom", "admin-user", Some(old.as_str())),
            ] {
                raw.insert_one(doc! {"_id":format!("{slug}-{id}"),"slug":slug,"created_by":author,"provider_type":"api_key","api_key_instructions":text}).await.unwrap();
            }
            super::backfill_bot_credential_instructions(
                &db.collection::<ProviderConfig>(COLLECTION_NAME),
            )
            .await
            .unwrap();
            let updated = raw
                .find_one(doc! {"_id":format!("{slug}-seed")})
                .await
                .unwrap()
                .unwrap();
            assert!(
                updated
                    .get_str("api_key_instructions")
                    .unwrap()
                    .contains("App ID and App Secret")
            );
            for (id, text) in [
                ("edited", Some("Admin-authored setup")),
                ("cleared", None),
                ("empty", Some("")),
                ("custom", Some(old.as_str())),
            ] {
                let unchanged = raw
                    .find_one(doc! {"_id":format!("{slug}-{id}")})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(unchanged.get_str("api_key_instructions").ok(), text);
                assert!(!unchanged.contains_key("updated_at"));
            }
            super::backfill_bot_credential_instructions(
                &db.collection::<ProviderConfig>(COLLECTION_NAME),
            )
            .await
            .unwrap();
            assert_eq!(
                raw.find_one(doc! {"_id":format!("{slug}-seed")})
                    .await
                    .unwrap()
                    .unwrap(),
                updated
            );
        }
        db.drop().await.unwrap();
    }

    #[test]
    fn openrouter_seed_carries_attribution_headers() {
        let seed = DEFAULT_SERVICE_SEEDS
            .iter()
            .find(|s| s.service_slug == "llm-openrouter")
            .expect("llm-openrouter seed should exist");

        assert_eq!(seed.provider_slug, "openrouter");
        assert_eq!(seed.base_url, "https://openrouter.ai/api/v1");
        assert_eq!(seed.injection_method, "bearer");
        assert_eq!(seed.injection_key, "Authorization");

        let headers = seed
            .default_request_headers
            .expect("llm-openrouter must carry app-attribution headers");
        let names: Vec<&str> = headers.iter().map(|h| h.name).collect();
        assert!(
            names.contains(&"HTTP-Referer"),
            "HTTP-Referer identifies NyxID on OpenRouter rankings; got {names:?}"
        );
        let referer = headers
            .iter()
            .find(|h| h.name == "HTTP-Referer")
            .expect("HTTP-Referer present");
        // Pinned: this URL is the permanent app identifier on OpenRouter's
        // rankings (openrouter.ai/apps?url=...). Changing it fractures the
        // accumulated usage history — do so only as a deliberate decision.
        assert_eq!(referer.value, "https://nyx.chrono-ai.fun");
        assert!(
            names.contains(&"X-OpenRouter-Title"),
            "X-OpenRouter-Title sets the display name; got {names:?}"
        );
        for header in headers {
            assert!(
                header.overridable,
                "{} must be overridable so clients sending their own \
                 attribution keep the credit",
                header.name
            );
        }
    }

    #[test]
    fn reconcile_inserts_full_list_when_stored_is_missing() {
        let merged = reconcile_seeded_headers(None, ANTHROPIC_DEFAULT_HEADERS)
            .expect("missing stored list must be filled from seed");
        assert_eq!(merged.len(), ANTHROPIC_DEFAULT_HEADERS.len());
    }

    #[test]
    fn reconcile_inserts_full_list_when_stored_is_empty() {
        let stored: Vec<DefaultRequestHeader> = Vec::new();
        let merged = reconcile_seeded_headers(Some(&stored), ANTHROPIC_DEFAULT_HEADERS)
            .expect("empty stored list counts as 'backfill required'");
        assert_eq!(merged.len(), ANTHROPIC_DEFAULT_HEADERS.len());
    }

    #[test]
    fn reconcile_preserves_admin_values_and_adds_only_missing_seeded() {
        // Admin has kept `anthropic-version` and customized its value; we
        // must not overwrite that. Admin also added an unrelated header.
        // `content-type` is missing, so only that one should be appended.
        let stored = vec![
            DefaultRequestHeader {
                name: "Anthropic-Version".to_string(),
                value: "2024-10-22".to_string().into(),
                overridable: true,
                sensitive: false,
                value_encrypted: None,
                value_context_version: None,
            },
            hdr("x-admin-custom", "keep"),
        ];
        let merged = reconcile_seeded_headers(Some(&stored), ANTHROPIC_DEFAULT_HEADERS)
            .expect("missing content-type should trigger a write");

        assert_eq!(merged.len(), 3);
        let version = merged
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case("anthropic-version"))
            .expect("admin's anthropic-version survives");
        assert_eq!(
            version.value.as_str(),
            "2024-10-22",
            "admin-edited value must not be clobbered by the seed default"
        );
        assert_eq!(version.name, "Anthropic-Version", "admin casing preserved");
        assert!(
            merged
                .iter()
                .any(|h| h.name == "x-admin-custom" && h.value.as_str() == "keep"),
            "unrelated admin headers must be preserved"
        );
        assert!(
            merged
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case("content-type")),
            "missing seeded header must be appended"
        );
    }

    #[test]
    fn reconcile_returns_none_when_everything_already_present() {
        let stored = vec![
            hdr("anthropic-version", "2023-06-01"),
            hdr("content-type", "application/json"),
        ];
        assert!(
            reconcile_seeded_headers(Some(&stored), ANTHROPIC_DEFAULT_HEADERS).is_none(),
            "no-op reconcile must not trigger a DB write"
        );
    }

    #[test]
    fn reconcile_case_insensitive_name_match_prevents_duplicates() {
        // Admin has stored the header under a different casing; we must
        // not append a duplicate just because the bytes differ.
        let stored = vec![hdr("ANTHROPIC-VERSION", "2025-01-01")];
        let merged = reconcile_seeded_headers(Some(&stored), ANTHROPIC_DEFAULT_HEADERS)
            .expect("content-type still needs to be added");

        let version_matches: Vec<&DefaultRequestHeader> = merged
            .iter()
            .filter(|h| h.name.eq_ignore_ascii_case("anthropic-version"))
            .collect();
        assert_eq!(
            version_matches.len(),
            1,
            "name match must be case-insensitive; no duplicate rows"
        );
        assert_eq!(version_matches[0].value.as_str(), "2025-01-01");
    }

    #[test]
    fn reconcile_empty_seed_list_is_noop() {
        let stored = vec![hdr("x-custom", "v")];
        let seeded: &[SeededHeader] = &[];
        assert!(reconcile_seeded_headers(Some(&stored), seeded).is_none());
        assert!(reconcile_seeded_headers(None, seeded).is_none());
    }

    use crate::models::downstream_service::{
        COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
    };
    use crate::models::provider_config::{COLLECTION_NAME, ProviderConfig, RevocationConfig};
    use crate::models::service_provider_requirement::{
        COLLECTION_NAME as REQUIREMENTS, ServiceProviderRequirement,
    };
    use crate::test_utils::{connect_test_database, test_encryption_keys};
    use chrono::Utc;
    use mongodb::bson::doc;
    use uuid::Uuid;

    fn make_test_provider(slug: &str, provider_type: &str) -> ProviderConfig {
        let now = Utc::now();
        ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            slug: slug.to_string(),
            name: format!("Test {slug}"),
            description: None,
            provider_type: provider_type.to_string(),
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
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        }
    }

    async fn seed_default_catalog(db_name: &str) -> Option<mongodb::Database> {
        let Some(db) = connect_test_database(db_name).await else {
            eprintln!("skipping: no MongoDB");
            return None;
        };
        let enc = test_encryption_keys();
        super::seed_default_providers(&db, &enc)
            .await
            .expect("seed providers");
        super::seed_default_services(&db, &enc)
            .await
            .expect("seed services");
        Some(db)
    }

    #[tokio::test]
    async fn seed_default_services_populates_catalog_from_seed_table() {
        let Some(db) = seed_default_catalog("prov_seed_catalog").await else {
            return;
        };
        let provider_col = db.collection::<ProviderConfig>(COLLECTION_NAME);
        let service_col = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);

        for seed in DEFAULT_SERVICE_SEEDS {
            let provider = provider_col
                .find_one(doc! { "slug": seed.provider_slug })
                .await
                .expect("query provider")
                .unwrap_or_else(|| panic!("provider '{}' should be seeded", seed.provider_slug));
            assert!(
                provider.is_active,
                "provider '{}' active",
                seed.provider_slug
            );

            let service = service_col
                .find_one(doc! { "slug": seed.service_slug })
                .await
                .expect("query service")
                .unwrap_or_else(|| panic!("service '{}' should be seeded", seed.service_slug));
            assert_eq!(
                service.provider_config_id.as_deref(),
                Some(provider.id.as_str())
            );
            assert_eq!(service.base_url, seed.base_url);
            assert_eq!(
                service.auth_method,
                seed.service_auth_method.unwrap_or("none")
            );
            assert_eq!(
                service.auth_key_name,
                seed.service_auth_key_name.unwrap_or("")
            );
        }

        let service_count = service_col
            .count_documents(doc! {})
            .await
            .expect("count seeded services");
        assert_eq!(service_count, DEFAULT_SERVICE_SEEDS.len() as u64);
    }

    #[tokio::test]
    async fn seed_default_services_seeds_anthropic_default_headers() {
        let Some(db) = seed_default_catalog("prov_seed_anthropic_headers").await else {
            return;
        };
        let service_col = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        let anthropic = service_col
            .find_one(doc! { "slug": "llm-anthropic" })
            .await
            .expect("query anthropic")
            .expect("anthropic service");
        let headers = anthropic
            .default_request_headers
            .expect("anthropic seeded headers");
        assert_eq!(headers.len(), ANTHROPIC_DEFAULT_HEADERS.len());
        assert!(headers.iter().any(|h| h.name == "anthropic-version"));
        assert!(headers.iter().any(|h| h.name == "content-type"));
    }

    #[tokio::test]
    async fn seed_default_services_seeds_openrouter_attribution_headers() {
        let Some(db) = seed_default_catalog("prov_seed_openrouter_headers").await else {
            return;
        };
        let service_col = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        let openrouter = service_col
            .find_one(doc! { "slug": "llm-openrouter" })
            .await
            .expect("query openrouter")
            .expect("openrouter service");
        let headers = openrouter
            .default_request_headers
            .expect("openrouter seeded headers");
        assert_eq!(headers.len(), OPENROUTER_DEFAULT_HEADERS.len());
        assert!(headers.iter().any(|h| h.name == "HTTP-Referer"));
        assert!(headers.iter().any(|h| h.name == "X-OpenRouter-Title"));
        assert!(headers.iter().all(|h| h.overridable));
    }

    #[tokio::test]
    async fn seeded_openrouter_resolves_via_llm_gateway_provider_slug() {
        let Some(db) = seed_default_catalog("prov_seed_openrouter_llm_route").await else {
            return;
        };
        // The docs guide points OpenAI-compatible tools at
        // /api/v1/llm/openrouter/v1/... — that route resolves by PROVIDER
        // slug and then finds the linked llm-* service. Guard the whole
        // chain so a seed rename can't silently break the documented URL.
        let (service, provider) =
            crate::services::llm_gateway_service::resolve_llm_service_by_slug(&db, "openrouter")
                .await
                .expect("openrouter must resolve on the /llm/{provider_slug} route");
        assert_eq!(provider.slug, "openrouter");
        assert_eq!(service.slug, "llm-openrouter");
        assert_eq!(service.base_url, "https://openrouter.ai/api/v1");
    }

    #[tokio::test]
    async fn seed_default_services_seeds_openclaw_capabilities() {
        let Some(db) = seed_default_catalog("prov_seed_openclaw_caps").await else {
            return;
        };
        let service_col = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        let openclaw = service_col
            .find_one(doc! { "slug": "llm-openclaw" })
            .await
            .expect("query openclaw")
            .expect("openclaw service");
        assert!(openclaw.streaming_supported);
        let caps = openclaw.capabilities.expect("openclaw capabilities");
        assert!(caps.supports_websocket);
        assert!(caps.supports_streaming);
    }

    #[tokio::test]
    async fn seed_default_services_seeds_firecrawl_connection_metadata() {
        let Some(db) = seed_default_catalog("prov_seed_firecrawl").await else {
            return;
        };
        let provider_col = db.collection::<ProviderConfig>(COLLECTION_NAME);
        let service_col = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        let req_col = db.collection::<ServiceProviderRequirement>(REQUIREMENTS);

        let provider = provider_col
            .find_one(doc! { "slug": "firecrawl" })
            .await
            .expect("query firecrawl provider")
            .expect("firecrawl provider");
        assert_eq!(provider.provider_type, "api_key");
        assert_eq!(
            provider.api_key_url.as_deref(),
            Some("https://docs.firecrawl.dev")
        );

        let service = service_col
            .find_one(doc! { "slug": "api-firecrawl" })
            .await
            .expect("query firecrawl service")
            .expect("firecrawl service");
        assert_eq!(
            service.provider_config_id.as_deref(),
            Some(provider.id.as_str())
        );
        assert_eq!(service.name, "Firecrawl");
        assert_eq!(service.base_url, "https://api.firecrawl.dev");
        assert_eq!(service.auth_method, "bearer");
        assert_eq!(service.auth_key_name, "Authorization");
        assert_eq!(service.service_category, "connection");
        assert!(service.requires_user_credential);
        assert_eq!(
            service.openapi_spec_url.as_deref(),
            Some("http://localhost:3001/api/v1/catalog-specs/firecrawl/openapi.json")
        );
        assert_eq!(
            service.homepage_url.as_deref(),
            Some("https://www.firecrawl.dev")
        );
        assert!(service.streaming_supported);
        let caps = service.capabilities.expect("firecrawl capabilities");
        assert!(caps.supports_proxy_read);
        assert!(caps.supports_proxy_write);
        assert!(caps.supports_streaming);
        assert_eq!(
            req_col
                .count_documents(doc! { "service_id": &service.id })
                .await
                .expect("count firecrawl requirements"),
            0
        );
    }

    #[tokio::test]
    async fn seed_default_services_seeds_elevenlabs_and_twilio_connection_metadata() {
        let Some(db) = seed_default_catalog("prov_seed_elevenlabs_twilio").await else {
            return;
        };
        let provider_col = db.collection::<ProviderConfig>(COLLECTION_NAME);
        let service_col = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        let req_col = db.collection::<ServiceProviderRequirement>(REQUIREMENTS);

        let elevenlabs_provider = provider_col
            .find_one(doc! { "slug": "elevenlabs" })
            .await
            .expect("query ElevenLabs provider")
            .expect("ElevenLabs provider");
        assert_eq!(elevenlabs_provider.provider_type, "api_key");
        assert_eq!(
            elevenlabs_provider.api_key_url.as_deref(),
            Some("https://elevenlabs.io/app/developers/api-keys")
        );
        let elevenlabs = service_col
            .find_one(doc! { "slug": "api-elevenlabs" })
            .await
            .expect("query ElevenLabs service")
            .expect("ElevenLabs service");
        assert_eq!(elevenlabs.auth_method, "header");
        assert_eq!(elevenlabs.auth_key_name, "xi-api-key");
        assert_eq!(elevenlabs.service_category, "connection");
        assert!(elevenlabs.requires_user_credential);
        assert!(elevenlabs.streaming_supported);
        assert_eq!(
            elevenlabs.openapi_spec_url.as_deref(),
            Some("http://localhost:3001/api/v1/catalog-specs/elevenlabs/openapi.json")
        );
        let elevenlabs_caps = elevenlabs
            .capabilities
            .expect("ElevenLabs capability override");
        assert!(elevenlabs_caps.supports_proxy_binary_upload);
        assert!(elevenlabs_caps.supports_websocket);
        assert!(elevenlabs_caps.supports_streaming);
        assert_eq!(
            req_col
                .count_documents(doc! { "service_id": &elevenlabs.id })
                .await
                .expect("count ElevenLabs requirements"),
            0
        );

        let twilio_provider = provider_col
            .find_one(doc! { "slug": "twilio" })
            .await
            .expect("query Twilio provider")
            .expect("Twilio provider");
        assert_eq!(twilio_provider.provider_type, "api_key");
        assert!(
            twilio_provider
                .api_key_instructions
                .as_deref()
                .is_some_and(|instructions| instructions.contains("ACxxxxxxxx"))
        );
        let twilio = service_col
            .find_one(doc! { "slug": "api-twilio" })
            .await
            .expect("query Twilio service")
            .expect("Twilio service");
        assert_eq!(twilio.auth_method, "basic");
        assert_eq!(twilio.auth_key_name, "Authorization");
        assert_eq!(twilio.service_category, "connection");
        assert!(twilio.requires_user_credential);
        assert!(!twilio.streaming_supported);
        assert_eq!(
            twilio.openapi_spec_url.as_deref(),
            Some("http://localhost:3001/api/v1/catalog-specs/twilio/openapi.json")
        );
        let twilio_caps = twilio.capabilities.expect("Twilio capability override");
        assert!(!twilio_caps.supports_proxy_binary_upload);
        assert!(!twilio_caps.supports_websocket);
        assert!(!twilio_caps.supports_streaming);
        assert_eq!(
            req_col
                .count_documents(doc! { "service_id": &twilio.id })
                .await
                .expect("count Twilio requirements"),
            0
        );
    }

    #[tokio::test]
    async fn seed_default_services_seeds_telegram_bot_as_direct_path_auth() {
        let Some(db) = seed_default_catalog("prov_seed_telegram_bot").await else {
            return;
        };
        let service_col = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        let req_col = db.collection::<ServiceProviderRequirement>(REQUIREMENTS);
        let telegram = service_col
            .find_one(doc! { "slug": "api-telegram-bot" })
            .await
            .expect("query telegram bot")
            .expect("telegram bot service");
        assert_eq!(telegram.auth_method, "path");
        assert_eq!(telegram.auth_key_name, "bot");
        assert_eq!(
            req_col
                .count_documents(doc! { "service_id": &telegram.id })
                .await
                .expect("count telegram requirements"),
            0
        );
    }

    #[tokio::test]
    async fn seed_default_services_seeds_lark_bot_token_exchange() {
        let Some(db) = seed_default_catalog("prov_seed_lark_bot").await else {
            return;
        };
        let service_col = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        let lark_bot = service_col
            .find_one(doc! { "slug": "api-lark-bot" })
            .await
            .expect("query lark bot")
            .expect("lark bot service");
        assert_eq!(lark_bot.auth_method, "token_exchange");
        assert_eq!(lark_bot.auth_key_name, "");
        assert!(lark_bot.token_exchange_config.is_some());
        assert_eq!(
            lark_bot.required_permissions,
            Some(vec!["bitable:app:readonly".to_string()])
        );
    }

    #[tokio::test]
    async fn seed_default_services_restores_lark_bot_required_permissions() {
        let Some(db) = seed_default_catalog("prov_seed_lark_bot_permissions").await else {
            return;
        };
        let service_col = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        service_col
            .update_one(
                doc! { "slug": "api-lark-bot" },
                doc! { "$set": { "required_permissions": bson::Bson::Array(vec![]) } },
            )
            .await
            .expect("clear required permissions");

        let enc = test_encryption_keys();
        super::seed_default_services(&db, &enc)
            .await
            .expect("reconcile default services");

        let lark_bot = service_col
            .find_one(doc! { "slug": "api-lark-bot" })
            .await
            .expect("query lark bot")
            .expect("lark bot service");
        assert_eq!(
            lark_bot.required_permissions,
            Some(vec!["bitable:app:readonly".to_string()])
        );
    }

    #[tokio::test]
    async fn create_provider_validates_invalid_provider_type() {
        let Some(db) = connect_test_database("provider_ext_invalid_type").await else {
            return;
        };
        let enc = test_encryption_keys();
        let err = super::create_provider(
            &db,
            &enc,
            "Bad",
            "bad-type",
            "invalid_type",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .expect_err("invalid type");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn create_provider_validates_invalid_credential_mode() {
        let Some(db) = connect_test_database("provider_ext_invalid_mode").await else {
            return;
        };
        let enc = test_encryption_keys();
        let err = super::create_provider(
            &db,
            &enc,
            "Bad",
            "bad-mode",
            "api_key",
            "invalid_mode",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .expect_err("invalid mode");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn create_provider_rejects_non_admin_mode_for_api_key() {
        let Some(db) = connect_test_database("provider_ext_apikey_mode").await else {
            return;
        };
        let enc = test_encryption_keys();
        let err = super::create_provider(
            &db,
            &enc,
            "Bad",
            "apikey-user",
            "api_key",
            "user",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .expect_err("api_key must be admin");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn create_provider_rejects_non_admin_mode_for_telegram_widget() {
        let Some(db) = connect_test_database("provider_ext_tg_mode").await else {
            return;
        };
        let enc = test_encryption_keys();
        let err = super::create_provider(
            &db,
            &enc,
            "TG",
            "tg-user",
            "telegram_widget",
            "user",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .expect_err("telegram must be admin");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn create_provider_rejects_duplicate_slug() {
        let Some(db) = connect_test_database("provider_ext_dup_slug").await else {
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("dup-{}", Uuid::new_v4());
        super::create_provider(
            &db,
            &enc,
            "First",
            &slug,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let err = super::create_provider(
            &db,
            &enc,
            "Second",
            &slug,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .expect_err("duplicate slug");
        assert!(matches!(err, AppError::Conflict(_)));
    }

    #[tokio::test]
    async fn create_and_get_provider_round_trips() {
        let Some(db) = connect_test_database("provider_ext_create_get").await else {
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("rt-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "Round Trip",
            &slug,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            Some("A test provider"),
            None,
            Some("https://example.com/docs"),
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(created.slug, slug);
        assert_eq!(created.description.as_deref(), Some("A test provider"));
        assert!(created.is_active);

        let fetched = super::get_provider(&db, &created.id).await.unwrap();
        assert_eq!(fetched.slug, slug);

        let by_slug = super::get_provider_by_slug(&db, &slug).await.unwrap();
        assert_eq!(by_slug.id, created.id);
    }

    #[tokio::test]
    async fn list_providers_only_returns_active() {
        let Some(db) = connect_test_database("provider_ext_list").await else {
            return;
        };
        let enc = test_encryption_keys();
        let slug_active = format!("active-{}", Uuid::new_v4());
        let slug_inactive = format!("inactive-{}", Uuid::new_v4());

        super::create_provider(
            &db,
            &enc,
            "Active",
            &slug_active,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();

        let mut inactive = make_test_provider(&slug_inactive, "api_key");
        inactive.is_active = false;
        db.collection::<ProviderConfig>(COLLECTION_NAME)
            .insert_one(&inactive)
            .await
            .unwrap();

        let all = super::list_providers(&db).await.unwrap();
        let slugs: Vec<&str> = all.iter().map(|p| p.slug.as_str()).collect();
        assert!(slugs.contains(&slug_active.as_str()));
        assert!(!slugs.contains(&slug_inactive.as_str()));
    }

    #[tokio::test]
    async fn get_provider_returns_not_found_for_missing_id() {
        let Some(db) = connect_test_database("provider_ext_notfound").await else {
            return;
        };
        let err = super::get_provider(&db, "nonexistent-id")
            .await
            .expect_err("should not find");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn get_provider_by_slug_returns_not_found_for_missing_slug() {
        let Some(db) = connect_test_database("provider_ext_slug_nf").await else {
            return;
        };
        let err = super::get_provider_by_slug(&db, "no-such-slug")
            .await
            .expect_err("should not find");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn delete_provider_deactivates_and_revokes_tokens() {
        let Some(db) = connect_test_database("provider_ext_delete").await else {
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("del-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "Delete Me",
            &slug,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();
        super::delete_provider(&db, &created.id).await.unwrap();
        let after = db
            .collection::<ProviderConfig>(COLLECTION_NAME)
            .find_one(doc! { "_id": &created.id })
            .await
            .unwrap()
            .unwrap();
        assert!(!after.is_active);
    }

    #[tokio::test]
    async fn delete_provider_returns_not_found_for_missing() {
        let Some(db) = connect_test_database("provider_ext_del_nf").await else {
            return;
        };
        let err = super::delete_provider(&db, "nonexistent")
            .await
            .expect_err("should not find");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn create_provider_api_key_stores_correctly() {
        let Some(db) = connect_test_database("provider_ext_ak_create").await else {
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("ak-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "API Key Provider",
            &slug,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            Some(super::ApiKeyProviderInput {
                api_key_instructions: Some("Get key from console".to_string()),
                api_key_url: Some("https://example.com/keys".to_string()),
            }),
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            created.api_key_instructions.as_deref(),
            Some("Get key from console")
        );
        assert_eq!(
            created.api_key_url.as_deref(),
            Some("https://example.com/keys")
        );
        assert_eq!(created.provider_type, "api_key");
    }

    #[tokio::test]
    async fn create_provider_oauth2_stores_urls_and_scopes() {
        let Some(db) = connect_test_database("provider_ext_oauth_create").await else {
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("oauth-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "OAuth",
            &slug,
            "oauth2",
            "user",
            "client_secret_post",
            Some(super::OAuthProviderInput {
                authorization_url: "https://auth.example.com/authorize".to_string(),
                token_url: "https://auth.example.com/token".to_string(),
                revocation_url: Some("https://example.com/revoke".to_string()),
                default_scopes: Some(vec!["openid".to_string(), "profile".to_string()]),
                client_id: Some("test-client".to_string()),
                client_secret: Some("test-secret".to_string()),
                supports_pkce: true,
            }),
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            created.authorization_url.as_deref(),
            Some("https://auth.example.com/authorize")
        );
        assert!(created.supports_pkce);
        assert!(created.client_id_encrypted.is_some());
        assert!(created.client_secret_encrypted.is_some());
        assert_eq!(created.credential_mode, "user");
    }

    #[test]
    fn normalize_telegram_bot_token_rejects_tab_whitespace() {
        let err = normalize_telegram_bot_token("123:ABC\tDEF").expect_err("tab should be rejected");
        assert!(err.to_string().contains("whitespace"));
    }

    #[test]
    fn normalize_telegram_bot_username_accepts_valid_five_char() {
        let result = normalize_telegram_bot_username("AaBot").expect("5-char valid bot username");
        assert_eq!(result, "AaBot");
    }

    #[test]
    fn normalize_telegram_bot_username_rejects_empty() {
        let err = normalize_telegram_bot_username("").expect_err("empty should be rejected");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[test]
    fn is_lark_family_slug_matches_known_slugs() {
        assert!(super::is_lark_family_slug("api-lark-bot"));
        assert!(super::is_lark_family_slug("api-feishu-bot"));
        assert!(!super::is_lark_family_slug("api-slack-bot"));
        assert!(!super::is_lark_family_slug("api-lark"));
    }

    #[test]
    fn lark_family_seed_permissions_are_bitable_read_only() {
        assert_eq!(
            super::seed_required_permissions("api-lark-bot"),
            Some(&["bitable:app:readonly"][..])
        );
        assert_eq!(
            super::seed_required_permissions("api-feishu-bot"),
            Some(&["bitable:app:readonly"][..])
        );
        assert_eq!(super::seed_required_permissions("api-lark"), None);
    }

    #[test]
    fn reconcile_seeded_permissions_preserves_existing_entries_and_is_idempotent() {
        let existing = vec!["docx:document:readonly".to_string()];
        let merged =
            super::reconcile_seeded_permissions(Some(&existing), &["bitable:app:readonly"])
                .expect("missing seeded permission should be added");
        assert_eq!(
            merged,
            vec![
                "docx:document:readonly".to_string(),
                "bitable:app:readonly".to_string()
            ]
        );
        assert_eq!(
            super::reconcile_seeded_permissions(Some(&merged), &["bitable:app:readonly"]),
            None
        );
    }

    #[test]
    fn default_service_seeds_have_unique_slugs() {
        let slugs: Vec<&str> = DEFAULT_SERVICE_SEEDS
            .iter()
            .map(|s| s.service_slug)
            .collect();
        let mut unique = slugs.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(slugs.len(), unique.len());
    }

    // ── is_lark_family_slug additional coverage ─────────────────────

    #[test]
    fn is_lark_family_slug_case_sensitive() {
        assert!(!super::is_lark_family_slug("API-LARK-BOT"));
        assert!(!super::is_lark_family_slug("Api-Lark-Bot"));
    }

    #[test]
    fn is_lark_family_slug_empty_and_partial() {
        assert!(!super::is_lark_family_slug(""));
        assert!(!super::is_lark_family_slug("api-lark-bo"));
        assert!(!super::is_lark_family_slug("api-feishu-bott"));
    }

    // ── seeded_header_to_model tests ────────────────────────────────

    #[test]
    #[should_panic(expected = "Static catalog seeds cannot contain sensitive header values")]
    fn sensitive_static_seed_is_rejected_before_plaintext_storage() {
        let seed = SeededHeader {
            name: "x-custom",
            value: "test-value",
            overridable: true,
            sensitive: true,
        };
        let model = super::seeded_header_to_model(&seed);
        assert_eq!(model.name, "x-custom");
        assert_eq!(model.value.as_str(), "test-value");
        assert!(model.overridable);
        assert!(model.sensitive);
    }

    #[test]
    fn seeded_header_to_model_non_overridable_non_sensitive() {
        let seed = SeededHeader {
            name: "content-type",
            value: "application/json",
            overridable: false,
            sensitive: false,
        };
        let model = super::seeded_header_to_model(&seed);
        assert_eq!(model.name, "content-type");
        assert_eq!(model.value.as_str(), "application/json");
        assert!(!model.overridable);
        assert!(!model.sensitive);
    }

    // ── normalize_telegram_bot_token additional coverage ─────────────

    #[test]
    fn normalize_telegram_bot_token_accepts_minimal_valid_token() {
        assert_eq!(normalize_telegram_bot_token("abc").unwrap(), "abc");
    }

    #[test]
    fn normalize_telegram_bot_token_rejects_embedded_tab() {
        let err =
            normalize_telegram_bot_token("abc\tdef").expect_err("embedded tab should be rejected");
        assert!(matches!(err, AppError::ValidationError(m) if m.contains("whitespace")));
    }

    #[test]
    fn normalize_telegram_bot_token_rejects_embedded_newline() {
        let err = normalize_telegram_bot_token("abc\ndef")
            .expect_err("embedded newline should be rejected");
        assert!(matches!(err, AppError::ValidationError(m) if m.contains("whitespace")));
    }

    // ── seed_capability_override additional coverage ─────────────────

    #[test]
    fn seed_capability_override_openclaw_has_correct_flags() {
        let (caps, streaming) = seed_capability_override("llm-openclaw").unwrap();
        assert!(caps.supports_proxy_read);
        assert!(caps.supports_proxy_write);
        assert!(!caps.supports_proxy_binary_upload);
        assert!(caps.supports_direct_downstream_auth);
        assert!(!caps.supports_authoring_via_nyx);
        assert!(streaming);
    }

    #[test]
    fn seed_capability_overrides_match_elevenlabs_and_twilio_transports() {
        let (elevenlabs, elevenlabs_streaming) =
            seed_capability_override("api-elevenlabs").unwrap();
        assert!(elevenlabs.supports_proxy_binary_upload);
        assert!(elevenlabs.supports_websocket);
        assert!(elevenlabs.supports_streaming);
        assert!(elevenlabs_streaming);

        let (twilio, twilio_streaming) = seed_capability_override("api-twilio").unwrap();
        assert!(!twilio.supports_proxy_binary_upload);
        assert!(!twilio.supports_websocket);
        assert!(!twilio.supports_streaming);
        assert!(!twilio_streaming);
    }

    #[test]
    fn seed_capability_override_returns_none_for_empty_slug() {
        assert!(seed_capability_override("").is_none());
    }

    // ── reconcile_seeded_headers additional coverage ─────────────────

    #[test]
    fn reconcile_seeded_headers_single_seeded_entry() {
        let single_seed: &[SeededHeader] = &[SeededHeader {
            name: "x-only",
            value: "val",
            overridable: false,
            sensitive: false,
        }];
        let stored = vec![hdr("x-other", "v")];
        let merged = reconcile_seeded_headers(Some(&stored), single_seed)
            .expect("missing seeded entry should trigger merge");
        assert_eq!(merged.len(), 2);
        assert!(merged.iter().any(|h| h.name == "x-only"));
        assert!(merged.iter().any(|h| h.name == "x-other"));
    }

    #[test]
    fn reconcile_seeded_headers_all_present_returns_none() {
        let single_seed: &[SeededHeader] = &[SeededHeader {
            name: "x-present",
            value: "val",
            overridable: false,
            sensitive: false,
        }];
        let stored = vec![hdr("x-present", "custom-val")];
        assert!(reconcile_seeded_headers(Some(&stored), single_seed).is_none());
    }

    // ── DEFAULT_SERVICE_SEEDS content checks ────────────────────────

    #[test]
    fn default_service_seeds_all_have_provider_slugs() {
        for seed in DEFAULT_SERVICE_SEEDS {
            assert!(
                !seed.provider_slug.is_empty(),
                "seed '{}' has empty provider_slug",
                seed.service_slug
            );
        }
    }

    #[test]
    fn default_service_seeds_all_have_base_urls() {
        for seed in DEFAULT_SERVICE_SEEDS {
            assert!(
                !seed.base_url.is_empty(),
                "seed '{}' has empty base_url",
                seed.service_slug
            );
        }
    }

    #[test]
    fn stripe_seed_uses_stripe_apps_oauth_and_curated_read_operations() {
        let provider = MANAGED_OAUTH_PROVIDER_SEEDS
            .iter()
            .find(|seed| seed.slug == "stripe")
            .unwrap();
        assert_eq!(
            provider.authorization_url,
            "https://marketplace.stripe.com/oauth/v2/authorize"
        );
        assert_eq!(provider.token_url, "https://api.stripe.com/v1/oauth/token");
        assert_eq!(provider.token_endpoint_auth_method, "client_secret_basic");
        assert_eq!(provider.default_scopes, None);
        assert!(!provider.supports_pkce);
        let service = DEFAULT_SERVICE_SEEDS
            .iter()
            .find(|seed| seed.service_slug == "api-stripe")
            .unwrap();
        assert_eq!(service.base_url, "https://api.stripe.com");
        assert!(service.requires_user_credential);
        let spec = crate::services::catalog_spec_registry::spec_for_slug("api-stripe").unwrap();
        let paths = spec["paths"].as_object().unwrap();
        assert_eq!(paths.len(), 8);
        for item in paths.values() {
            assert_eq!(item.as_object().unwrap().len(), 1);
            assert_eq!(item["get"]["x-aevatar-tool"]["readOnly"], true);
        }
        assert_eq!(
            crate::services::scope_catalog::platform_scope_allowlist("stripe"),
            None
        );
    }

    #[test]
    fn managed_oauth_registry_is_static_and_excludes_google_super() {
        let mut slugs = std::collections::HashSet::new();
        for seed in MANAGED_OAUTH_PROVIDER_SEEDS {
            assert!(seed.authorization_url.starts_with("https://"));
            assert!(seed.token_url.starts_with("https://"));
            assert!(
                slugs.insert(seed.slug),
                "duplicate managed OAuth provider slug: {}",
                seed.slug
            );
            assert_ne!(seed.slug, "googlesuper");
        }
        assert!(slugs.len() >= 20);
    }

    #[test]
    fn managed_oauth_services_have_matching_provider_seeds() {
        for seed in DEFAULT_SERVICE_SEEDS {
            if !seed.service_slug.starts_with("api-") {
                continue;
            }
            let Some(provider) = MANAGED_OAUTH_PROVIDER_SEEDS
                .iter()
                .find(|provider| provider.slug == seed.provider_slug)
            else {
                continue;
            };
            assert_eq!(
                seed.service_slug,
                format!("api-{}", provider.slug),
                "managed OAuth service slug must be derived from its provider"
            );
            assert!(seed.requires_user_credential);
        }
    }

    // ── update_provider integration tests ──────────────────────────

    #[tokio::test]
    async fn update_provider_name_and_description() {
        let Some(db) = connect_test_database("prov_svc_upd_name").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("upd-name-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "Original",
            &slug,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            Some("old desc"),
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();

        let updated = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_pem: None,
                expected_signing_kid: None,
                apex_api_key: None,
                rotate_apex_signing_key: None,
                retire_apex_previous_keys: None,
                name: Some("Renamed".to_string()),
                description: Some("new desc".to_string()),
                is_active: None,
                authorization_url: None,
                token_url: None,
                revocation_url: None,
                revocation: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: None,
                authorization_nonce_required: None,
                oauth_resource: None,
                device_code_url: None,
                device_token_url: None,
                device_verification_url: None,
                hosted_callback_url: None,
                api_key_instructions: None,
                api_key_url: None,
                icon_url: None,
                documentation_url: None,
                credential_mode: None,
                token_endpoint_auth_method: None,
                token_request_encoding: None,
                oauth_request_headers: None,
                supports_oauth_scopes: None,
                extra_auth_params: None,
                device_code_format: None,
                client_id_param_name: None,
                clear_client_credentials: None,
            },
        )
        .await
        .unwrap();

        assert_eq!(updated.name, "Renamed");
        assert_eq!(updated.description.as_deref(), Some("new desc"));
        assert_eq!(updated.slug, slug, "slug must not change");
        assert!(updated.updated_at > created.updated_at);
    }

    #[tokio::test]
    async fn update_provider_deactivates() {
        let Some(db) = connect_test_database("prov_svc_upd_deact").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("deact-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "Active",
            &slug,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert!(created.is_active);

        let updated = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_pem: None,
                expected_signing_kid: None,
                apex_api_key: None,
                rotate_apex_signing_key: None,
                retire_apex_previous_keys: None,
                name: None,
                description: None,
                is_active: Some(false),
                authorization_url: None,
                token_url: None,
                revocation_url: None,
                revocation: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: None,
                authorization_nonce_required: None,
                oauth_resource: None,
                device_code_url: None,
                device_token_url: None,
                device_verification_url: None,
                hosted_callback_url: None,
                api_key_instructions: None,
                api_key_url: None,
                icon_url: None,
                documentation_url: None,
                credential_mode: None,
                token_endpoint_auth_method: None,
                token_request_encoding: None,
                oauth_request_headers: None,
                supports_oauth_scopes: None,
                extra_auth_params: None,
                device_code_format: None,
                client_id_param_name: None,
                clear_client_credentials: None,
            },
        )
        .await
        .unwrap();
        assert!(!updated.is_active);
    }

    #[tokio::test]
    async fn update_provider_returns_not_found_for_missing() {
        let Some(db) = connect_test_database("prov_svc_upd_nf").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let err = super::update_provider(
            &db,
            &enc,
            "nonexistent-id",
            super::ProviderUpdateInput {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_pem: None,
                expected_signing_kid: None,
                apex_api_key: None,
                rotate_apex_signing_key: None,
                retire_apex_previous_keys: None,
                name: Some("X".to_string()),
                description: None,
                is_active: None,
                authorization_url: None,
                token_url: None,
                revocation_url: None,
                revocation: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: None,
                authorization_nonce_required: None,
                oauth_resource: None,
                device_code_url: None,
                device_token_url: None,
                device_verification_url: None,
                hosted_callback_url: None,
                api_key_instructions: None,
                api_key_url: None,
                icon_url: None,
                documentation_url: None,
                credential_mode: None,
                token_endpoint_auth_method: None,
                token_request_encoding: None,
                oauth_request_headers: None,
                supports_oauth_scopes: None,
                extra_auth_params: None,
                device_code_format: None,
                client_id_param_name: None,
                clear_client_credentials: None,
            },
        )
        .await
        .expect_err("should not find");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn update_provider_rejects_invalid_credential_mode() {
        let Some(db) = connect_test_database("prov_svc_upd_bad_mode").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("upd-bm-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "Mode",
            &slug,
            "oauth2",
            "admin",
            "client_secret_post",
            Some(super::OAuthProviderInput {
                authorization_url: "https://auth.example.com/auth".to_string(),
                token_url: "https://auth.example.com/token".to_string(),
                revocation_url: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: false,
            }),
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();

        let err = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_pem: None,
                expected_signing_kid: None,
                apex_api_key: None,
                rotate_apex_signing_key: None,
                retire_apex_previous_keys: None,
                name: None,
                description: None,
                is_active: None,
                authorization_url: None,
                token_url: None,
                revocation_url: None,
                revocation: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: None,
                authorization_nonce_required: None,
                oauth_resource: None,
                device_code_url: None,
                device_token_url: None,
                device_verification_url: None,
                hosted_callback_url: None,
                api_key_instructions: None,
                api_key_url: None,
                icon_url: None,
                documentation_url: None,
                credential_mode: Some("invalid_mode".to_string()),
                token_endpoint_auth_method: None,
                token_request_encoding: None,
                oauth_request_headers: None,
                supports_oauth_scopes: None,
                extra_auth_params: None,
                device_code_format: None,
                client_id_param_name: None,
                clear_client_credentials: None,
            },
        )
        .await
        .expect_err("invalid credential_mode");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn update_provider_rejects_non_admin_mode_for_api_key_type() {
        let Some(db) = connect_test_database("prov_svc_upd_ak_mode").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("upd-ak-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "AK",
            &slug,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();

        let err = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_pem: None,
                expected_signing_kid: None,
                apex_api_key: None,
                rotate_apex_signing_key: None,
                retire_apex_previous_keys: None,
                name: None,
                description: None,
                is_active: None,
                authorization_url: None,
                token_url: None,
                revocation_url: None,
                revocation: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: None,
                authorization_nonce_required: None,
                oauth_resource: None,
                device_code_url: None,
                device_token_url: None,
                device_verification_url: None,
                hosted_callback_url: None,
                api_key_instructions: None,
                api_key_url: None,
                icon_url: None,
                documentation_url: None,
                credential_mode: Some("user".to_string()),
                token_endpoint_auth_method: None,
                token_request_encoding: None,
                oauth_request_headers: None,
                supports_oauth_scopes: None,
                extra_auth_params: None,
                device_code_format: None,
                client_id_param_name: None,
                clear_client_credentials: None,
            },
        )
        .await
        .expect_err("api_key must remain admin");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn update_provider_rejects_non_admin_mode_for_telegram_widget_type() {
        let Some(db) = connect_test_database("prov_svc_upd_tw_mode").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        // Insert a telegram_widget provider directly since create_provider needs
        // a TelegramWidgetProviderInput with bot credentials.
        let mut tw = make_test_provider(&format!("tw-{}", Uuid::new_v4()), "telegram_widget");
        tw.credential_mode = "admin".to_string();
        db.collection::<ProviderConfig>(COLLECTION_NAME)
            .insert_one(&tw)
            .await
            .unwrap();

        let err = super::update_provider(
            &db,
            &enc,
            &tw.id,
            super::ProviderUpdateInput {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_pem: None,
                expected_signing_kid: None,
                apex_api_key: None,
                rotate_apex_signing_key: None,
                retire_apex_previous_keys: None,
                name: None,
                description: None,
                is_active: None,
                authorization_url: None,
                token_url: None,
                revocation_url: None,
                revocation: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: None,
                authorization_nonce_required: None,
                oauth_resource: None,
                device_code_url: None,
                device_token_url: None,
                device_verification_url: None,
                hosted_callback_url: None,
                api_key_instructions: None,
                api_key_url: None,
                icon_url: None,
                documentation_url: None,
                credential_mode: Some("user".to_string()),
                token_endpoint_auth_method: None,
                token_request_encoding: None,
                oauth_request_headers: None,
                supports_oauth_scopes: None,
                extra_auth_params: None,
                device_code_format: None,
                client_id_param_name: None,
                clear_client_credentials: None,
            },
        )
        .await
        .expect_err("telegram_widget must be admin");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn update_provider_rejects_invalid_token_endpoint_auth_method() {
        let Some(db) = connect_test_database("prov_svc_upd_bad_auth").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("upd-ba-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "AuthM",
            &slug,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();

        let err = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_pem: None,
                expected_signing_kid: None,
                apex_api_key: None,
                rotate_apex_signing_key: None,
                retire_apex_previous_keys: None,
                name: None,
                description: None,
                is_active: None,
                authorization_url: None,
                token_url: None,
                revocation_url: None,
                revocation: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: None,
                authorization_nonce_required: None,
                oauth_resource: None,
                device_code_url: None,
                device_token_url: None,
                device_verification_url: None,
                hosted_callback_url: None,
                api_key_instructions: None,
                api_key_url: None,
                icon_url: None,
                documentation_url: None,
                credential_mode: None,
                token_endpoint_auth_method: Some("bearer_magic".to_string()),
                token_request_encoding: None,
                oauth_request_headers: None,
                supports_oauth_scopes: None,
                extra_auth_params: None,
                device_code_format: None,
                client_id_param_name: None,
                clear_client_credentials: None,
            },
        )
        .await
        .expect_err("invalid auth method");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn update_provider_rejects_invalid_device_code_format() {
        let Some(db) = connect_test_database("prov_svc_upd_bad_dcf").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("upd-dcf-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "DCF",
            &slug,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();

        let err = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_pem: None,
                expected_signing_kid: None,
                apex_api_key: None,
                rotate_apex_signing_key: None,
                retire_apex_previous_keys: None,
                name: None,
                description: None,
                is_active: None,
                authorization_url: None,
                token_url: None,
                revocation_url: None,
                revocation: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: None,
                authorization_nonce_required: None,
                oauth_resource: None,
                device_code_url: None,
                device_token_url: None,
                device_verification_url: None,
                hosted_callback_url: None,
                api_key_instructions: None,
                api_key_url: None,
                icon_url: None,
                documentation_url: None,
                credential_mode: None,
                token_endpoint_auth_method: None,
                token_request_encoding: None,
                oauth_request_headers: None,
                supports_oauth_scopes: None,
                extra_auth_params: None,
                device_code_format: Some("magic".to_string()),
                client_id_param_name: None,
                clear_client_credentials: None,
            },
        )
        .await
        .expect_err("invalid device_code_format");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn update_provider_encrypts_client_id_and_secret() {
        let Some(db) = connect_test_database("prov_svc_upd_enc").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("upd-enc-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "Enc",
            &slug,
            "oauth2",
            "admin",
            "client_secret_post",
            Some(super::OAuthProviderInput {
                authorization_url: "https://auth.example.com/auth".to_string(),
                token_url: "https://auth.example.com/token".to_string(),
                revocation_url: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: false,
            }),
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert!(created.client_id_encrypted.is_none());

        let updated = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_pem: None,
                expected_signing_kid: None,
                apex_api_key: None,
                rotate_apex_signing_key: None,
                retire_apex_previous_keys: None,
                name: None,
                description: None,
                is_active: None,
                authorization_url: None,
                token_url: None,
                revocation_url: None,
                revocation: None,
                default_scopes: None,
                client_id: Some("my-client-id".to_string()),
                client_secret: Some("my-secret".to_string()),
                supports_pkce: None,
                authorization_nonce_required: None,
                oauth_resource: None,
                device_code_url: None,
                device_token_url: None,
                device_verification_url: None,
                hosted_callback_url: None,
                api_key_instructions: None,
                api_key_url: None,
                icon_url: None,
                documentation_url: None,
                credential_mode: None,
                token_endpoint_auth_method: None,
                token_request_encoding: None,
                oauth_request_headers: None,
                supports_oauth_scopes: None,
                extra_auth_params: None,
                device_code_format: None,
                client_id_param_name: None,
                clear_client_credentials: None,
            },
        )
        .await
        .unwrap();
        assert!(
            updated.client_id_encrypted.is_some(),
            "client_id should be encrypted after update"
        );
        assert!(
            updated.client_secret_encrypted.is_some(),
            "client_secret should be encrypted after update"
        );
    }

    #[tokio::test]
    async fn update_provider_updates_oauth_urls() {
        let Some(db) = connect_test_database("prov_svc_upd_urls").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("upd-urls-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "URLs",
            &slug,
            "oauth2",
            "user",
            "client_secret_post",
            Some(super::OAuthProviderInput {
                authorization_url: "https://old.example.com/auth".to_string(),
                token_url: "https://old.example.com/token".to_string(),
                revocation_url: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: false,
            }),
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();

        let updated = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_pem: None,
                expected_signing_kid: None,
                apex_api_key: None,
                rotate_apex_signing_key: None,
                retire_apex_previous_keys: None,
                name: None,
                description: None,
                is_active: None,
                authorization_url: Some("https://new.example.com/auth".to_string()),
                token_url: Some("https://new.example.com/token".to_string()),
                revocation_url: Some("https://example.com/revoke".to_string()),
                revocation: None,
                default_scopes: Some(vec!["email".to_string()]),
                client_id: None,
                client_secret: None,
                supports_pkce: Some(true),
                authorization_nonce_required: None,
                oauth_resource: None,
                device_code_url: Some("https://new.example.com/device".to_string()),
                device_token_url: Some("https://new.example.com/devtoken".to_string()),
                device_verification_url: Some("https://new.example.com/verify".to_string()),
                hosted_callback_url: Some("https://new.example.com/callback".to_string()),
                api_key_instructions: Some("new instructions".to_string()),
                api_key_url: Some("https://new.example.com/keys".to_string()),
                icon_url: Some("https://new.example.com/icon.png".to_string()),
                documentation_url: Some("https://new.example.com/docs".to_string()),
                credential_mode: Some("both".to_string()),
                token_endpoint_auth_method: Some("client_secret_basic".to_string()),
                token_request_encoding: None,
                oauth_request_headers: None,
                supports_oauth_scopes: None,
                extra_auth_params: Some(std::collections::HashMap::from([(
                    "prompt".to_string(),
                    "consent".to_string(),
                )])),
                device_code_format: None,
                client_id_param_name: None,
                clear_client_credentials: None,
            },
        )
        .await
        .unwrap();

        assert_eq!(
            updated.authorization_url.as_deref(),
            Some("https://new.example.com/auth")
        );
        assert_eq!(
            updated.token_url.as_deref(),
            Some("https://new.example.com/token")
        );
        assert_eq!(
            updated.revocation_url.as_deref(),
            Some("https://example.com/revoke")
        );
        assert_eq!(updated.default_scopes, Some(vec!["email".to_string()]));
        assert!(updated.supports_pkce);
        assert_eq!(
            updated.device_code_url.as_deref(),
            Some("https://new.example.com/device")
        );
        assert_eq!(
            updated.device_token_url.as_deref(),
            Some("https://new.example.com/devtoken")
        );
        assert_eq!(
            updated.device_verification_url.as_deref(),
            Some("https://new.example.com/verify")
        );
        assert_eq!(
            updated.hosted_callback_url.as_deref(),
            Some("https://new.example.com/callback")
        );
        assert_eq!(
            updated.api_key_instructions.as_deref(),
            Some("new instructions")
        );
        assert_eq!(
            updated.api_key_url.as_deref(),
            Some("https://new.example.com/keys")
        );
        assert_eq!(
            updated.icon_url.as_deref(),
            Some("https://new.example.com/icon.png")
        );
        assert_eq!(
            updated.documentation_url.as_deref(),
            Some("https://new.example.com/docs")
        );
        assert_eq!(updated.credential_mode, "both");
        assert_eq!(updated.token_endpoint_auth_method, "client_secret_basic");
        assert!(updated.extra_auth_params.is_some());
    }

    #[tokio::test]
    async fn authorization_nonce_provider_crud_preserves_omissions_and_validates_effective_config()
    {
        let db = connect_test_database("auth_nonce_crud")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        let provider = create_oauth_provider_with_revocation(&db, None, None).await;
        assert!(!provider.authorization_nonce_required);
        let update =
            |required, url: Option<&str>, param: Option<&str>| super::ProviderUpdateInput {
                authorization_nonce_required: required,
                authorization_url: url.map(str::to_string),
                client_id_param_name: param.map(str::to_string),
                ..Default::default()
            };
        for (url, param) in [
            (Some("https://example.com/auth?nonce=static"), None),
            (Some("https://example.com/auth?%6eonce="), None),
            (Some("https://example.com/auth#fragment"), None),
            (None, Some(" nonce ")),
        ] {
            assert!(matches!(
                super::update_provider(&db, &enc, &provider.id, update(Some(true), url, param))
                    .await,
                Err(AppError::ValidationError(_))
            ));
            assert!(
                !super::get_provider(&db, &provider.id)
                    .await
                    .unwrap()
                    .authorization_nonce_required
            );
        }
        super::update_provider(&db, &enc, &provider.id, update(Some(true), None, None))
            .await
            .unwrap();
        let renamed = super::update_provider(
            &db,
            &enc,
            &provider.id,
            super::ProviderUpdateInput {
                name: Some("Older client changed name".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(renamed.authorization_nonce_required);
        for changes in [
            update(None, Some("https://example.com/auth?nonce=static"), None),
            update(None, Some("https://example.com/auth?%6eonce="), None),
            update(None, Some("https://example.com/auth#fragment"), None),
            update(None, None, Some(" nonce ")),
        ] {
            assert!(matches!(
                super::update_provider(&db, &enc, &provider.id, changes).await,
                Err(AppError::ValidationError(_))
            ));
        }
        let cleared =
            super::update_provider(&db, &enc, &provider.id, update(None, None, Some("  ")))
                .await
                .unwrap();
        assert_eq!(cleared.client_id_param_name, None);
        let disabled = super::update_provider(
            &db,
            &enc,
            &provider.id,
            update(
                Some(false),
                Some("https://example.com/auth?nonce=legacy#legacy"),
                Some(" nonce "),
            ),
        )
        .await
        .unwrap();
        assert!(!disabled.authorization_nonce_required);
        assert_eq!(disabled.client_id_param_name.as_deref(), Some("nonce"));
        assert!(
            super::update_provider(&db, &enc, &provider.id, update(Some(true), None, None))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn authorization_nonce_create_rejects_conflicts_before_persistence_and_non_oauth2() {
        let db = connect_test_database("auth_nonce_create")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        for (provider_type, required, endpoint, param, valid) in [
            ("oauth2", true, "https://example.com/auth", None, true),
            (
                "oauth2",
                true,
                "https://example.com/auth?nonce=x",
                None,
                false,
            ),
            (
                "oauth2",
                true,
                "https://example.com/auth?%6eonce=x",
                None,
                false,
            ),
            ("oauth2", true, "https://example.com/auth#x", None, false),
            (
                "oauth2",
                true,
                "https://example.com/auth",
                Some(" nonce "),
                false,
            ),
            (
                "oauth2",
                false,
                "https://example.com/auth?nonce=x#x",
                Some("nonce"),
                true,
            ),
            ("api_key", true, "https://example.com/auth", None, false),
            ("api_key", false, "https://example.com/auth", None, true),
            ("device_code", true, "https://example.com/auth", None, false),
            (
                "telegram_widget",
                true,
                "https://example.com/auth",
                None,
                false,
            ),
        ] {
            let slug = Uuid::new_v4().to_string();
            let created = super::create_provider_with_revocation(
                &db,
                &enc,
                "Nonce test",
                &slug,
                provider_type,
                if provider_type == "oauth2" {
                    "user"
                } else {
                    "admin"
                },
                "client_secret_post",
                (provider_type == "oauth2").then(|| super::OAuthProviderInput {
                    authorization_url: endpoint.into(),
                    token_url: "https://example.com/token".into(),
                    revocation_url: None,
                    default_scopes: Some(vec!["hubstaff:read".into()]),
                    client_id: None,
                    client_secret: None,
                    supports_pkce: true,
                }),
                None,
                None,
                None,
                None,
                None,
                None,
                "admin",
                None,
                None,
                param,
                None,
                None,
                Default::default(),
                true,
                required,
                None,
            )
            .await;
            assert_eq!(
                created.is_ok(),
                valid,
                "{provider_type} {required} {endpoint} {param:?}"
            );
            assert_eq!(
                db.collection::<ProviderConfig>(COLLECTION_NAME)
                    .count_documents(doc! {"slug":&slug})
                    .await
                    .unwrap(),
                u64::from(valid)
            );
            if let Ok(provider) = created {
                assert_eq!(provider.authorization_nonce_required, required);
                if provider_type == "api_key" {
                    assert!(matches!(
                        super::update_provider(
                            &db,
                            &enc,
                            &provider.id,
                            super::ProviderUpdateInput {
                                authorization_nonce_required: Some(true),
                                ..Default::default()
                            }
                        )
                        .await,
                        Err(AppError::ValidationError(_))
                    ));
                }
            }
        }
    }

    #[tokio::test]
    async fn authorization_nonce_update_guards_detect_concurrent_enable_and_config_edits() {
        let db = connect_test_database("auth_nonce_guards")
            .await
            .expect("MongoDB required");
        let provider = create_oauth_provider_with_revocation(&db, None, None).await;
        let url_edit = super::ProviderUpdateInput {
            authorization_url: Some("https://example.com/new".into()),
            ..Default::default()
        };
        let enable = super::ProviderUpdateInput {
            authorization_nonce_required: Some(true),
            ..Default::default()
        };
        let mut disabled_guard =
            super::authorization_nonce_update_guard(&provider, &url_edit).unwrap();
        assert_eq!(
            disabled_guard,
            doc! {"authorization_nonce_required":{"$ne":true}}
        );
        let mut enabled_guard =
            super::authorization_nonce_update_guard(&provider, &enable).unwrap();
        assert!(enabled_guard.contains_key("authorization_url"));
        assert!(enabled_guard.contains_key("client_id_param_name"));
        assert!(
            super::authorization_nonce_update_guard(
                &provider,
                &super::ProviderUpdateInput::default()
            )
            .is_none()
        );
        assert!(
            super::authorization_nonce_update_guard(
                &provider,
                &super::ProviderUpdateInput {
                    authorization_nonce_required: Some(false),
                    authorization_url: Some("https://example.com/auth?nonce=legacy".into()),
                    ..Default::default()
                }
            )
            .is_none()
        );
        disabled_guard.insert("_id", &provider.id);
        enabled_guard.insert("_id", &provider.id);
        let rows = db.collection::<bson::Document>(COLLECTION_NAME);
        // Keep updated_at identical: actual field comparisons must detect drift.
        rows.update_one(
            doc! {"_id":&provider.id},
            doc! {"$set":{"authorization_url":"https://example.com/concurrent?nonce=static"}},
        )
        .await
        .unwrap();
        assert_eq!(
            rows.update_one(
                enabled_guard,
                doc! {"$set":{"authorization_nonce_required":true}}
            )
            .await
            .unwrap()
            .matched_count,
            0
        );
        // Ordinary disabled edits retain their previous concurrency behavior.
        assert_eq!(
            rows.update_one(
                disabled_guard.clone(),
                doc! {"$set":{"authorization_url":"https://example.com/other"}}
            )
            .await
            .unwrap()
            .matched_count,
            1
        );
        rows.update_one(
            doc! {"_id":&provider.id},
            doc! {"$set":{"authorization_nonce_required":true}},
        )
        .await
        .unwrap();
        assert_eq!(
            rows.update_one(
                disabled_guard,
                doc! {"$set":{"authorization_url":"https://example.com/auth?nonce=static"}}
            )
            .await
            .unwrap()
            .matched_count,
            0
        );
        let enabled = super::get_provider(&db, &provider.id).await.unwrap();
        let mut edit_guard = super::authorization_nonce_update_guard(&enabled, &url_edit).unwrap();
        edit_guard.insert("_id", &provider.id);
        rows.update_one(
            doc! {"_id":&provider.id},
            doc! {"$set":{"client_id_param_name":"app_id"}},
        )
        .await
        .unwrap();
        assert_eq!(
            rows.update_one(
                edit_guard,
                doc! {"$set":{"authorization_url":"https://example.com/new"}}
            )
            .await
            .unwrap()
            .matched_count,
            0
        );
        assert!(matches!(
            super::provider_update_miss_error(&db, &provider.id, false, true)
                .await
                .unwrap(),
            AppError::Conflict(_)
        ));
        rows.delete_one(doc! {"_id":&provider.id}).await.unwrap();
        assert!(matches!(
            super::provider_update_miss_error(&db, &provider.id, false, true)
                .await
                .unwrap(),
            AppError::NotFound(_)
        ));
        assert!(matches!(
            super::provider_update_miss_error(&db, &provider.id, true, true)
                .await
                .unwrap(),
            AppError::Conflict(_)
        ));
    }

    async fn create_oauth_provider_with_revocation(
        db: &mongodb::Database,
        legacy_revocation_url: Option<&str>,
        revocation: Option<RevocationConfig>,
    ) -> ProviderConfig {
        let enc = test_encryption_keys();
        let slug = format!("revocation-admin-{}", Uuid::new_v4());
        super::create_provider_with_revocation(
            db,
            &enc,
            "Revocation Admin Test",
            &slug,
            "oauth2",
            "user",
            "client_secret_post",
            Some(super::OAuthProviderInput {
                authorization_url: "https://example.com/authorize".to_string(),
                token_url: "https://example.com/token".to_string(),
                revocation_url: legacy_revocation_url.map(str::to_string),
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: true,
            }),
            None,
            None,
            None,
            None,
            None,
            None,
            "admin-user",
            None,
            None,
            None,
            revocation,
            None,
            Default::default(),
            true,
            false,
            None,
        )
        .await
        .expect("provider should be created")
    }

    #[tokio::test]
    async fn create_provider_normalizes_structured_and_legacy_revocation() {
        let Some(db) = connect_test_database("prov_svc_revocation_create").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };

        let rfc7009 = create_oauth_provider_with_revocation(
            &db,
            None,
            Some(RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: "rfc7009".to_string(),
                url: "https://example.com/revoke-rfc7009".to_string(),
                auth: "post".to_string(),
                revokes_grant: false,
            }),
        )
        .await;
        assert_eq!(
            rfc7009.revocation_url.as_deref(),
            Some("https://example.com/revoke-rfc7009")
        );
        assert_eq!(rfc7009.revocation.as_ref().unwrap().auth, "post");
        assert_eq!(rfc7009.revocation_seed_version, 1);

        let vendor = create_oauth_provider_with_revocation(
            &db,
            Some("https://example.com/deprecated-alias"),
            Some(RevocationConfig {
                effect_scope: Some(
                    crate::models::provider_config::RevocationEffectScope::RequestScoped,
                ),
                request_encoding: "form".to_string(),
                style: "github".to_string(),
                url: "https://api.github.com/applications".to_string(),
                auth: "inherit".to_string(),
                revokes_grant: true,
            }),
        )
        .await;
        assert_eq!(vendor.revocation.as_ref().unwrap().style, "github");
        assert!(vendor.revocation_url.is_none());
        assert_eq!(vendor.revocation_seed_version, 1);

        let legacy = create_oauth_provider_with_revocation(
            &db,
            Some("https://example.com/revoke-legacy"),
            None,
        )
        .await;
        let lifted = legacy.revocation.as_ref().expect("legacy alias is lifted");
        assert_eq!(lifted.style, "rfc7009");
        assert_eq!(lifted.auth, "inherit");
        assert!(!lifted.revokes_grant);
        assert_eq!(legacy.revocation_url, Some(lifted.url.clone()));
        assert_eq!(legacy.revocation_seed_version, 1);
    }

    #[tokio::test]
    async fn update_provider_keeps_revocation_alias_coherent() {
        let Some(db) = connect_test_database("prov_svc_revocation_update").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let mut provider =
            make_test_provider(&format!("revocation-update-{}", Uuid::new_v4()), "oauth2");
        provider.revocation_url = Some("https://example.com/original".to_string());
        provider.revocation = Some(RevocationConfig {
            effect_scope: None,
            request_encoding: "form".to_string(),
            style: "rfc7009".to_string(),
            url: "https://example.com/original".to_string(),
            auth: "inherit".to_string(),
            revokes_grant: false,
        });
        db.collection::<ProviderConfig>(COLLECTION_NAME)
            .insert_one(&provider)
            .await
            .unwrap();

        let preserved = super::update_provider(
            &db,
            &enc,
            &provider.id,
            super::ProviderUpdateInput {
                name: Some("Preserved".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(preserved.revocation, provider.revocation);
        assert_eq!(preserved.revocation_url, provider.revocation_url);
        assert_eq!(preserved.revocation_seed_version, 0);

        let vendor = super::update_provider(
            &db,
            &enc,
            &provider.id,
            super::ProviderUpdateInput {
                revocation: Some(Some(RevocationConfig {
                    effect_scope: None,
                    request_encoding: "form".to_string(),
                    style: "github".to_string(),
                    url: "https://api.github.com/applications".to_string(),
                    auth: "basic".to_string(),
                    revokes_grant: true,
                })),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(vendor.revocation.as_ref().unwrap().style, "github");
        assert!(vendor.revocation_url.is_none());
        assert_eq!(vendor.revocation_seed_version, 1);

        let rfc7009 = super::update_provider(
            &db,
            &enc,
            &provider.id,
            super::ProviderUpdateInput {
                revocation: Some(Some(RevocationConfig {
                    effect_scope: None,
                    request_encoding: "form".to_string(),
                    style: "rfc7009".to_string(),
                    url: "https://example.com/new-rfc7009".to_string(),
                    auth: "none".to_string(),
                    revokes_grant: false,
                })),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            rfc7009.revocation_url.as_deref(),
            Some("https://example.com/new-rfc7009")
        );
        assert_eq!(rfc7009.revocation.as_ref().unwrap().auth, "none");

        let cleared = super::update_provider(
            &db,
            &enc,
            &provider.id,
            super::ProviderUpdateInput {
                revocation: Some(None),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(cleared.revocation.is_none());
        assert!(cleared.revocation_url.is_none());
        assert_eq!(cleared.revocation_seed_version, 1);

        let legacy = super::update_provider(
            &db,
            &enc,
            &provider.id,
            super::ProviderUpdateInput {
                revocation_url: Some("https://example.com/legacy-update".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let lifted = legacy.revocation.as_ref().expect("legacy alias is lifted");
        assert_eq!(lifted.style, "rfc7009");
        assert_eq!(lifted.auth, "inherit");
        assert_eq!(legacy.revocation_url, Some(lifted.url.clone()));
        assert_eq!(legacy.revocation_seed_version, 1);
    }

    #[tokio::test]
    async fn validate_revocation_config_rejects_invalid_admin_input() {
        let valid = RevocationConfig {
            effect_scope: None,
            request_encoding: "form".to_string(),
            style: "rfc7009".to_string(),
            url: "https://example.com/revoke".to_string(),
            auth: "inherit".to_string(),
            revokes_grant: false,
        };

        for provider_type in ["api_key", "telegram_widget"] {
            let err = super::validate_revocation_config(provider_type, &valid)
                .await
                .expect_err("non-OAuth provider type must reject revocation");
            assert!(matches!(err, AppError::ValidationError(_)));
        }

        for (style, auth, url) in [
            ("unknown", "inherit", "https://example.com/revoke"),
            ("rfc7009", "unknown", "https://example.com/revoke"),
            ("rfc7009", "inherit", "http://example.com/revoke"),
            (
                "rfc7009",
                "inherit",
                "https://user:password@example.com/revoke",
            ),
            ("rfc7009", "inherit", "https://127.0.0.1/revoke"),
        ] {
            let config = RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: style.to_string(),
                url: url.to_string(),
                auth: auth.to_string(),
                revokes_grant: false,
            };
            let err = super::validate_revocation_config("oauth2", &config)
                .await
                .expect_err("invalid revocation input must be rejected");
            assert!(matches!(err, AppError::ValidationError(_)));
        }
    }

    #[test]
    fn trusted_seed_revocation_validation_does_not_require_dns() {
        let mut provider = make_test_provider("offline-revocation-seed", "oauth2");
        provider.revocation = Some(RevocationConfig {
            effect_scope: None,
            request_encoding: "form".to_string(),
            style: "rfc7009".to_string(),
            url: "https://does-not-resolve.invalid/revoke".to_string(),
            auth: "none".to_string(),
            revokes_grant: false,
        });

        super::validate_seeded_provider_options(&provider)
            .expect("trusted seed validation must be independent of DNS");
    }

    #[test]
    fn trusted_seed_validation_rejects_invalid_request_options() {
        let mut provider = make_test_provider("invalid-seed-options", "oauth2");
        provider.token_request_encoding = Some("xml".into());
        assert!(super::validate_seeded_provider_options(&provider).is_err());
        provider.token_request_encoding = Some("json".into());
        provider
            .oauth_request_headers
            .insert("X-API-Key".into(), "credential-sentinel".into());
        assert!(super::validate_seeded_provider_options(&provider).is_err());
        provider.oauth_request_headers.clear();
        provider.revocation = Some(RevocationConfig {
            effect_scope: None,
            request_encoding: "xml".into(),
            style: "rfc7009".into(),
            url: "https://does-not-resolve.invalid/revoke".into(),
            auth: "inherit".into(),
            revokes_grant: false,
        });
        assert!(super::validate_seeded_provider_options(&provider).is_err());
    }

    // ── create_provider with device_code config ────────────────────

    #[tokio::test]
    async fn create_provider_device_code_stores_fields() {
        let Some(db) = connect_test_database("prov_svc_dc_create").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("dc-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "DevCode",
            &slug,
            "device_code",
            "admin",
            "client_secret_post",
            None,
            None,
            Some(super::DeviceCodeProviderInput {
                authorization_url: "https://auth.example.com/authorize".to_string(),
                token_url: "https://auth.example.com/token".to_string(),
                device_code_url: "https://auth.example.com/device/code".to_string(),
                device_token_url: "https://auth.example.com/device/token".to_string(),
                device_verification_url: Some("https://auth.example.com/device/verify".to_string()),
                hosted_callback_url: Some("https://auth.example.com/callback".to_string()),
                default_scopes: Some(vec!["openid".to_string()]),
                client_id: Some("dc-client-id".to_string()),
                client_secret: Some("dc-secret".to_string()),
                supports_pkce: true,
            }),
            None,
            Some("A device code provider"),
            None,
            None,
            "test",
            None,
            Some("openai"),
            None,
        )
        .await
        .unwrap();

        assert_eq!(created.provider_type, "device_code");
        assert_eq!(
            created.authorization_url.as_deref(),
            Some("https://auth.example.com/authorize")
        );
        assert_eq!(
            created.token_url.as_deref(),
            Some("https://auth.example.com/token")
        );
        assert_eq!(
            created.device_code_url.as_deref(),
            Some("https://auth.example.com/device/code")
        );
        assert_eq!(
            created.device_token_url.as_deref(),
            Some("https://auth.example.com/device/token")
        );
        assert_eq!(
            created.device_verification_url.as_deref(),
            Some("https://auth.example.com/device/verify")
        );
        assert_eq!(
            created.hosted_callback_url.as_deref(),
            Some("https://auth.example.com/callback")
        );
        assert_eq!(created.default_scopes, Some(vec!["openid".to_string()]));
        assert!(created.client_id_encrypted.is_some());
        assert!(created.client_secret_encrypted.is_some());
        assert!(created.supports_pkce);
        assert_eq!(created.device_code_format, "openai");
    }

    // ── create_provider with telegram_widget config ────────────────

    #[tokio::test]
    async fn create_provider_telegram_widget_encrypts_bot_token() {
        let Some(db) = connect_test_database("prov_svc_tw_create").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("tw-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "Telegram",
            &slug,
            "telegram_widget",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            Some(super::TelegramWidgetProviderInput {
                bot_token: "123456789:ABCdefGHI_jklMNOpqrSTUvwx".to_string(),
                bot_username: "@NyxTestBot".to_string(),
            }),
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();

        assert_eq!(created.provider_type, "telegram_widget");
        assert!(
            created.client_secret_encrypted.is_some(),
            "bot token should be encrypted"
        );
        assert_eq!(
            created.client_id_param_name.as_deref(),
            Some("NyxTestBot"),
            "bot username should be normalized (@ stripped)"
        );
    }

    // ── create_provider with extra_auth_params ─────────────────────

    #[tokio::test]
    async fn create_provider_stores_extra_auth_params() {
        let Some(db) = connect_test_database("prov_svc_extra_params").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("eap-{}", Uuid::new_v4());
        let extra = std::collections::HashMap::from([
            ("access_type".to_string(), "offline".to_string()),
            ("prompt".to_string(), "consent".to_string()),
        ]);
        let created = super::create_provider(
            &db,
            &enc,
            "Extra",
            &slug,
            "oauth2",
            "user",
            "client_secret_post",
            Some(super::OAuthProviderInput {
                authorization_url: "https://auth.example.com/auth".to_string(),
                token_url: "https://auth.example.com/token".to_string(),
                revocation_url: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: false,
            }),
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            Some(extra.clone()),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(created.extra_auth_params, Some(extra));
    }

    // ── create_provider with client_id_param_name ──────────────────

    #[tokio::test]
    async fn create_provider_stores_client_id_param_name() {
        let Some(db) = connect_test_database("prov_svc_cidpn").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("cidpn-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "TikTok-ish",
            &slug,
            "oauth2",
            "user",
            "client_secret_post",
            Some(super::OAuthProviderInput {
                authorization_url: "https://tiktok.example.com/auth".to_string(),
                token_url: "https://tiktok.example.com/token".to_string(),
                revocation_url: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: false,
            }),
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            Some("client_key"),
        )
        .await
        .unwrap();
        assert_eq!(created.client_id_param_name.as_deref(), Some("client_key"));
    }

    // ── seed_default_providers idempotency ─────────────────────────

    #[tokio::test]
    async fn seed_default_providers_is_idempotent() {
        let Some(db) = connect_test_database("prov_svc_seed_idem").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        // First call seeds providers
        super::seed_default_providers(&db, &enc).await.unwrap();
        let count_1 = db
            .collection::<ProviderConfig>(COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap();
        assert!(count_1 > 0, "should have seeded at least one provider");

        // Second call should be a no-op
        super::seed_default_providers(&db, &enc).await.unwrap();
        let count_2 = db
            .collection::<ProviderConfig>(COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap();
        assert_eq!(count_1, count_2, "idempotent: count must not change");
    }

    #[tokio::test]
    async fn cloud_oauth_seeding_preserves_operator_settings_and_data_api() {
        let db = seed_default_catalog("cloud_oauth_seeding")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        let providers = db.collection::<ProviderConfig>(COLLECTION_NAME);
        let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        let requirements = db.collection::<ServiceProviderRequirement>(REQUIREMENTS);
        let mut identities = Vec::new();
        for (slug, service_slug) in [
            ("cloudflare", "api-cloudflare"),
            ("supabase-management", "api-supabase-management"),
            ("railway", "api-railway"),
        ] {
            let mut provider = super::get_provider_by_slug(&db, slug).await.unwrap();
            let service = services
                .find_one(doc! { "slug": service_slug })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(provider.credential_mode, "both");
            assert!(provider.supports_pkce);
            assert_eq!(provider.token_endpoint_auth_method, "client_secret_basic");
            assert_eq!(
                service.provider_config_id.as_deref(),
                Some(provider.id.as_str())
            );
            assert_eq!(service.service_category, "connection");
            assert!(service.requires_user_credential);
            let requirement = requirements
                .find_one(doc! { "service_id": &service.id })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(requirement.provider_config_id, provider.id);
            assert_eq!(requirement.injection_method, "bearer");
            assert_eq!(requirement.injection_key.as_deref(), Some("Authorization"));
            assert!(crate::services::catalog_spec_registry::spec_for_slug(service_slug).is_some());
            let client_id = fixtures::provider(
                &provider.id,
                "client_id_encrypted",
                b"configured-cloud-client",
            )
            .await;
            let client_secret = fixtures::provider(
                &provider.id,
                "client_secret_encrypted",
                b"configured-cloud-secret",
            )
            .await;
            identities.push((
                slug,
                provider.id.clone(),
                service_slug,
                service.id,
                client_id.clone(),
                client_secret.clone(),
            ));
            provider.credential_mode = "admin".into();
            provider.client_id_encrypted = Some(client_id.clone());
            provider.client_secret_encrypted = Some(client_secret.clone());
            providers
                .replace_one(doc! { "_id": &provider.id }, provider)
                .await
                .unwrap();
        }
        let provider_count = providers.count_documents(doc! {}).await.unwrap();
        let service_count = services.count_documents(doc! {}).await.unwrap();
        for _ in 0..2 {
            super::seed_default_providers(&db, &enc).await.unwrap();
            super::seed_default_services(&db, &enc).await.unwrap();
            for (slug, provider_id, service_slug, service_id, client_id, client_secret) in
                &identities
            {
                let provider = super::get_provider_by_slug(&db, slug).await.unwrap();
                assert_eq!(&provider.id, provider_id);
                assert_eq!(provider.credential_mode, "admin");
                assert_eq!(provider.client_id_encrypted.as_ref(), Some(client_id));
                assert_eq!(
                    provider.client_secret_encrypted.as_ref(),
                    Some(client_secret)
                );
                let service = services
                    .find_one(doc! { "slug": *service_slug })
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(&service.id, service_id);
                assert_eq!(
                    requirements
                        .count_documents(doc! { "service_id": service_id })
                        .await
                        .unwrap(),
                    1
                );
            }
        }
        assert_eq!(
            providers.count_documents(doc! {}).await.unwrap(),
            provider_count
        );
        assert_eq!(
            services.count_documents(doc! {}).await.unwrap(),
            service_count
        );
        let data_provider = super::get_provider_by_slug(&db, "supabase").await.unwrap();
        assert_eq!(data_provider.provider_type, "api_key");
        assert!(data_provider.requires_gateway_url);
        let data_service = services
            .find_one(doc! { "slug": "api-supabase" })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(data_service.auth_method, "header");
        assert_eq!(data_service.auth_key_name, "apikey");
    }

    #[tokio::test]
    async fn seed_default_providers_creates_known_slugs() {
        let Some(db) = connect_test_database("prov_svc_seed_slugs").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        super::seed_default_providers(&db, &enc).await.unwrap();

        let expected_slugs = [
            "openai",
            "openai-codex",
            "anthropic",
            "google-ai",
            "mistral",
            "cohere",
            "deepseek",
            "supabase",
            "supabase-management",
            "cloudflare",
            "railway",
            "elevenlabs",
            "twilio",
            "twitter",
            "google",
            "github",
            "github-pat",
        ];
        for slug in expected_slugs {
            let found = db
                .collection::<ProviderConfig>(COLLECTION_NAME)
                .find_one(doc! { "slug": slug })
                .await
                .unwrap();
            assert!(found.is_some(), "expected seeded provider slug: {slug}");
        }
    }

    #[tokio::test]
    async fn fresh_oauth_seeds_have_structured_revocation_contracts() {
        let Some(db) = connect_test_database("prov_svc_revocation_fresh_seeds").await else {
            return;
        };
        let enc = test_encryption_keys();
        super::seed_default_providers(&db, &enc).await.unwrap();
        let collection = db.collection::<ProviderConfig>(COLLECTION_NAME);
        let expected = [
            ("twitter", "rfc7009", "inherit", false),
            ("google", "rfc7009", "none", true),
            ("github", "github", "inherit", true),
            ("facebook", "facebook_deauth", "inherit", true),
            ("discord", "rfc7009", "inherit", false),
            ("linkedin", "rfc7009", "inherit", false),
            ("slack", "self_bearer", "inherit", false),
            ("tiktok", "rfc7009", "inherit", false),
            ("twitch", "rfc7009", "client_id", false),
            ("reddit", "rfc7009", "inherit", false),
            ("google-cloud", "rfc7009", "none", true),
        ];

        for (slug, style, auth, revokes_grant) in expected {
            let provider = collection
                .find_one(doc! { "slug": slug })
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("missing provider seed {slug}"));
            let revocation = provider
                .revocation
                .unwrap_or_else(|| panic!("missing revocation seed for {slug}"));
            assert_eq!(revocation.style, style, "unexpected style for {slug}");
            assert_eq!(revocation.auth, auth, "unexpected auth for {slug}");
            assert_eq!(
                revocation.revokes_grant, revokes_grant,
                "unexpected grant behavior for {slug}"
            );
            assert_eq!(provider.revocation_seed_version, 1, "version for {slug}");
            if style == "rfc7009" {
                assert_eq!(
                    provider.revocation_url.as_deref(),
                    Some(revocation.url.as_str()),
                    "RFC 7009 alias must remain coherent for {slug}"
                );
            }
        }
    }

    #[tokio::test]
    async fn revocation_backfill_lifts_legacy_alias_idempotently() {
        let Some(db) = connect_test_database("prov_svc_revocation_legacy_lift").await else {
            return;
        };
        let collection = db.collection::<ProviderConfig>(COLLECTION_NAME);
        let raw = db.collection::<mongodb::bson::Document>(COLLECTION_NAME);
        raw.insert_one(doc! {
            "_id": "legacy-custom",
            "slug": "custom-oauth",
            "name": "Custom OAuth",
            "provider_type": "oauth2",
            "revocation_url": "https://example.com/oauth/revoke",
            "created_by": "admin-user",
            "revocation_seed_version": 0,
            "created_at": bson::DateTime::from_chrono(Utc::now()),
            "updated_at": bson::DateTime::from_chrono(Utc::now()),
        })
        .await
        .unwrap();

        super::backfill_provider_revocation(&collection)
            .await
            .unwrap();
        super::backfill_provider_revocation(&collection)
            .await
            .unwrap();

        let stored = raw
            .find_one(doc! { "_id": "legacy-custom" })
            .await
            .unwrap()
            .unwrap();
        let revocation = stored.get_document("revocation").unwrap();
        assert_eq!(revocation.get_str("style").unwrap(), "rfc7009");
        assert_eq!(
            revocation.get_str("url").unwrap(),
            "https://example.com/oauth/revoke"
        );
        assert_eq!(revocation.get_str("auth").unwrap(), "inherit");
        assert!(!revocation.get_bool("revokes_grant").unwrap());
        assert_eq!(
            stored.get_str("revocation_url").unwrap(),
            "https://example.com/oauth/revoke"
        );
    }

    #[tokio::test]
    async fn revocation_upgrade_respects_canonical_guard_and_version_marker() {
        let Some(db) = connect_test_database("prov_svc_revocation_guards").await else {
            return;
        };
        let collection = db.collection::<ProviderConfig>(COLLECTION_NAME);
        let raw = db.collection::<mongodb::bson::Document>(COLLECTION_NAME);
        raw.insert_many([
            doc! {
                "_id": "github-enterprise",
                "slug": "github",
                "name": "GitHub Enterprise",
                "provider_type": "oauth2",
                "authorization_url": "https://github.example.test/login/oauth/authorize",
                "token_url": "https://github.example.test/login/oauth/access_token",
                "created_by": "system",
                "revocation_seed_version": 0,
                "created_at": bson::DateTime::from_chrono(Utc::now()),
                "updated_at": bson::DateTime::from_chrono(Utc::now()),
            },
            doc! {
                "_id": "github-admin-edited",
                "slug": "github",
                "name": "GitHub",
                "provider_type": "oauth2",
                "authorization_url": "https://github.com/login/oauth/authorize",
                "token_url": "https://github.com/login/oauth/access_token",
                "revocation": {
                    "style": "github",
                    "url": "https://github.example.test/custom-revoke",
                    "auth": "inherit",
                    "revokes_grant": false,
                },
                "created_by": "system",
                "revocation_seed_version": 1,
                "created_at": bson::DateTime::from_chrono(Utc::now()),
                "updated_at": bson::DateTime::from_chrono(Utc::now()),
            },
        ])
        .await
        .unwrap();

        super::backfill_provider_revocation(&collection)
            .await
            .unwrap();

        let enterprise = raw
            .find_one(doc! { "_id": "github-enterprise" })
            .await
            .unwrap()
            .unwrap();
        assert!(!enterprise.contains_key("revocation"));
        let edited = raw
            .find_one(doc! { "_id": "github-admin-edited" })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            edited
                .get_document("revocation")
                .unwrap()
                .get_str("url")
                .unwrap(),
            "https://github.example.test/custom-revoke"
        );
    }

    #[tokio::test]
    async fn slack_upgrade_is_one_shot_and_retains_legacy_url() {
        let Some(db) = connect_test_database("prov_svc_revocation_slack_upgrade").await else {
            return;
        };
        let collection = db.collection::<ProviderConfig>(COLLECTION_NAME);
        let raw = db.collection::<mongodb::bson::Document>(COLLECTION_NAME);
        raw.insert_one(doc! {
            "_id": "legacy-slack",
            "slug": "slack",
            "name": "Slack",
            "provider_type": "oauth2",
            "authorization_url": "https://slack.com/oauth/v2/authorize",
            "token_url": "https://slack.com/api/oauth.v2.access",
            "revocation_url": "https://slack.com/api/auth.revoke",
            "is_active": true,
            "created_by": "system",
            "revocation_seed_version": 0,
            "created_at": bson::DateTime::from_chrono(Utc::now()),
            "updated_at": bson::DateTime::from_chrono(Utc::now()),
        })
        .await
        .unwrap();

        super::backfill_provider_revocation(&collection)
            .await
            .unwrap();
        raw.update_one(
            doc! { "_id": "legacy-slack" },
            doc! { "$set": { "revocation.revokes_grant": true } },
        )
        .await
        .unwrap();
        super::backfill_provider_revocation(&collection)
            .await
            .unwrap();

        let stored = raw
            .find_one(doc! { "_id": "legacy-slack" })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.get_i32("revocation_seed_version").unwrap(), 1);
        assert_eq!(
            stored.get_str("revocation_url").unwrap(),
            "https://slack.com/api/auth.revoke"
        );
        let revocation = stored.get_document("revocation").unwrap();
        assert_eq!(revocation.get_str("style").unwrap(), "self_bearer");
        assert!(
            revocation.get_bool("revokes_grant").unwrap(),
            "version marker must preserve the post-upgrade admin edit"
        );
    }

    // ── credential_mode "both" survives restarts (one-click connectors) ──

    #[tokio::test]
    async fn seed_keeps_google_github_both_across_restarts() {
        let Some(db) = connect_test_database("prov_svc_both_restart").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let collection = db.collection::<ProviderConfig>(COLLECTION_NAME);

        // Fresh install seeds "both"; a second startup (migrations re-run)
        // must not revert it to "user".
        super::seed_default_providers(&db, &enc).await.unwrap();
        super::seed_default_providers(&db, &enc).await.unwrap();

        for slug in ["google", "github"] {
            let p = collection
                .find_one(doc! { "slug": slug })
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{slug} should be seeded"));
            assert_eq!(
                p.credential_mode, "both",
                "{slug} must stay credential_mode=both across startup seed runs"
            );
        }
    }

    #[tokio::test]
    async fn seed_turns_off_linkedin_pkce_and_adds_restli_header() {
        let Some(db) = seed_default_catalog("prov_svc_linkedin_pkce").await else {
            return;
        };
        let enc = test_encryption_keys();
        let providers = db.collection::<ProviderConfig>(COLLECTION_NAME);
        let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);

        // Existing installs carry the old PKCE-on seed value.
        providers
            .update_one(
                doc! { "slug": "linkedin" },
                doc! { "$set": { "supports_pkce": true } },
            )
            .await
            .unwrap();
        super::seed_default_providers(&db, &enc).await.unwrap();

        let linkedin = providers
            .find_one(doc! { "slug": "linkedin" })
            .await
            .unwrap()
            .unwrap();
        assert!(!linkedin.supports_pkce);

        let service = services
            .find_one(doc! { "slug": "api-linkedin" })
            .await
            .unwrap()
            .unwrap();
        let headers = crate::services::default_header_service::decode(
            Some(&enc),
            DOWNSTREAM_SERVICES,
            &service.id,
            service
                .owner_user_id
                .as_deref()
                .unwrap_or(&service.created_by),
            service.default_request_headers.as_deref(),
        )
        .await
        .unwrap();
        assert!(headers.iter().any(|h| {
            h.name.eq_ignore_ascii_case("x-restli-protocol-version") && h.value.as_str() == "2.0.0"
        }));
    }

    #[tokio::test]
    async fn seed_does_not_revert_ops_patched_both() {
        let db = connect_test_database("prov_svc_ops_patch")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        let collection = db.collection::<ProviderConfig>(COLLECTION_NAME);
        super::seed_default_providers(&db, &enc).await.unwrap();

        // Legacy deployment state: rows predate the "both" seed and sit at
        // "user"; ops then PATCHes them to "both" to enable the platform app.
        collection
            .update_many(
                doc! { "slug": { "$in": ["google", "github", "linkedin", "twitter"] } },
                doc! { "$set": { "credential_mode": "user" } },
            )
            .await
            .unwrap();
        collection
            .update_many(
                doc! { "slug": { "$in": ["google", "github", "linkedin", "twitter"] } },
                doc! { "$set": { "credential_mode": "both" } },
            )
            .await
            .unwrap();

        // Restart: the social_user_mode_migration must leave them alone...
        super::seed_default_providers(&db, &enc).await.unwrap();
        for slug in ["google", "github", "linkedin", "twitter"] {
            let p = collection
                .find_one(doc! { "slug": slug })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                p.credential_mode, "both",
                "restart must not revert ops-patched {slug} back to user"
            );
        }

        // ...while still enforcing "user" for slugs that remain in
        // SEEDED_USER_CREDENTIAL_OAUTH_PROVIDER_SLUGS.
        collection
            .update_one(
                doc! { "slug": "discord" },
                doc! { "$set": { "credential_mode": "admin" } },
            )
            .await
            .unwrap();
        super::seed_default_providers(&db, &enc).await.unwrap();
        let discord = collection
            .find_one(doc! { "slug": "discord" })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            discord.credential_mode, "user",
            "listed social slugs must still be migrated back to user"
        );
    }

    #[test]
    fn twitter_default_scopes_are_allowed_on_platform_app() {
        let allowed = crate::services::scope_catalog::platform_scope_allowlist("twitter")
            .expect("Twitter shared app must have an allowlist");
        for scope in super::TWITTER_DEFAULT_SCOPES {
            assert!(
                allowed.contains(scope),
                "default scope {scope} must be allowlisted"
            );
        }
        assert!(!super::SEEDED_USER_CREDENTIAL_OAUTH_PROVIDER_SLUGS.contains(&"twitter"));
    }

    #[tokio::test]
    async fn twitter_backfills_preserve_admin_mode_and_existing_scopes() {
        let db = connect_test_database("twitter_backfills")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        let collection = db.collection::<ProviderConfig>(COLLECTION_NAME);
        super::seed_default_providers(&db, &enc).await.unwrap();
        let fresh = collection
            .find_one(doc! { "slug": "twitter" })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fresh.credential_mode, "user");
        collection
            .update_one(
                doc! { "slug": "twitter" },
                doc! { "$set": {
                    "credential_mode": "admin",
                    "token_endpoint_auth_method": "client_secret_post",
                    "default_scopes": ["tweet.read", "dm.read", "custom.scope"],
                }},
            )
            .await
            .unwrap();
        super::seed_default_providers(&db, &enc).await.unwrap();
        let migrated = collection
            .find_one(doc! { "slug": "twitter" })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(migrated.credential_mode, "admin");
        assert_eq!(migrated.token_endpoint_auth_method, "client_secret_basic");
        let scopes = migrated.default_scopes.as_ref().unwrap();
        // Adapter backfills also merge required scopes via $setUnion, whose
        // ordering is unspecified. Check preservation and additions as a set.
        let scope_set: std::collections::BTreeSet<_> = scopes.iter().collect();
        assert_eq!(scope_set.len(), scopes.len(), "scopes must remain unique");
        for scope in [
            "tweet.read",
            "dm.read",
            "custom.scope",
            "media.write",
            "dm.write",
        ] {
            assert!(scopes.iter().any(|s| s == scope), "missing scope {scope}");
        }
        super::seed_default_providers(&db, &enc).await.unwrap();
        let again = collection
            .find_one(doc! { "slug": "twitter" })
            .await
            .unwrap()
            .unwrap();
        let again_scopes = again.default_scopes.as_ref().unwrap();
        assert_eq!(again_scopes.len(), scopes.len());
        assert_eq!(
            again_scopes
                .iter()
                .collect::<std::collections::BTreeSet<_>>(),
            scope_set
        );
        assert_eq!(again.updated_at, migrated.updated_at);
    }

    // ── platform-credential hygiene (spec B5) ──────────────────────

    async fn create_bare_oauth2_provider(
        db: &mongodb::Database,
        enc: &crate::crypto::aes::EncryptionKeys,
        prefix: &str,
    ) -> ProviderConfig {
        let slug = format!("{prefix}-{}", Uuid::new_v4());
        super::create_provider(
            db,
            enc,
            "Hygiene",
            &slug,
            "oauth2",
            "both",
            "client_secret_post",
            Some(super::OAuthProviderInput {
                authorization_url: "https://example.com/authorize".to_string(),
                token_url: "https://example.com/token".to_string(),
                revocation_url: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: false,
            }),
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn oauth_resource_updates_preserve_clear_and_reject_conflicts() {
        let db = connect_test_database("oauth_resource_updates")
            .await
            .expect("Mongo required");
        let enc = test_encryption_keys();
        let provider = create_bare_oauth2_provider(&db, &enc, "resource").await;
        let resource = "https://aspire-mcp.aspireapp.com/mcp";
        for clear in [None, Some("".to_owned()), Some("   ".to_owned())] {
            let saved = super::update_provider(
                &db,
                &enc,
                &provider.id,
                super::ProviderUpdateInput {
                    oauth_resource: Some(Some(format!(" {resource} "))),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(saved.oauth_resource.as_deref(), Some(resource));
            let preserved = super::update_provider(
                &db,
                &enc,
                &provider.id,
                super::ProviderUpdateInput {
                    name: Some("Resource renamed".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(preserved.oauth_resource.as_deref(), Some(resource));
            let rejected = super::update_provider(
                &db,
                &enc,
                &provider.id,
                super::ProviderUpdateInput {
                    extra_auth_params: Some(std::collections::HashMap::from([(
                        "resource".into(),
                        "other".into(),
                    )])),
                    ..Default::default()
                },
            )
            .await;
            assert!(matches!(
                rejected,
                Err(crate::errors::AppError::ValidationError(_))
            ));
            let cleared = super::update_provider(
                &db,
                &enc,
                &provider.id,
                super::ProviderUpdateInput {
                    oauth_resource: Some(clear),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(cleared.oauth_resource.is_none());
            let raw = db
                .collection::<bson::Document>(COLLECTION_NAME)
                .find_one(doc! {"_id":&provider.id})
                .await
                .unwrap()
                .unwrap();
            assert!(!raw.contains_key("oauth_resource"));
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn oauth_resource_update_fences_concurrent_conflicting_authorization_changes() {
        let db = connect_test_database("oauth_resource_cas")
            .await
            .expect("Mongo required");
        let enc = test_encryption_keys();
        let provider = create_bare_oauth2_provider(&db, &enc, "resource-cas").await;
        let gate = super::apex_update_test_gate::hold(&provider.id);
        let (task_db, task_keys, task_id) =
            (db.clone(), test_encryption_keys(), provider.id.clone());
        let task = tokio::spawn(async move {
            super::update_provider(
                &task_db,
                &task_keys,
                &task_id,
                super::ProviderUpdateInput {
                    oauth_resource: Some(Some("https://aspire-mcp.aspireapp.com/mcp".into())),
                    ..Default::default()
                },
            )
            .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), gate.entered.notified())
            .await
            .unwrap();
        let winner = super::update_provider(
            &db,
            &enc,
            &provider.id,
            super::ProviderUpdateInput {
                authorization_url: Some("https://example.com/auth?resource=other".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        gate.release.notify_one();
        assert!(matches!(task.await.unwrap(), Err(AppError::Conflict(_))));
        let stored = super::get_provider(&db, &provider.id).await.unwrap();
        assert_eq!(stored.authorization_url, winner.authorization_url);
        assert!(stored.oauth_resource.is_none());
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn update_provider_rejects_empty_client_credentials() {
        let Some(db) = connect_test_database("prov_svc_empty_creds").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let created = create_bare_oauth2_provider(&db, &enc, "empty-creds").await;

        for (cid, csec) in [
            (Some("  ".to_string()), Some("secret".to_string())),
            (Some("id".to_string()), Some("".to_string())),
        ] {
            let err = super::update_provider(
                &db,
                &enc,
                &created.id,
                super::ProviderUpdateInput {
                    client_id: cid,
                    client_secret: csec,
                    ..Default::default()
                },
            )
            .await
            .expect_err("empty credential values must be rejected");
            assert!(matches!(err, AppError::ValidationError(_)), "got {err:?}");
        }
    }

    #[tokio::test]
    async fn update_provider_requires_oauth2_credential_pair() {
        let Some(db) = connect_test_database("prov_svc_cred_pair").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let created = create_bare_oauth2_provider(&db, &enc, "cred-pair").await;

        // Half a pair on a provider with no stored other half: rejected.
        let err = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                client_id: Some("cid-only".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect_err("oauth2 client_id without client_secret must be rejected");
        assert!(matches!(err, AppError::ValidationError(_)), "got {err:?}");

        // The full pair together: accepted.
        let updated = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                client_id: Some("cid".to_string()),
                client_secret: Some("sec".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(updated.client_id_encrypted.is_some());
        assert!(updated.client_secret_encrypted.is_some());

        // Rotating one half is fine once the other is stored.
        let rotated = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                client_secret: Some("sec-2".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(rotated.client_secret_encrypted.is_some());
    }

    #[tokio::test]
    async fn update_provider_clear_client_credentials() {
        let Some(db) = connect_test_database("prov_svc_clear_creds").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let created = create_bare_oauth2_provider(&db, &enc, "clear-creds").await;

        super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                client_id: Some("cid".to_string()),
                client_secret: Some("sec".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Combining clear with new values is ambiguous: rejected.
        let err = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                client_id: Some("cid-2".to_string()),
                client_secret: Some("sec-2".to_string()),
                clear_client_credentials: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect_err("clear + set must be rejected");
        assert!(matches!(err, AppError::ValidationError(_)), "got {err:?}");

        // Explicit clear removes both ciphertext fields (incident response).
        let cleared = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                clear_client_credentials: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(cleared.client_id_encrypted.is_none());
        assert!(cleared.client_secret_encrypted.is_none());
        assert!(
            !crate::services::user_credentials_service::provider_has_admin_oauth_credentials(
                &cleared
            ),
            "cleared provider must not report platform credentials"
        );
    }

    #[tokio::test]
    async fn public_oauth_create_update_and_manager_boundaries() {
        let db = connect_test_database("public_oauth_lifecycle")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        let create =
            |mode: &'static str, pkce, id: Option<&'static str>, secret: Option<&'static str>| {
                super::create_provider(
                    &db,
                    &enc,
                    "Public PKCE",
                    "public-pkce",
                    "oauth2",
                    mode,
                    "none",
                    Some(super::OAuthProviderInput {
                        authorization_url: "https://example.com/authorize".into(),
                        token_url: "https://example.com/token".into(),
                        revocation_url: None,
                        default_scopes: None,
                        client_id: id.map(Into::into),
                        client_secret: secret.map(Into::into),
                        supports_pkce: pkce,
                    }),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    "manager",
                    None,
                    None,
                    None,
                )
            };
        for (mode, pkce, id, secret) in [
            ("admin", false, Some("public-id"), None),
            ("admin", true, Some("public-id"), Some("secret")),
            ("user", true, Some("public-id"), None),
            ("admin", true, None, None),
        ] {
            assert!(matches!(
                create(mode, pkce, id, secret).await,
                Err(AppError::ValidationError(_))
            ));
        }
        let byo_only = create("both", true, None, None).await.unwrap();
        assert!(
            !crate::services::user_credentials_service::provider_has_admin_oauth_credentials(
                &byo_only
            )
        );
        db.collection::<ProviderConfig>(COLLECTION_NAME)
            .delete_one(doc! {"_id": &byo_only.id})
            .await
            .unwrap();
        let public = create("admin", true, Some("public-id"), None)
            .await
            .unwrap();
        assert!(
            crate::services::user_credentials_service::provider_has_admin_oauth_credentials(
                &public
            )
        );
        assert!(public.client_id_encrypted.is_some());
        assert!(public.client_secret_encrypted.is_none());
        for update in [
            super::ProviderUpdateInput {
                supports_pkce: Some(false),
                ..Default::default()
            },
            super::ProviderUpdateInput {
                client_secret: Some("secret".into()),
                ..Default::default()
            },
            super::ProviderUpdateInput {
                token_endpoint_auth_method: Some("client_secret_basic".into()),
                ..Default::default()
            },
        ] {
            assert!(matches!(
                super::update_provider(&db, &enc, &public.id, update).await,
                Err(AppError::ValidationError(_))
            ));
        }

        let both = super::update_provider(
            &db,
            &enc,
            &public.id,
            super::ProviderUpdateInput {
                credential_mode: Some("both".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(both.credential_mode, "both");
        assert_eq!(both.client_id_encrypted, public.client_id_encrypted);
        assert!(
            crate::services::user_credentials_service::provider_has_admin_oauth_credentials(&both)
        );

        // Catalog Managers cannot create a public client or edit even their own.
        let request = serde_json::from_value(serde_json::json!({
            "name": "Public", "slug": "public", "provider_type": "oauth2",
            "token_endpoint_auth_method": "none", "supports_pkce": true,
        }))
        .unwrap();
        assert!(matches!(
            crate::handlers::catalog_authority::check_provider_create(&request),
            Err(AppError::Forbidden(_))
        ));
        let state = crate::test_utils::test_app_state(db.clone());
        let request = serde_json::from_value(serde_json::json!({"name":"Metadata"})).unwrap();
        assert!(matches!(
            crate::handlers::catalog_authority::check_provider_update(
                &state, "manager", &public, &request
            )
            .await,
            Err(AppError::Forbidden(_))
        ));

        super::update_provider(
            &db,
            &enc,
            &public.id,
            super::ProviderUpdateInput {
                clear_client_credentials: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let confidential = super::update_provider(
            &db,
            &enc,
            &public.id,
            super::ProviderUpdateInput {
                token_endpoint_auth_method: Some("client_secret_basic".into()),
                client_id: Some("confidential-id".into()),
                client_secret: Some("real-secret".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(confidential.client_secret_encrypted.is_some());
        // Existing confidential clients can still switch Basic/Post in place.
        let post = super::update_provider(
            &db,
            &enc,
            &public.id,
            super::ProviderUpdateInput {
                token_endpoint_auth_method: Some("client_secret_post".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(post.client_id_encrypted, confidential.client_id_encrypted);
        assert_eq!(
            post.client_secret_encrypted,
            confidential.client_secret_encrypted
        );
        assert!(matches!(
            super::update_provider(
                &db,
                &enc,
                &public.id,
                super::ProviderUpdateInput {
                    token_endpoint_auth_method: Some("none".into()),
                    ..Default::default()
                }
            )
            .await,
            Err(AppError::ValidationError(_))
        ));
    }

    // ── seed_default_services idempotency ──────────────────────────

    #[tokio::test]
    async fn seed_default_services_is_idempotent() {
        let Some(db) = connect_test_database("prov_svc_svc_idem").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        // Seed providers first (services depend on them)
        super::seed_default_providers(&db, &enc).await.unwrap();

        super::seed_default_services(&db, &enc).await.unwrap();
        let service_col = db.collection::<super::DownstreamService>(super::DOWNSTREAM_SERVICES);
        let req_col = db.collection::<super::ServiceProviderRequirement>(super::REQUIREMENTS);
        let count_1 = service_col.count_documents(doc! {}).await.unwrap();
        let req_count_1 = req_col.count_documents(doc! {}).await.unwrap();
        assert!(count_1 > 0, "should have seeded at least one service");
        assert!(
            req_count_1 > 0,
            "should have seeded at least one provider requirement"
        );

        super::seed_default_services(&db, &enc).await.unwrap();
        let count_2 = service_col.count_documents(doc! {}).await.unwrap();
        let req_count_2 = req_col.count_documents(doc! {}).await.unwrap();
        assert_eq!(count_1, count_2, "idempotent: count must not change");
        assert_eq!(
            req_count_1, req_count_2,
            "idempotent: requirement count must not change"
        );
    }

    #[tokio::test]
    async fn workspace_destination_activation_logs_custom_policy_without_mutating_it() {
        use tracing::instrument::WithSubscriber;

        let db = crate::test_utils::connect_test_database("workspace_activation_warning")
            .await
            .unwrap();
        let encryption = test_encryption_keys();
        super::seed_default_providers(&db, &encryption)
            .await
            .unwrap();
        super::seed_default_services(&db, &encryption)
            .await
            .unwrap();
        let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        for slug in ["api-google-workspace", "api-google-drive"] {
            let mut service = services
                .find_one(doc! {"slug": slug})
                .await
                .unwrap()
                .unwrap();
            service.proxy_operation_policy = Some(
                super::super::google_workspace::GoogleProduct::from_slug(slug)
                    .unwrap()
                    .legacy_operation_policy()
                    .unwrap(),
            );
            service.proxy_operation_policy.as_mut().unwrap().rules.pop();
            services.update_one(doc! {"_id": &service.id}, doc! {"$set": {
            "proxy_operation_policy": bson::to_bson(&service.proxy_operation_policy).unwrap(),
        }, "$unset": {"destination_targets": ""}}).await.unwrap();
            let before = db
                .collection::<bson::Document>(DOWNSTREAM_SERVICES)
                .find_one(doc! {"_id": &service.id})
                .await
                .unwrap()
                .unwrap();

            let capture = tempfile::NamedTempFile::new().unwrap();
            let writer = capture.reopen().unwrap();
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .without_time()
                .with_max_level(tracing::Level::DEBUG)
                .with_writer(move || writer.try_clone().unwrap())
                .finish();
            super::reconcile_workspace_destinations(&db, chrono::Utc::now())
                .with_subscriber(subscriber)
                .await
                .unwrap();

            let after = db
                .collection::<bson::Document>(DOWNSTREAM_SERVICES)
                .find_one(doc! {"_id": &service.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(after, before);
            let logs = std::fs::read_to_string(capture.path()).unwrap();
            let warnings: Vec<_> = logs
                .lines()
                .filter(|line| {
                    line.contains("WARN")
                        && line.contains("Google editor destinations were not activated")
                        && line.contains(&service.id)
                })
                .collect();
            assert_eq!(warnings.len(), 1);
            assert!(warnings[0].contains("failed_precondition=\"proxy_operation_policy\""));
            assert!(warnings[0].contains(&service.id));
            assert!(!warnings[0].contains("path_template"));
            for field in ["description", "known_limitations"] {
                assert!(logs.lines().any(|line| {
                    line.contains("DEBUG")
                        && line.contains("Google editor metadata compare-and-set skipped")
                        && line.contains(field)
                        && line.contains("failed_precondition=\"destination_targets\"")
                }));
            }
        }
    }

    #[tokio::test]
    async fn google_workspace_gmail_upgrade_preserves_customizations() {
        use crate::models::downstream_service::ProxyOperationPolicy;
        use crate::services::google_workspace::{CALENDAR, DRIVE, GoogleProduct};

        let db = connect_test_database("workspace_gmail_upgrade")
            .await
            .expect("local MongoDB");
        let enc = test_encryption_keys();
        super::seed_default_providers(&db, &enc).await.unwrap();
        super::seed_default_services(&db, &enc).await.unwrap();
        let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        let requirements = db.collection::<ServiceProviderRequirement>(REQUIREMENTS);
        let service = services
            .find_one(doc! { "slug": "api-google-workspace" })
            .await
            .unwrap()
            .unwrap();
        // Pin this historical migration to Drive + Calendar -> + Gmail.
        // Workspace's current union also contains the later editor operations.
        // Reconstruct the later migration's concatenation from source operations,
        // independently of the production policy fixture under test. The original
        // seed's map composition below must produce the same order.
        let mut old_rules = Vec::new();
        for source in [
            include_str!("../../specs/fixtures/google-drive-before-auto-activation.json"),
            include_str!("../../specs/catalog/google-calendar.openapi.json"),
        ] {
            let spec: serde_json::Value = serde_json::from_str(source).unwrap();
            for (path, item) in spec["paths"].as_object().unwrap() {
                for method in ["get", "post", "put", "patch", "delete"] {
                    if item.get(method).is_some() {
                        old_rules.push(crate::models::downstream_service::ProxyOperationRule {
                            method: method.to_uppercase(),
                            path_template: path.clone(),
                            ..Default::default()
                        });
                    }
                }
            }
        }
        let old_policy = ProxyOperationPolicy { rules: old_rules };
        let old_scopes = vec!["openid", "email", "profile", DRIVE, CALENDAR];
        for shape in [
            "original_seed",
            "migration_pin",
            "sorted_custom",
            "reordered",
            "subset",
        ] {
            let customized = matches!(shape, "sorted_custom" | "reordered" | "subset");
            let mut policy = old_policy.clone();
            if shape == "original_seed" {
                // bson enables serde_json/preserve_order in the production graph.
                // The old seed composed Drive then Calendar into this map.
                let mut paths = serde_json::Map::new();
                for source in [
                    include_str!("../../specs/fixtures/google-drive-before-auto-activation.json"),
                    include_str!("../../specs/catalog/google-calendar.openapi.json"),
                ] {
                    let spec: serde_json::Value = serde_json::from_str(source).unwrap();
                    paths.extend(spec["paths"].as_object().unwrap().clone());
                }
                let mut rules = Vec::new();
                for (path, item) in paths {
                    for method in ["get", "post", "put", "patch", "delete"] {
                        if item.get(method).is_some() {
                            rules.push(crate::models::downstream_service::ProxyOperationRule {
                                method: method.to_uppercase(),
                                path_template: path.clone(),
                                ..Default::default()
                            });
                        }
                    }
                }
                policy = ProxyOperationPolicy { rules };
                assert_eq!(
                    policy, old_policy,
                    "audited historical orders coincide under preserve_order"
                );
            } else if shape == "sorted_custom" {
                policy
                    .rules
                    .sort_by(|a, b| a.path_template.cmp(&b.path_template));
            } else if shape == "reordered" {
                policy.rules.reverse();
            } else if shape == "subset" {
                policy.rules.pop();
            }
            let description = if customized {
                "Custom Workspace"
            } else {
                "Google Drive files and folders, calendars, events, and availability."
            };
            let notes = if customized {
                "Custom auth notes"
            } else {
                "Connect a Google account using the NyxID managed app or your own OAuth client. Requests full Drive and Calendar access, including creating files, folders, and calendars."
            };
            let limitations = if customized {
                "Custom limits"
            } else {
                "Workspace bundles Drive and Calendar only. Gmail, Docs editing, Sheets editing, and Workspace administration are not included. API access is limited to the published operations. Google may revoke sibling connections using the same account and client together."
            };
            let scopes = if customized {
                vec!["openid", CALENDAR]
            } else {
                old_scopes.clone()
            };
            services.update_one(doc! { "_id": &service.id }, doc! { "$set": {
                "proxy_operation_policy": bson::to_bson(&policy).unwrap(),
                "description": description, "auth_notes": notes, "known_limitations": limitations,
                "destination_targets": {},
            }}).await.unwrap();
            requirements
                .update_one(
                    doc! { "service_id": &service.id },
                    doc! { "$set": { "scopes": &scopes }},
                )
                .await
                .unwrap();
            for _ in 0..2 {
                super::seed_default_services(&db, &enc).await.unwrap();
                let updated = services
                    .find_one(doc! { "_id": &service.id })
                    .await
                    .unwrap()
                    .unwrap();
                let req = requirements
                    .find_one(doc! { "service_id": &service.id })
                    .await
                    .unwrap()
                    .unwrap();
                let expected_policy = if customized {
                    policy.clone()
                } else {
                    GoogleProduct::Workspace.operation_policy().unwrap()
                };
                assert_eq!(updated.proxy_operation_policy, Some(expected_policy));
                if customized {
                    assert!(updated.destination_targets.is_empty());
                    assert_eq!(updated.description.as_deref(), Some(description));
                    assert_eq!(updated.auth_notes.as_deref(), Some(notes));
                    assert_eq!(updated.known_limitations.as_deref(), Some(limitations));
                    assert_eq!(req.scopes, Some(vec![]));
                } else {
                    assert_eq!(
                        updated.destination_targets,
                        crate::services::destination_routing::workspace_targets()
                    );
                    assert!(updated.description.unwrap().contains("Slides"));
                    assert!(updated.auth_notes.unwrap().contains("narrower permissions"));
                    assert!(
                        updated
                            .known_limitations
                            .unwrap()
                            .contains("Gmail deletion")
                    );
                    assert_eq!(req.scopes, Some(vec![]));
                }
            }
        }
    }

    #[tokio::test]
    async fn google_mail_seed_preserves_custom_requirements_once() {
        use crate::services::google_workspace::GMAIL_READONLY;
        let db = connect_test_database("google_mail_send_seed")
            .await
            .expect("local MongoDB");
        let enc = test_encryption_keys();
        super::seed_default_providers(&db, &enc).await.unwrap();
        super::seed_default_services(&db, &enc).await.unwrap();
        let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        let requirements = db.collection::<ServiceProviderRequirement>(super::REQUIREMENTS);
        for slug in ["api-google-workspace", "api-google-gmail"] {
            let service = services
                .find_one(doc! {"slug": slug})
                .await
                .unwrap()
                .unwrap();
            services
                .update_one(
                    doc! {"_id": &service.id},
                    doc! {"$set": {
                        "auth_notes": "Custom Google setup notes",
                        "required_permissions": ["custom.permission", GMAIL_READONLY],
                    }},
                )
                .await
                .unwrap();
            requirements
                .update_one(
                    doc! {"service_id": &service.id},
                    doc! {"$set": {
                        "scopes": ["openid", "custom.scope", GMAIL_READONLY],
                    }},
                )
                .await
                .unwrap();
        }
        for _ in 0..2 {
            super::seed_default_services(&db, &enc).await.unwrap();
            for slug in ["api-google-workspace", "api-google-gmail"] {
                let service = services
                    .find_one(doc! {"slug": slug})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    service.auth_notes.as_deref(),
                    Some("Custom Google setup notes")
                );
                assert_eq!(
                    service.required_permissions,
                    Some(vec!["custom.permission".to_string()])
                );
                let req = requirements
                    .find_one(doc! {"service_id": &service.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(req.scopes, Some(vec!["custom.scope".to_string()]));
            }
        }
    }

    #[tokio::test]
    async fn google_mail_optional_policy_clears_only_old_seeded_requirements() {
        use crate::services::google_workspace::{CALENDAR, DRIVE, GMAIL_READONLY, GMAIL_SEND};
        let db = connect_test_database("google_mail_optional_seed")
            .await
            .expect("local MongoDB");
        let enc = test_encryption_keys();
        super::seed_default_providers(&db, &enc).await.unwrap();
        super::seed_default_services(&db, &enc).await.unwrap();
        let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        for (slug, old_notes, old_permissions) in [
            (
                "api-google-workspace",
                "Connect a Google account using the NyxID managed app or your own OAuth client. Requests full Drive and Calendar access plus Gmail read and send access. Gmail sending permission (gmail.send) is required; existing connections need renewed consent.",
                vec![DRIVE, CALENDAR, GMAIL_READONLY, GMAIL_SEND],
            ),
            (
                "api-google-gmail",
                "Connect using NyxID's existing managed Google app or your own OAuth client. Requests gmail.readonly and gmail.send by default. Gmail sending permission is required; existing connections need renewed consent.",
                vec![GMAIL_READONLY, GMAIL_SEND],
            ),
        ] {
            let service = services
                .find_one(doc! { "slug": slug })
                .await
                .unwrap()
                .unwrap();
            services.update_one(
                doc! { "_id": &service.id },
                doc! { "$set": { "auth_notes": old_notes, "required_permissions": old_permissions } },
            ).await.unwrap();
            for _ in 0..2 {
                super::seed_default_services(&db, &enc).await.unwrap();
                let updated = services
                    .find_one(doc! { "_id": &service.id })
                    .await
                    .unwrap()
                    .unwrap();
                assert!(updated.auth_notes.unwrap().contains("You can choose"));
                assert_eq!(updated.required_permissions, Some(vec![]));
            }
        }
    }

    #[tokio::test]
    async fn google_seed_migrates_required_scopes_for_every_product() {
        use crate::services::google_workspace::GoogleProduct;
        let db = connect_test_database("google_optional_scope_requirements")
            .await
            .expect("local MongoDB");
        let enc = test_encryption_keys();
        super::seed_default_providers(&db, &enc).await.unwrap();
        super::seed_default_services(&db, &enc).await.unwrap();
        let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        let requirements = db.collection::<ServiceProviderRequirement>(REQUIREMENTS);

        for slug in [
            "api-google-workspace",
            "api-google-calendar",
            "api-google-drive",
            "api-google-gmail",
            "api-google-docs",
            "api-google-sheets",
            "api-google-slides",
        ] {
            let service = services
                .find_one(doc! { "slug": slug })
                .await
                .unwrap()
                .unwrap();
            let mut scopes = GoogleProduct::from_slug(slug).unwrap().default_scopes();
            scopes.push("custom.scope".to_string());
            services
                .update_one(
                    doc! { "_id": &service.id },
                    doc! { "$set": { "required_permissions": &scopes } },
                )
                .await
                .unwrap();
            requirements
                .update_one(
                    doc! { "service_id": &service.id },
                    doc! { "$set": { "scopes": &scopes } },
                )
                .await
                .unwrap();
        }

        for _ in 0..2 {
            super::seed_default_services(&db, &enc).await.unwrap();
            for slug in [
                "api-google-workspace",
                "api-google-calendar",
                "api-google-drive",
                "api-google-gmail",
                "api-google-docs",
                "api-google-sheets",
                "api-google-slides",
            ] {
                let service = services
                    .find_one(doc! { "slug": slug })
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    service.required_permissions,
                    Some(vec!["custom.scope".to_string()])
                );
                let requirement = requirements
                    .find_one(doc! { "service_id": &service.id })
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(requirement.scopes, Some(vec!["custom.scope".to_string()]));
            }
        }
    }

    #[tokio::test]
    async fn google_products_share_existing_client_and_survive_reseeding() {
        use crate::services::google_workspace::GoogleProduct;
        use futures::TryStreamExt;
        let db = connect_test_database("google_product_seed")
            .await
            .expect("local MongoDB");
        let enc = test_encryption_keys();
        super::seed_default_providers(&db, &enc).await.unwrap();
        let providers = db.collection::<ProviderConfig>(COLLECTION_NAME);
        let provider = providers
            .find_one(doc! { "slug": "google" })
            .await
            .unwrap()
            .unwrap();
        let client_id =
            fixtures::provider(&provider.id, "client_id_encrypted", b"shared-google-client").await;
        let secret = fixtures::provider(
            &provider.id,
            "client_secret_encrypted",
            b"shared-google-secret",
        )
        .await;
        providers.update_one(doc! { "_id": &provider.id }, doc! { "$set": {
            "client_id_encrypted": bson::Binary { subtype: bson::spec::BinarySubtype::Generic, bytes: client_id.clone() },
            "client_secret_encrypted": bson::Binary { subtype: bson::spec::BinarySubtype::Generic, bytes: secret.clone() },
            "revocation.revokes_grant": false,
        }}).await.unwrap();
        // Start with the pre-existing generic Google catalog row.
        let mut legacy = crate::models::downstream_service::test_helpers::dummy_service();
        legacy.slug = "api-google".into();
        legacy.provider_config_id = Some(provider.id.clone());
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&legacy)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .create_index(
                mongodb::IndexModel::builder()
                    .keys(doc! { "provider_config_id": 1 })
                    .options(
                        mongodb::options::IndexOptions::builder()
                            .sparse(true)
                            .unique(true)
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();

        let mut previous_rows: Option<Vec<bson::Document>> = None;
        for _ in 0..2 {
            crate::db::ensure_indexes(&db).await.unwrap();
            super::seed_default_providers(&db, &enc).await.unwrap();
            super::seed_default_services(&db, &enc).await.unwrap();
            let rows: Vec<bson::Document> = db
                .collection::<bson::Document>(DOWNSTREAM_SERVICES)
                .find(doc! { "provider_config_id": &provider.id })
                .sort(doc! { "_id": 1 })
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            if let Some(previous) = &previous_rows {
                assert_eq!(
                    &rows, previous,
                    "reseeding must preserve every Google row and UUID"
                );
            }
            previous_rows = Some(rows);
            let entries = crate::services::catalog_service::list_catalog(&db, &enc, "reader")
                .await
                .unwrap();
            for slug in [
                "api-google-workspace",
                "api-google-calendar",
                "api-google-drive",
                "api-google-gmail",
                "api-google-docs",
                "api-google-sheets",
                "api-google-slides",
            ] {
                let product = GoogleProduct::from_slug(slug).unwrap();
                let entry = entries.iter().find(|entry| entry.slug == slug).unwrap();
                assert_eq!(
                    entry.provider_config_id.as_deref(),
                    Some(provider.id.as_str())
                );
                assert_eq!(
                    entry.oauth_client_id.as_deref(),
                    Some("shared-google-client")
                );
                assert!(entry.has_platform_oauth_credentials);
                assert_eq!(entry.revokes_grant, Some(true));
                assert_eq!(entry.default_scopes, Some(product.default_scopes()));
                let required: Vec<_> = entry
                    .scope_catalog
                    .as_ref()
                    .unwrap()
                    .iter()
                    .filter(|scope| scope.required)
                    .map(|scope| scope.scope.as_str())
                    .collect();
                assert!(required.is_empty());
                assert_eq!(
                    entry.platform_scope_allowlist,
                    Some(product.allowed_scopes())
                );
                assert!(
                    entry
                        .scope_catalog
                        .as_ref()
                        .unwrap()
                        .iter()
                        .all(|entry| product.allowed_scopes().contains(&entry.scope))
                );
                let svc = db
                    .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                    .find_one(doc! { "slug": slug })
                    .await
                    .unwrap()
                    .unwrap();
                assert!(svc.proxy_operation_policy.is_some());
                let req = db
                    .collection::<ServiceProviderRequirement>(REQUIREMENTS)
                    .find_one(doc! { "service_id": &svc.id })
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(req.scopes, None);
                assert!(svc.required_permissions.is_none());
            }
        }
        let stored = providers
            .find_one(doc! { "_id": &provider.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.client_id_encrypted, Some(client_id));
        assert_eq!(stored.client_secret_encrypted, Some(secret));
        assert_eq!(
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .count_documents(doc! { "provider_config_id": &provider.id })
                .await
                .unwrap(),
            8
        );
    }

    #[tokio::test]
    async fn seed_default_services_creates_known_slugs() {
        let Some(db) = connect_test_database("prov_svc_svc_slugs").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        super::seed_default_providers(&db, &enc).await.unwrap();
        super::seed_default_services(&db, &enc).await.unwrap();

        let service_col = db.collection::<super::DownstreamService>(super::DOWNSTREAM_SERVICES);
        let expected = ["llm-openai", "llm-anthropic", "llm-google-ai", "api-github"];
        for slug in expected {
            let found = service_col.find_one(doc! { "slug": slug }).await.unwrap();
            assert!(found.is_some(), "expected seeded service slug: {slug}");
        }
    }

    // ── delete_provider cascade tests ──────────────────────────────

    #[tokio::test]
    async fn delete_provider_revokes_user_tokens_and_deletes_credentials() {
        let Some(db) = connect_test_database("prov_svc_del_cascade").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("del-casc-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "Cascade",
            &slug,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();

        // Insert a mock user_provider_token and user_provider_credentials
        let token_col = db.collection::<mongodb::bson::Document>("user_provider_tokens");
        token_col
            .insert_one(doc! {
                "_id": Uuid::new_v4().to_string(),
                "user_id": "test-user",
                "provider_config_id": &created.id,
                "status": "active",
            })
            .await
            .unwrap();

        let cred_col = db.collection::<mongodb::bson::Document>("user_provider_credentials");
        cred_col
            .insert_one(doc! {
                "_id": Uuid::new_v4().to_string(),
                "user_id": "test-user",
                "provider_config_id": &created.id,
            })
            .await
            .unwrap();

        super::delete_provider(&db, &created.id).await.unwrap();

        // Check provider is deactivated
        let provider = db
            .collection::<ProviderConfig>(COLLECTION_NAME)
            .find_one(doc! { "_id": &created.id })
            .await
            .unwrap()
            .unwrap();
        assert!(!provider.is_active);

        // Check token was revoked
        let token = token_col
            .find_one(doc! { "provider_config_id": &created.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(token.get_str("status").unwrap(), "revoked");

        // Check credentials were deleted
        let cred_count = cred_col
            .count_documents(doc! { "provider_config_id": &created.id })
            .await
            .unwrap();
        assert_eq!(cred_count, 0, "credentials should be deleted");
    }

    // ── list_providers sorting ─────────────────────────────────────

    #[tokio::test]
    async fn list_providers_returns_sorted_by_name() {
        let Some(db) = connect_test_database("prov_svc_list_sort").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();

        // Create providers with names that sort in a known order
        for name in ["Zebra", "Apple", "Mango"] {
            let slug = format!("sort-{}-{}", name.to_lowercase(), Uuid::new_v4());
            super::create_provider(
                &db,
                &enc,
                name,
                &slug,
                "api_key",
                "admin",
                "client_secret_post",
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                "test",
                None,
                None,
                None,
            )
            .await
            .unwrap();
        }

        let all = super::list_providers(&db).await.unwrap();
        let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
        let mut sorted_names = names.clone();
        sorted_names.sort();
        assert_eq!(
            names, sorted_names,
            "list_providers must return sorted by name"
        );
    }

    // ── update_provider with extra_auth_params ─────────────────────

    #[tokio::test]
    async fn update_provider_sets_extra_auth_params() {
        let Some(db) = connect_test_database("prov_svc_upd_eap").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("upd-eap-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "EAP",
            &slug,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert!(created.extra_auth_params.is_none());

        let params = std::collections::HashMap::from([("nonce".to_string(), "abc".to_string())]);
        let updated = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_pem: None,
                expected_signing_kid: None,
                apex_api_key: None,
                rotate_apex_signing_key: None,
                retire_apex_previous_keys: None,
                name: None,
                description: None,
                is_active: None,
                authorization_url: None,
                token_url: None,
                revocation_url: None,
                revocation: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: None,
                authorization_nonce_required: None,
                oauth_resource: None,
                device_code_url: None,
                device_token_url: None,
                device_verification_url: None,
                hosted_callback_url: None,
                api_key_instructions: None,
                api_key_url: None,
                icon_url: None,
                documentation_url: None,
                credential_mode: None,
                token_endpoint_auth_method: None,
                token_request_encoding: None,
                oauth_request_headers: None,
                supports_oauth_scopes: None,
                extra_auth_params: Some(params.clone()),
                device_code_format: None,
                client_id_param_name: None,
                clear_client_credentials: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(updated.extra_auth_params, Some(params));
    }

    // ── update_provider valid credential_mode transitions ──────────

    #[tokio::test]
    async fn update_provider_allows_valid_credential_mode_changes() {
        let Some(db) = connect_test_database("prov_svc_upd_valid_cm").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("vcm-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "CM",
            &slug,
            "oauth2",
            "admin",
            "client_secret_post",
            Some(super::OAuthProviderInput {
                authorization_url: "https://auth.example.com/auth".to_string(),
                token_url: "https://auth.example.com/token".to_string(),
                revocation_url: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: false,
            }),
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(created.credential_mode, "admin");

        // admin -> user
        let updated = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_pem: None,
                expected_signing_kid: None,
                apex_api_key: None,
                rotate_apex_signing_key: None,
                retire_apex_previous_keys: None,
                name: None,
                description: None,
                is_active: None,
                authorization_url: None,
                token_url: None,
                revocation_url: None,
                revocation: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: None,
                authorization_nonce_required: None,
                oauth_resource: None,
                device_code_url: None,
                device_token_url: None,
                device_verification_url: None,
                hosted_callback_url: None,
                api_key_instructions: None,
                api_key_url: None,
                icon_url: None,
                documentation_url: None,
                credential_mode: Some("user".to_string()),
                token_endpoint_auth_method: None,
                token_request_encoding: None,
                oauth_request_headers: None,
                supports_oauth_scopes: None,
                extra_auth_params: None,
                device_code_format: None,
                client_id_param_name: None,
                clear_client_credentials: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(updated.credential_mode, "user");

        // user -> both
        let updated2 = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_pem: None,
                expected_signing_kid: None,
                apex_api_key: None,
                rotate_apex_signing_key: None,
                retire_apex_previous_keys: None,
                name: None,
                description: None,
                is_active: None,
                authorization_url: None,
                token_url: None,
                revocation_url: None,
                revocation: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: None,
                authorization_nonce_required: None,
                oauth_resource: None,
                device_code_url: None,
                device_token_url: None,
                device_verification_url: None,
                hosted_callback_url: None,
                api_key_instructions: None,
                api_key_url: None,
                icon_url: None,
                documentation_url: None,
                credential_mode: Some("both".to_string()),
                token_endpoint_auth_method: None,
                token_request_encoding: None,
                oauth_request_headers: None,
                supports_oauth_scopes: None,
                extra_auth_params: None,
                device_code_format: None,
                client_id_param_name: None,
                clear_client_credentials: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(updated2.credential_mode, "both");
    }

    // ── update_provider valid device_code_format ───────────────────

    #[tokio::test]
    async fn update_provider_accepts_valid_device_code_formats() {
        let Some(db) = connect_test_database("prov_svc_upd_dcf_ok").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("dcf-ok-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "DCF",
            &slug,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(created.device_code_format, "rfc8628");

        for format in ["openai", "rfc8628"] {
            let updated = super::update_provider(
                &db,
                &enc,
                &created.id,
                super::ProviderUpdateInput {
                    apex_profile: None,
                    client_assertion: None,
                    client_signing_key_pem: None,
                    expected_signing_kid: None,
                    apex_api_key: None,
                    rotate_apex_signing_key: None,
                    retire_apex_previous_keys: None,
                    name: None,
                    description: None,
                    is_active: None,
                    authorization_url: None,
                    token_url: None,
                    revocation_url: None,
                    revocation: None,
                    default_scopes: None,
                    client_id: None,
                    client_secret: None,
                    supports_pkce: None,
                    authorization_nonce_required: None,
                    oauth_resource: None,
                    device_code_url: None,
                    device_token_url: None,
                    device_verification_url: None,
                    hosted_callback_url: None,
                    api_key_instructions: None,
                    api_key_url: None,
                    icon_url: None,
                    documentation_url: None,
                    credential_mode: None,
                    token_endpoint_auth_method: None,
                    token_request_encoding: None,
                    oauth_request_headers: None,
                    supports_oauth_scopes: None,
                    extra_auth_params: None,
                    device_code_format: Some(format.to_string()),
                    client_id_param_name: None,
                    clear_client_credentials: None,
                },
            )
            .await
            .unwrap();
            assert_eq!(updated.device_code_format, format);
        }
    }

    // ── normalize_telegram_bot_username edge cases ──────────────────

    #[test]
    fn normalize_telegram_bot_username_rejects_at_only() {
        let err = normalize_telegram_bot_username("@")
            .expect_err("@ only should be rejected (empty after trim)");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[test]
    fn normalize_telegram_bot_username_accepts_max_length() {
        // 32 chars: start with letter, end with bot
        let username = format!("A{}bot", "a".repeat(28));
        assert_eq!(username.len(), 32);
        let result = normalize_telegram_bot_username(&username).unwrap();
        assert_eq!(result, username);
    }

    #[test]
    fn normalize_telegram_bot_username_accepts_underscores() {
        let result = normalize_telegram_bot_username("my_cool_bot").unwrap();
        assert_eq!(result, "my_cool_bot");
    }

    #[test]
    fn normalize_telegram_bot_username_rejects_hyphen() {
        let err =
            normalize_telegram_bot_username("my-cool-bot").expect_err("hyphens should be rejected");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    // ── make_test_provider helper checks ───────────────────────────

    #[test]
    fn make_test_provider_has_expected_defaults() {
        let p = make_test_provider("test-slug", "api_key");
        assert_eq!(p.slug, "test-slug");
        assert_eq!(p.provider_type, "api_key");
        assert!(p.is_active);
        assert_eq!(p.credential_mode, "admin");
        assert_eq!(p.created_by, "system");
    }

    // ── seed_default_services creates requirements ─────────────────

    #[tokio::test]
    async fn seed_default_services_creates_provider_requirements() {
        let Some(db) = connect_test_database("prov_svc_svc_reqs").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        super::seed_default_providers(&db, &enc).await.unwrap();
        super::seed_default_services(&db, &enc).await.unwrap();

        let req_col = db.collection::<super::ServiceProviderRequirement>(super::REQUIREMENTS);
        let count = req_col.count_documents(doc! {}).await.unwrap();
        assert!(count > 0, "should have created at least one requirement");
        let delegated_seed_count = DEFAULT_SERVICE_SEEDS
            .iter()
            .filter(|seed| seed.service_auth_method.is_none())
            .count() as u64;
        assert_eq!(count, delegated_seed_count);

        // Verify a specific requirement (openai -> llm-openai)
        let service_col = db.collection::<super::DownstreamService>(super::DOWNSTREAM_SERVICES);
        for seed in DEFAULT_SERVICE_SEEDS {
            let service = service_col
                .find_one(doc! { "slug": seed.service_slug })
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("service '{}' should be seeded", seed.service_slug));
            let req_count = req_col
                .count_documents(doc! { "service_id": &service.id })
                .await
                .unwrap();
            if seed.service_auth_method.is_some() {
                assert_eq!(
                    req_count, 0,
                    "direct-auth service '{}' must not get a provider requirement",
                    seed.service_slug
                );
            } else {
                assert_eq!(
                    req_count, 1,
                    "delegated service '{}' must get exactly one provider requirement",
                    seed.service_slug
                );
            }
        }
        if let Some(openai_svc) = service_col
            .find_one(doc! { "slug": "llm-openai" })
            .await
            .unwrap()
        {
            let req = req_col
                .find_one(doc! { "service_id": &openai_svc.id })
                .await
                .unwrap();
            assert!(
                req.is_some(),
                "llm-openai should have a provider requirement"
            );
            let req = req.unwrap();
            assert_eq!(req.injection_method, "bearer");
        }
    }

    // ── update_provider valid token_endpoint_auth_method ───────────

    #[tokio::test]
    async fn update_provider_accepts_valid_token_auth_methods() {
        let Some(db) = connect_test_database("prov_svc_upd_tam").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let slug = format!("tam-{}", Uuid::new_v4());
        let created = super::create_provider(
            &db,
            &enc,
            "TAM",
            &slug,
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(created.token_endpoint_auth_method, "client_secret_post");

        let updated = super::update_provider(
            &db,
            &enc,
            &created.id,
            super::ProviderUpdateInput {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_pem: None,
                expected_signing_kid: None,
                apex_api_key: None,
                rotate_apex_signing_key: None,
                retire_apex_previous_keys: None,
                name: None,
                description: None,
                is_active: None,
                authorization_url: None,
                token_url: None,
                revocation_url: None,
                revocation: None,
                default_scopes: None,
                client_id: None,
                client_secret: None,
                supports_pkce: None,
                authorization_nonce_required: None,
                oauth_resource: None,
                device_code_url: None,
                device_token_url: None,
                device_verification_url: None,
                hosted_callback_url: None,
                api_key_instructions: None,
                api_key_url: None,
                icon_url: None,
                documentation_url: None,
                credential_mode: None,
                token_endpoint_auth_method: Some("client_secret_basic".to_string()),
                token_request_encoding: None,
                oauth_request_headers: None,
                supports_oauth_scopes: None,
                extra_auth_params: None,
                device_code_format: None,
                client_id_param_name: None,
                clear_client_credentials: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(updated.token_endpoint_auth_method, "client_secret_basic");
    }

    // ── Direct-auth seeds skip provider requirements ───────────────

    #[test]
    fn direct_auth_seeds_have_service_auth_method() {
        let direct_auth_slugs = [
            "api-supabase",
            "api-elevenlabs",
            "api-twilio",
            "api-github-pat",
            "api-telegram-bot",
            "api-discord-bot",
            "api-lark-bot",
            "api-feishu-bot",
            "aws-cost-explorer",
        ];
        for slug in direct_auth_slugs {
            let seed = DEFAULT_SERVICE_SEEDS
                .iter()
                .find(|s| s.service_slug == slug);
            if let Some(seed) = seed {
                assert!(
                    seed.service_auth_method.is_some(),
                    "direct-auth seed '{slug}' must have a service_auth_method"
                );
            }
        }
    }

    #[tokio::test]
    async fn admin_form_optional_provider_text_clears_are_absent() {
        let db = connect_test_database("admin_form_provider_clear")
            .await
            .expect("Mongo required");
        let enc = test_encryption_keys();
        let provider = super::create_provider(
            &db,
            &enc,
            "Clear",
            "clear-test",
            "api_key",
            "admin",
            "client_secret_post",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "test",
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let fields = [
            "description",
            "api_key_instructions",
            "api_key_url",
            "icon_url",
            "documentation_url",
            "client_id_param_name",
        ];
        let mut set = bson::Document::new();
        for field in fields {
            set.insert(field, "saved");
        }
        db.collection::<bson::Document>(crate::models::provider_config::COLLECTION_NAME)
            .update_one(doc! {"_id": &provider.id}, doc! {"$set": set})
            .await
            .unwrap();
        let saved = super::update_provider(
            &db,
            &enc,
            &provider.id,
            super::ProviderUpdateInput {
                description: Some(" ".into()),
                api_key_instructions: Some("".into()),
                api_key_url: Some("".into()),
                icon_url: Some("".into()),
                documentation_url: Some("".into()),
                client_id_param_name: Some("".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(saved.description.is_none());
        assert!(saved.icon_url.is_none());
        let raw = db
            .collection::<bson::Document>(crate::models::provider_config::COLLECTION_NAME)
            .find_one(doc! {"_id": &provider.id})
            .await
            .unwrap()
            .unwrap();
        for field in fields {
            assert!(!raw.contains_key(field), "{field} must be absent");
        }
    }

    #[test]
    fn supabase_seed_uses_project_url_and_direct_apikey_header() {
        let seed = DEFAULT_SERVICE_SEEDS
            .iter()
            .find(|seed| seed.service_slug == "api-supabase")
            .expect("api-supabase seed should exist");

        assert_eq!(seed.provider_slug, "supabase");
        assert_eq!(seed.base_url, "https://project-ref.supabase.co/rest/v1");
        assert_eq!(seed.service_auth_method, Some("header"));
        assert_eq!(seed.service_auth_key_name, Some("apikey"));
        assert_eq!(seed.service_category, "connection");
        assert!(seed.requires_user_credential);
        assert!(
            crate::services::catalog_spec_registry::spec_path_for_slug(seed.service_slug).is_none()
        );

        let (caps, streaming) = seed_capability_override("api-supabase")
            .expect("api-supabase should have a capability override");
        assert!(caps.supports_proxy_read);
        assert!(caps.supports_proxy_write);
        assert!(caps.supports_direct_downstream_auth);
        assert!(!caps.supports_websocket);
        assert!(!caps.supports_streaming);
        assert!(!streaming);
    }
}

#[cfg(test)]
mod opaque_seeded_header_tests {
    use super::*;
    fn compatible_keys() -> EncryptionKeys {
        let mut keys = crate::test_utils::test_encryption_keys();
        keys.set_contextual_record_writes(false);
        keys
    }

    #[tokio::test]
    async fn compatible_startup_preserves_plaintext_seed_shape() {
        let db =
            crate::test_utils::connect_transaction_test_database("seed_headers_compatible").await;
        let keys = compatible_keys();
        seed_default_providers(&db, &keys).await.unwrap();
        seed_default_services(&db, &keys).await.unwrap();
        let col = db.collection::<bson::Document>(DOWNSTREAM_SERVICES);
        for seed in DEFAULT_SERVICE_SEEDS {
            let Some(entries) = seed.default_request_headers else {
                continue;
            };
            let source = col
                .find_one(doc! {"slug":seed.service_slug})
                .await
                .unwrap()
                .unwrap();
            let expected: Vec<bson::Bson> = entries
                .iter()
                .map(|entry| {
                    bson::Bson::Document(doc! {
                        "name":entry.name, "value":entry.value, "overridable":entry.overridable,
                        "sensitive":entry.sensitive, "value_encrypted":bson::Bson::Null,
                        "value_context_version":bson::Bson::Null,
                    })
                })
                .collect();
            assert_eq!(
                source.get_array("default_request_headers").unwrap(),
                &expected
            );
            let custom = doc! {"name":"X-Custom","value":"kept","additive_unknown":"opaque"};
            col.update_one(
                doc! {"_id":source.get("_id").unwrap()},
                doc! {"$set":{"default_request_headers":[custom.clone()]}},
            )
            .await
            .unwrap();
            ensure_seeded_default_request_headers(&col.clone_with_type(), &keys, Utc::now())
                .await
                .unwrap();
            let reconciled = col
                .find_one(doc! {"_id":source.get("_id").unwrap()})
                .await
                .unwrap()
                .unwrap();
            let mut reconciled_expected = vec![bson::Bson::Document(custom)];
            reconciled_expected.extend(expected);
            assert_eq!(
                reconciled.get_array("default_request_headers").unwrap(),
                &reconciled_expected
            );
        }
        db.drop().await.unwrap();
    }

    async fn assert_strict_seed(
        keys: &EncryptionKeys,
        source: &bson::Document,
        owner: &str,
        seeded: &[SeededHeader],
    ) {
        let stored: Vec<DefaultRequestHeader> =
            bson::from_bson(source.get("default_request_headers").unwrap().clone()).unwrap();
        let resolved = super::super::default_header_service::decode(
            Some(keys),
            DOWNSTREAM_SERVICES,
            source.get_str("_id").unwrap(),
            owner,
            Some(&stored),
        )
        .await
        .expect("Strict seeded default headers must decode");
        assert!(stored.iter().all(|h| h.value.is_empty()
            && h.value_context_version == Some(4)
            && h.value_encrypted.is_some()));
        for seed in seeded {
            assert!(resolved.iter().any(|h| h.name == seed.name
                && h.value.as_str() == seed.value
                && h.overridable == seed.overridable
                && h.sensitive == seed.sensitive));
        }
        super::super::default_header_service::verify_current_snapshot(
            keys,
            DOWNSTREAM_SERVICES,
            source,
            owner,
        )
        .await
        .unwrap();
        assert!(
            super::super::default_header_service::verify_current_snapshot(
                keys,
                DOWNSTREAM_SERVICES,
                source,
                "wrong-owner"
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn strict_startup_fresh_seeds_authenticate_and_repeat_without_rewrite() {
        let db =
            crate::test_utils::connect_transaction_test_database("seed_headers_strict_fresh").await;
        let mut keys = crate::test_utils::test_encryption_keys();
        keys.set_allow_legacy_record_reads(false);
        seed_default_providers(&db, &keys).await.unwrap();
        seed_default_services(&db, &keys).await.unwrap();
        let col = db.collection::<bson::Document>(DOWNSTREAM_SERVICES);
        let mut sources = Vec::new();
        for seed in DEFAULT_SERVICE_SEEDS {
            let Some(entries) = seed.default_request_headers else {
                continue;
            };
            let source = col
                .find_one(doc! {"slug":seed.service_slug})
                .await
                .unwrap()
                .unwrap();
            assert_strict_seed(&keys, &source, "system", entries).await;
            sources.push(source);
        }
        seed_default_services(&db, &keys).await.unwrap();
        for source in sources {
            let actual = col
                .find_one(doc! {"_id":source.get("_id").unwrap()})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                actual.get("default_request_headers"),
                source.get("default_request_headers")
            );
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn strict_reconciliation_uses_effective_owner_preserves_opaque_entries_and_is_idempotent()
    {
        let db =
            crate::test_utils::connect_transaction_test_database("seed_headers_strict_reconcile")
                .await;
        let mut keys = crate::test_utils::test_encryption_keys();
        keys.set_allow_legacy_record_reads(false);
        seed_default_providers(&db, &keys).await.unwrap();
        seed_default_services(&db, &keys).await.unwrap();
        let col = db.collection::<bson::Document>(DOWNSTREAM_SERVICES);
        let service = col
            .find_one(doc! {"slug":"llm-anthropic"})
            .await
            .unwrap()
            .unwrap();
        let id = service.get_str("_id").unwrap();
        for (index, owner_field) in [
            Some(bson::Bson::String("owner".into())),
            Some(bson::Bson::Null),
            None,
        ]
        .into_iter()
        .enumerate()
        {
            let owner = if index == 0 { "owner" } else { "creator" };
            let mut input: Vec<_> = ANTHROPIC_DEFAULT_HEADERS
                .iter()
                .map(
                    |seed| crate::models::default_request_header::DefaultRequestHeader {
                        name: seed.name.into(),
                        value: seed.value.to_string().into(),
                        overridable: seed.overridable,
                        sensitive: seed.sensitive,
                    },
                )
                .collect();
            input.push(
                crate::models::default_request_header::DefaultRequestHeader {
                    name: "X-Custom".into(),
                    value: "keep-custom".to_string().into(),
                    overridable: true,
                    sensitive: true,
                },
            );
            let stored = super::super::default_header_service::encode(
                Some(&keys),
                DOWNSTREAM_SERVICES,
                id,
                owner,
                input,
            )
            .await
            .unwrap()
            .unwrap();
            let mut values: Vec<_> = stored
                .iter()
                .map(|header| bson::to_document(header).unwrap())
                .collect();
            let opaque = values.last_mut().unwrap();
            opaque.insert("additive_unknown", doc! {"nested":"retained"});
            let opaque = opaque.clone();
            let mut source = service.clone();
            source.insert("created_by", "creator");
            source.insert("default_request_headers", values);
            match owner_field {
                Some(value) => {
                    source.insert("owner_user_id", value);
                }
                None => {
                    source.remove("owner_user_id");
                }
            }
            col.replace_one(doc! {"_id":id}, source).await.unwrap();
            col.update_one(doc! {"_id":id}, doc! {"$pull":{"default_request_headers":{"name":ANTHROPIC_DEFAULT_HEADERS[0].name}}}).await.unwrap();
            let before = col.find_one(doc! {"_id":id}).await.unwrap().unwrap();
            let existing = before.get_array("default_request_headers").unwrap();
            seed_default_services(&db, &keys).await.unwrap();
            let actual = col.find_one(doc! {"_id":id}).await.unwrap().unwrap();
            let actual_headers = actual.get_array("default_request_headers").unwrap();
            assert_eq!(&actual_headers[..existing.len()], existing.as_slice());
            assert_eq!(
                actual_headers[existing.len() - 1],
                bson::Bson::Document(opaque)
            );
            assert_strict_seed(&keys, &actual, owner, ANTHROPIC_DEFAULT_HEADERS).await;
            seed_default_services(&db, &keys).await.unwrap();
            assert_eq!(
                col.find_one(doc! {"_id":id}).await.unwrap().unwrap(),
                actual
            );
        }
        db.drop().await.unwrap();
    }
    #[tokio::test]
    async fn seed_reconciliation_cas_preserves_encrypted_edit_migration_and_transfer() {
        let db = crate::test_utils::connect_transaction_test_database("seeded_header_cas").await;
        let col = db.collection::<bson::Document>("downstream_services");
        let original = doc! {"_id":"row", "owner_user_id":"owner", "created_by":"creator",
        "default_request_headers":[{"name":"X-Secret","value":"", "sensitive":true,
            "value_encrypted":bson::Binary {subtype:bson::spec::BinarySubtype::Generic,bytes:vec![7;40]},
            "value_context_version":3,"additive_unknown":"preserved"}]};
        col.insert_one(original.clone()).await.unwrap();
        for keys in [compatible_keys(), crate::test_utils::test_encryption_keys()] {
            let (filter, update) =
                seeded_header_update(&original, ANTHROPIC_DEFAULT_HEADERS, &keys, Utc::now())
                    .await
                    .unwrap()
                    .unwrap();
            let appended = update
                .get_document("$set")
                .unwrap()
                .get_array("default_request_headers")
                .unwrap();
            for header in &appended[1..] {
                let header: DefaultRequestHeader = bson::from_bson(header.clone()).unwrap();
                if keys.contextual_record_writes() {
                    assert!(header.value.is_empty());
                    assert_eq!(header.value_context_version, Some(4));
                    assert!(header.value_encrypted.is_some());
                } else {
                    assert!(header.value_encrypted.is_none());
                }
            }
            for change in [
                doc! {"owner_user_id":"next-owner"},
                doc! {"default_request_headers":[{"name":"X-Replacement","value":"new"}]},
                doc! {"default_request_headers.0.value_context_version":4},
            ] {
                col.replace_one(doc! {"_id":"row"}, original.clone())
                    .await
                    .unwrap();
                col.update_one(doc! {"_id":"row"}, doc! {"$set":change})
                    .await
                    .unwrap();
                assert_eq!(
                    col.update_one(filter.clone(), update.clone())
                        .await
                        .unwrap()
                        .matched_count,
                    0
                );
            }
            col.replace_one(doc! {"_id":"row"}, original.clone())
                .await
                .unwrap();
            assert_eq!(
                col.update_one(filter, update).await.unwrap().matched_count,
                1
            );
            let actual = col.find_one(doc! {"_id":"row"}).await.unwrap().unwrap();
            assert_eq!(
                actual.get_array("default_request_headers").unwrap()[0],
                original.get_array("default_request_headers").unwrap()[0]
            );
            assert!(
                seeded_header_update(&actual, ANTHROPIC_DEFAULT_HEADERS, &keys, Utc::now())
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        db.drop().await.unwrap();
    }
    #[tokio::test]
    async fn required_headers_reserve_capacity_and_never_install_seventeen() {
        let names: Vec<String> = (0..16).map(|n| format!("X-Custom-{n}")).collect();
        assert!(
            validate_seeded_header_capacity("llm-anthropic", names.iter().map(String::as_str))
                .is_err()
        );
        let mut row = doc! {"_id":"row","default_request_headers":names.iter().map(|name|doc! {"name":name,"value":"v"}).collect::<Vec<_>>()};
        for keys in [compatible_keys(), crate::test_utils::test_encryption_keys()] {
            assert!(matches!(
                seeded_header_update(&row, ANTHROPIC_DEFAULT_HEADERS, &keys, Utc::now()).await,
                Err(AppError::Conflict(_))
            ));
        }
        row.insert(
            "default_request_headers",
            names[..14]
                .iter()
                .map(|name| doc! {"name":name,"value":"v"})
                .collect::<Vec<_>>(),
        );
        let (_, update) = seeded_header_update(
            &row,
            ANTHROPIC_DEFAULT_HEADERS,
            &compatible_keys(),
            Utc::now(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            update
                .get_document("$set")
                .unwrap()
                .get_array("default_request_headers")
                .unwrap()
                .len(),
            16
        );
    }
}

#[cfg(test)]
pub(crate) mod apex_update_test_gate {
    use std::sync::{Arc, LazyLock, Mutex};
    pub(crate) struct Gate {
        pub(crate) entered: tokio::sync::Notify,
        pub(crate) release: tokio::sync::Notify,
    }
    static GATES: LazyLock<Mutex<std::collections::HashMap<String, Arc<Gate>>>> =
        LazyLock::new(Default::default);
    pub(crate) fn hold(id: &str) -> Arc<Gate> {
        let gate = Arc::new(Gate {
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        GATES.lock().unwrap().insert(id.into(), gate.clone());
        gate
    }
    pub(crate) async fn wait(id: &str) {
        let gate = GATES.lock().unwrap().remove(id);
        if let Some(gate) = gate {
            gate.entered.notify_one();
            gate.release.notified().await;
        }
    }
}
