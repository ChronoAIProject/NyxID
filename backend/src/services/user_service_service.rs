use chrono::Utc;
use futures::TryStreamExt;
use mongodb::options::FindOptions;
use mongodb::{
    Database,
    bson::{self, Document, doc},
    options::ReturnDocument,
};
use uuid::Uuid;

use crate::errors::{AppError, AppResult};
use crate::models::downstream_service::COLLECTION_NAME as DOWNSTREAM_SERVICES;
use crate::models::org_membership::OrgRole;
use crate::models::ssh_auth_mode::SshAuthMode;
use crate::models::user::COLLECTION_NAME as USERS;
use crate::models::user_api_key::COLLECTION_NAME as USER_API_KEYS;
use crate::models::user_endpoint::COLLECTION_NAME as USER_ENDPOINTS;
use crate::models::user_service::{AUTO_PROVISION_SOURCE, COLLECTION_NAME, UserService};
use crate::models::ws_frame_injection::WsFrameInjection;
use crate::mw::auth::SERVICE_DELEGATION_SCOPES;
use crate::services::api_key_mutation_service::{map_transaction_error, transaction_result};
use crate::services::service_history::{
    self,
    transaction::{self, Transaction},
};
use crate::services::{
    agent_binding_service, audit_service, node_service, org_service, ws_frame_injector,
};

/// Valid auth methods for user services.
///
/// - `bearer`: `Authorization: Bearer <credential>` (standard OAuth bearer)
/// - `bot_bearer`: `Authorization: Bot <credential>` (Discord bot tokens)
/// - `header`: custom header named by `auth_key_name` set to `<credential>`
/// - `query`: URL query parameter `<auth_key_name>=<credential>`
/// - `basic`: HTTP Basic auth, credential is `username:password`
/// - `body`: merge `{<auth_key_name>: <credential>}` into the JSON request
///   body (POST/PUT/PATCH only) for providers that require credentials in
///   the payload rather than a header
/// - `token_exchange`: credential is a JSON blob; the proxy exchanges it
///   for a short-lived access token using the service's
///   `TokenExchangeConfig`, caches the result, and injects the token on
///   every outbound request (Lark/Feishu tenant tokens, OAuth 2.0
///   client_credentials, etc.)
/// - `path`: inject credential into URL path as a prefix segment
///   (`/<auth_key_name><credential>/...`), e.g. Telegram Bot API
///   (`/bot<token>/sendMessage`)
/// - `none`: no credential injection
pub(crate) const VALID_AUTH_METHODS: &[&str] = &[
    "bearer",
    "bot_bearer",
    "header",
    "query",
    "basic",
    "body",
    "token_exchange",
    "path",
    // AWS cloud-billing method. Credential is a JSON blob (see
    // `nyxid_cloud_auth::aws_sigv4::AwsCredentials`); signing happens
    // at the proxy boundary. `auth_key_name` is unused. NyxID#716.
    "aws_sigv4",
    "ifttt_webhook",
    "ifttt_mcp",
    "none",
];

/// Valid identity propagation modes.
pub(crate) const VALID_IDENTITY_MODES: &[&str] = &["none", "headers", "jwt", "both"];
/// Identity propagation and delegation token configuration.
#[derive(Clone, Debug)]
pub struct IdentityConfig {
    pub identity_propagation_mode: String,
    pub identity_include_user_id: bool,
    pub identity_include_email: bool,
    pub identity_include_name: bool,
    pub identity_jwt_audience: Option<String>,
    pub forward_access_token: bool,
    pub inject_delegation_token: bool,
    pub delegation_token_scope: String,
}

fn ensure_user_managed_service(service: &UserService) -> AppResult<()> {
    if matches!(
        service.source.as_deref(),
        Some(AUTO_PROVISION_SOURCE | crate::services::voice::access::BOUND_SOURCE)
    ) || service.credential_binding.as_deref() == Some("platform")
    {
        return Err(AppError::Forbidden(
            "Auto-connected services are platform managed and cannot be modified".to_string(),
        ));
    }
    Ok(())
}

/// Platform-bound connections retain cosmetic controls; routing inputs are
/// catalog-owned. Automatic rows remain wholly managed by reconciliation.
pub fn ensure_service_fields_editable(
    service: &UserService,
    routing_fields: &[(&str, bool)],
) -> AppResult<()> {
    if service.source.as_deref() == Some(crate::services::voice::access::BOUND_SOURCE) {
        if let Some((field, _)) = routing_fields.iter().find(|(_, present)| *present) {
            return Err(AppError::Forbidden(format!(
                "Bot voice connections have a fixed binding; cannot change {field}"
            )));
        }
        // Owners may disable/delete a connection normally. This is not auto-provisioned.
        return Ok(());
    }
    if service.credential_binding.as_deref() == Some("platform")
        && service.source.as_deref() != Some(AUTO_PROVISION_SOURCE)
    {
        if let Some((field, _)) = routing_fields.iter().find(|(_, present)| *present) {
            return Err(AppError::ValidationError(format!(
                "Switch to your own key to change {field}"
            )));
        }
        return Ok(());
    }
    ensure_user_managed_service(service)
}

/// Whether an organization role can execute a service after applying the
/// service's admin-only policy. Personal service access does not use this
/// predicate because admin-only applies only to organization membership.
pub(crate) fn role_can_proxy_service(role: OrgRole, service: &UserService) -> bool {
    role.can_proxy() && (!service.admin_only || role.can_admin())
}

#[cfg(test)]
mod access_policy_tests {
    use super::*;

    #[test]
    fn admin_only_execution_policy_distinguishes_members_from_admins() {
        let mut service = crate::test_utils::test_user_service(
            "service-id",
            "org-id",
            "service",
            "endpoint-id",
            None,
            None,
        );

        assert!(role_can_proxy_service(OrgRole::Member, &service));
        assert!(!role_can_proxy_service(OrgRole::Viewer, &service));

        service.admin_only = true;
        assert!(!role_can_proxy_service(OrgRole::Member, &service));
        assert!(!role_can_proxy_service(OrgRole::Viewer, &service));
        assert!(role_can_proxy_service(OrgRole::Admin, &service));
    }
}

/// Return endpoint ids whose target URL is owned by platform auto-provisioning.
/// The URL remains stored normally for proxy resolution; callers use this set
/// only when constructing user-facing endpoint responses.
pub async fn auto_connected_endpoint_ids(
    db: &mongodb::Database,
    user_id: &str,
) -> AppResult<std::collections::HashSet<String>> {
    let services: Vec<bson::Document> = db
        .collection::<bson::Document>(COLLECTION_NAME)
        .find(doc! {
            "user_id": user_id,
            "$or": [{ "source": {"$in":[AUTO_PROVISION_SOURCE, crate::services::voice::access::BOUND_SOURCE]} }, { "credential_binding": "platform" }],
        })
        .with_options(
            FindOptions::builder()
                .projection(doc! { "endpoint_id": 1 })
                .build(),
        )
        .await?
        .try_collect()
        .await?;
    services
        .into_iter()
        .map(|service| {
            service
                .get_str("endpoint_id")
                .map(str::to_owned)
                .map_err(|error| {
                    AppError::Internal(format!(
                        "Invalid auto-connected endpoint_id projection: {error}"
                    ))
                })
        })
        .collect()
}

/// Reject user mutations against an endpoint referenced by any
/// auto-connected service owned by `user_id`.
pub async fn ensure_user_managed_endpoint(
    db: &mongodb::Database,
    user_id: &str,
    endpoint_id: &str,
) -> AppResult<()> {
    let count = db
        .collection::<mongodb::bson::Document>(COLLECTION_NAME)
        .count_documents(doc! {
            "user_id": user_id,
            "endpoint_id": endpoint_id,
            "$or": [{ "source": {"$in":[AUTO_PROVISION_SOURCE, crate::services::voice::access::BOUND_SOURCE]} }, { "credential_binding": "platform" }],
        })
        .await?;
    if count > 0 {
        return Err(AppError::Forbidden(
            "Auto-connected service endpoints are platform managed and cannot be modified"
                .to_string(),
        ));
    }
    Ok(())
}

impl IdentityConfig {
    pub fn none() -> Self {
        Self {
            identity_propagation_mode: "none".to_string(),
            identity_include_user_id: false,
            identity_include_email: false,
            identity_include_name: false,
            identity_jwt_audience: None,
            forward_access_token: false,
            inject_delegation_token: false,
            delegation_token_scope: "llm:proxy".to_string(),
        }
    }
}

pub(crate) fn validate_ifttt_identity(
    auth_method: &str,
    mode: &str,
    forward_access_token: bool,
    inject_delegation_token: bool,
) -> AppResult<()> {
    if matches!(
        auth_method,
        nyxid_service_adapters::ifttt::AUTH_METHOD | nyxid_service_adapters::ifttt_mcp::AUTH_METHOD
    ) && (mode != "none" || forward_access_token || inject_delegation_token)
    {
        return Err(AppError::ValidationError(
            "IFTTT does not support identity, access-token, or delegation-token forwarding".into(),
        ));
    }
    Ok(())
}

async fn validate_ifttt_endpoint(
    db: &Database,
    auth_method: &str,
    endpoint_id: &str,
    replacement_url: Option<&str>,
    node_id: Option<&str>,
) -> AppResult<()> {
    if !matches!(
        auth_method,
        nyxid_service_adapters::ifttt::AUTH_METHOD | nyxid_service_adapters::ifttt_mcp::AUTH_METHOD
    ) {
        return Ok(());
    }
    if auth_method == nyxid_service_adapters::ifttt_mcp::AUTH_METHOD
        && node_id.is_some_and(|id| !id.is_empty())
    {
        return Err(AppError::ValidationError(
            "IFTTT OAuth connections use server routing".into(),
        ));
    }
    let existing;
    let url = match replacement_url {
        Some(url) => url,
        None => {
            existing = db
                .collection::<crate::models::user_endpoint::UserEndpoint>(USER_ENDPOINTS)
                .find_one(doc! { "_id": endpoint_id })
                .await?
                .ok_or_else(|| AppError::NotFound("Endpoint not found".into()))?;
            &existing.url
        }
    };
    if url.is_empty() && node_id.is_some_and(|id| !id.is_empty()) {
        return Ok(());
    }
    if auth_method == nyxid_service_adapters::ifttt_mcp::AUTH_METHOD {
        return nyxid_service_adapters::ifttt_mcp::validate_destination(url)
            .map_err(|error| AppError::ValidationError(error.to_string()));
    }
    nyxid_service_adapters::ifttt::validate_destination(url)
        .map_err(|error| AppError::ValidationError(error.to_string()))
}

fn validate_identity_config(config: &IdentityConfig) -> AppResult<()> {
    if !VALID_IDENTITY_MODES.contains(&config.identity_propagation_mode.as_str()) {
        return Err(AppError::ValidationError(format!(
            "Invalid identity_propagation_mode '{}'. Valid: {}",
            config.identity_propagation_mode,
            VALID_IDENTITY_MODES.join(", ")
        )));
    }

    if let Some(audience) = config.identity_jwt_audience.as_deref()
        && audience.len() > 2048
    {
        return Err(AppError::ValidationError(
            "identity_jwt_audience must not exceed 2048 characters".to_string(),
        ));
    }

    for scope in config.delegation_token_scope.split_whitespace() {
        if !SERVICE_DELEGATION_SCOPES.contains(&scope) {
            return Err(AppError::ValidationError(format!(
                "Invalid delegation_token_scope '{}'. Must be one of: {}",
                scope,
                SERVICE_DELEGATION_SCOPES.join(", ")
            )));
        }
    }

    Ok(())
}

fn normalize_identity_config(config: &IdentityConfig) -> AppResult<IdentityConfig> {
    validate_identity_config(config)?;

    let normalized_scope = {
        let scopes: Vec<&str> = config.delegation_token_scope.split_whitespace().collect();
        if scopes.is_empty() {
            "llm:proxy".to_string()
        } else {
            scopes.join(" ")
        }
    };

    Ok(IdentityConfig {
        identity_propagation_mode: config.identity_propagation_mode.clone(),
        identity_include_user_id: config.identity_include_user_id,
        identity_include_email: config.identity_include_email,
        identity_include_name: config.identity_include_name,
        identity_jwt_audience: config.identity_jwt_audience.clone(),
        forward_access_token: config.forward_access_token,
        inject_delegation_token: config.inject_delegation_token,
        delegation_token_scope: normalized_scope,
    })
}

/// Validate a slug: 1-80 chars, lowercase alphanumeric + hyphens, no
/// leading/trailing/consecutive hyphens.
pub(crate) fn validate_slug(slug: &str) -> AppResult<()> {
    if slug.is_empty() || slug.len() > 80 {
        return Err(AppError::ValidationError(
            "Slug must be between 1 and 80 characters".to_string(),
        ));
    }
    if !slug
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(AppError::ValidationError(
            "Slug must contain only lowercase letters, digits, and hyphens".to_string(),
        ));
    }
    if slug.starts_with('-') || slug.ends_with('-') {
        return Err(AppError::ValidationError(
            "Slug must not start or end with a hyphen".to_string(),
        ));
    }
    if slug.contains("--") {
        return Err(AppError::ValidationError(
            "Slug must not contain consecutive hyphens".to_string(),
        ));
    }
    Ok(())
}

fn validate_auth_method(method: &str) -> AppResult<()> {
    if !VALID_AUTH_METHODS.contains(&method) {
        return Err(AppError::ValidationError(format!(
            "Invalid auth_method '{}'. Valid: {}",
            method,
            VALID_AUTH_METHODS.join(", ")
        )));
    }
    Ok(())
}

pub(crate) fn auth_method_requires_key_name(auth_method: &str) -> bool {
    matches!(auth_method, "header" | "query" | "path" | "body")
}

pub(crate) fn auth_key_name_required_message(auth_method: &str) -> String {
    format!(
        "auth_key_name is required when auth_method is '{auth_method}' \
         (e.g. 'X-API-Key' for header, 'key' for query, 'app_secret' for body)"
    )
}

/// Validate the auth fields used by assistant service updates before any
/// sibling endpoint write occurs. The full update path performs the same
/// checks; this public helper lets transactional callers fail closed before
/// starting their multi-document mutation.
pub fn validate_service_auth_update(
    current: &UserService,
    auth_method: Option<&str>,
    auth_key_name: Option<&str>,
) -> AppResult<()> {
    ensure_user_managed_service(current)?;
    if let Some(am) = auth_method {
        validate_auth_method(am)?;
        if am != "none" && current.api_key_id.is_none() {
            return Err(AppError::BadRequest(
                "This service has no stored credential. Add one before changing auth_method."
                    .to_string(),
            ));
        }
    }
    let effective_auth_method = auth_method.unwrap_or(&current.auth_method);
    if auth_method_requires_key_name(effective_auth_method) {
        let effective_auth_key_name = auth_key_name.unwrap_or(&current.auth_key_name);
        if effective_auth_key_name.trim().is_empty() {
            return Err(AppError::ValidationError(auth_key_name_required_message(
                effective_auth_method,
            )));
        }
    }
    let has_node_route = current
        .node_id
        .as_deref()
        .is_some_and(|node_id| !node_id.is_empty());
    if effective_auth_method == "body" && has_node_route {
        return Err(AppError::ValidationError(
            "auth_method 'body' is not supported for node-routed services. \
             Credential body injection only works for direct (non-node) routing."
                .to_string(),
        ));
    }
    if effective_auth_method == "token_exchange" && has_node_route {
        return Err(AppError::ValidationError(
            "auth_method 'token_exchange' is not supported for node-routed services. \
             The token exchange runs server-side and does not flow through nodes."
                .to_string(),
        ));
    }
    Ok(())
}

/// Commit a UserService mutation with its authoritative timestamp and
/// monotonic state-version increment inside a caller-owned transaction.
pub async fn commit_user_service_mutation(
    db: &Database,
    session: &mut crate::services::service_history::transaction::Transaction,
    owner_id: &str,
    service_id: &str,
    extra_set: Document,
) -> AppResult<UserService> {
    crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
        .find_one_and_update(
            doc! { "_id": service_id, "user_id": owner_id },
            versioned_service_update(extra_set),
        )
        .return_document(ReturnDocument::After)
        .session(session)
        .await?
        .ok_or_else(|| AppError::NotFound("User service not found".to_string()))
}

/// List all active user services for a user.
///
/// Active-only is the safe default and is what every enforcement consumer
/// wants (proxy discovery, MCP catalog, OAuth resource indicators, API-key
/// scope checks, assistant readiness). Only the `/keys` management listing
/// wants disabled rows too — it goes through
/// [`list_user_services_with_sources_including_disabled`].
pub async fn list_user_services(
    db: &mongodb::Database,
    user_id: &str,
) -> AppResult<Vec<UserService>> {
    list_user_services_inner(db, user_id, false).await
}

async fn list_user_services_inner(
    db: &mongodb::Database,
    user_id: &str,
    include_disabled: bool,
) -> AppResult<Vec<UserService>> {
    let mut services =
        list_user_services_selected(db, &[user_id], include_disabled, None, None).await?;
    let retired = retired_catalog_ids(db, services.iter()).await?;
    services.retain(|s| {
        s.catalog_service_id
            .as_ref()
            .is_none_or(|id| !retired.contains(id))
    });
    Ok(services)
}

async fn list_user_services_selected(
    db: &mongodb::Database,
    owners: &[&str],
    include_disabled: bool,
    selected: Option<&[String]>,
    catalog_service_id: Option<&str>,
) -> AppResult<Vec<UserService>> {
    let mut filter = match owners {
        [owner] => doc! { "user_id": *owner },
        _ => doc! { "user_id": { "$in": owners } },
    };
    if let Some(ids) = selected {
        filter.insert("_id", doc! { "$in": ids });
    }
    if let Some(id) = catalog_service_id {
        filter.insert("catalog_service_id", id);
    }
    if !include_disabled {
        filter.insert("is_active", true);
    }
    let services: Vec<UserService> =
        crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
            .find(filter)
            .sort(doc! { "created_at": -1 })
            .await?
            .try_collect()
            .await?;
    Ok(services)
}

async fn retired_catalog_ids<'a>(
    db: &Database,
    services: impl Iterator<Item = &'a UserService>,
) -> AppResult<std::collections::HashSet<String>> {
    let catalog_ids: std::collections::HashSet<_> = services
        .filter_map(|s| s.catalog_service_id.as_deref())
        .collect();
    if catalog_ids.is_empty() {
        return Ok(Default::default());
    }
    let retired: Vec<mongodb::bson::Document> = db
        .collection::<mongodb::bson::Document>(crate::models::downstream_service::COLLECTION_NAME)
        .find(
            doc! { "_id": { "$in": catalog_ids.into_iter().collect::<Vec<_>>() }, "$or": [
                { "service_category": super::retired_service_service::RETIRED_CATEGORY },
                { "service_category": "internal", "slug": { "$regex": "^platform-" } },
            ] },
        )
        .projection(doc! { "_id": 1 })
        .await?
        .try_collect()
        .await?;
    Ok(retired
        .iter()
        .filter_map(|row| row.get_str("_id").ok().map(str::to_owned))
        .collect())
}

/// Provenance tag distinguishing personal credentials from org-shared ones.
///
/// Personal entries are owned directly by the actor; org entries are owned
/// by an org user the actor is a member of. Viewer-role memberships also
/// surface here with `allowed: false` so the UI can show "you can see this
/// but cannot use it".
#[derive(Debug, Clone)]
pub enum CredentialSource {
    Personal,
    Org {
        org_user_id: String,
        org_name: String,
        /// Org avatar (`User.avatar_url` on the org's user record). Surfaced
        /// to the frontend so shared org sources on `/keys` can render the
        /// same avatar as the Organizations page (#545); `None` when the org
        /// has no avatar configured.
        org_avatar_url: Option<String>,
        role: OrgRole,
        allowed: bool,
    },
}

impl CredentialSource {
    pub fn is_viewer_org(&self) -> bool {
        matches!(
            self,
            Self::Org {
                role: OrgRole::Viewer,
                ..
            }
        )
    }
}

/// A user service paired with the provenance of its credentials.
#[derive(Debug, Clone)]
pub struct UserServiceWithSource {
    pub service: UserService,
    pub source: CredentialSource,
}

/// List all user services visible to a person, including those inherited
/// from org memberships. Personal entries come first, then one section per
/// org. Viewer-role org services are returned with `allowed = false` so the
/// UI can render them as read-only.
///
/// **Dedup rule:** if the actor has both a personal and an org-inherited
/// service for the same slug, both are returned. The frontend groups by
/// `source` and the proxy resolution path picks personal first.
pub async fn list_user_services_with_sources(
    db: &mongodb::Database,
    user_id: &str,
) -> AppResult<Vec<UserServiceWithSource>> {
    list_user_services_with_sources_impl(db, user_id, false, false).await
}

#[derive(serde::Deserialize)]
pub(crate) struct CatalogDisplay {
    #[serde(rename = "_id")]
    id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    slug: String,
    #[serde(default)]
    service_category: String,
    #[serde(default)]
    is_active: bool,
}

/// Read-only lists leave removal of stale automatic rows to reconciliation.
pub(crate) fn visible_in_inventory(service: &UserService, catalog_active: bool) -> bool {
    service.source.as_deref() != Some(AUTO_PROVISION_SOURCE) || catalog_active
}

pub(crate) async fn list_for_display(
    db: &Database,
    user_id: &str,
) -> AppResult<(
    Vec<UserServiceWithSource>,
    std::collections::HashMap<String, CatalogDisplay>,
)> {
    let memberships = org_service::list_memberships_for_member(db, user_id, false).await?;
    let mut services = scoped_service_candidates(
        db,
        user_id,
        false,
        false,
        &memberships,
        ServiceSelection {
            ids: None,
            catalog_service_id: None,
        },
    )
    .await?;
    let ids: std::collections::HashSet<_> = services
        .iter()
        .filter_map(|row| row.service.catalog_service_id.as_deref())
        .collect();
    let mut catalog = std::collections::HashMap::new();
    if !ids.is_empty() {
        let rows: Vec<CatalogDisplay> = db
            .collection(DOWNSTREAM_SERVICES)
            .find(doc! {"_id":{"$in":ids.into_iter().collect::<Vec<_>>()}})
            .projection(doc! {"name":1,"description":1,"slug":1,"service_category":1,"is_active":1})
            .await?
            .try_collect()
            .await?;
        catalog.extend(rows.into_iter().map(|row| (row.id.clone(), row)));
    }
    services.retain(|row| {
        let entry = row
            .service
            .catalog_service_id
            .as_ref()
            .and_then(|id| catalog.get(id));
        visible_in_inventory(&row.service, entry.is_some_and(|item| item.is_active))
            && entry.is_none_or(|item| {
                !super::retired_service_service::is_retired_category(
                    &item.service_category,
                    &item.slug,
                )
            })
    });
    Ok((services, catalog))
}

/// Source-tagged listing that also returns disabled services.
///
/// Backs the `/keys` management surface via `unified_key_service::list_keys`
/// and nothing else. A disabled service must stay listed there or the pause
/// becomes unreversible in the product: the row would vanish from the only
/// screen carrying an Enable control. Every row still carries `is_active`, so
/// the UI badges the disabled ones instead of presenting them as working.
///
/// Never use this for anything that resolves credentials or grants access — a
/// disabled service must stay invisible to the proxy and to every catalog an
/// agent can act from. Those callers use [`list_user_services_with_sources`].
pub async fn list_user_services_with_sources_including_disabled(
    db: &mongodb::Database,
    user_id: &str,
    memberships: &[crate::models::org_membership::OrgMembership],
) -> AppResult<Vec<UserServiceWithSource>> {
    list_user_services_with_sources_and_memberships(db, user_id, false, true, memberships).await
}

/// List services for an internal policy projection, retaining scope-denied
/// organization rows as `allowed = false` evidence. This must not back an API
/// response because those rows contain service metadata hidden by the normal
/// listing contract.
pub(crate) async fn list_user_services_with_sources_for_policy(
    db: &mongodb::Database,
    user_id: &str,
) -> AppResult<Vec<UserServiceWithSource>> {
    list_user_services_with_sources_impl(db, user_id, true, false).await
}

async fn list_user_services_with_sources_impl(
    db: &mongodb::Database,
    user_id: &str,
    include_scope_denied: bool,
    include_disabled: bool,
) -> AppResult<Vec<UserServiceWithSource>> {
    let memberships = org_service::list_memberships_for_member(db, user_id, false).await?;
    list_user_services_with_sources_and_memberships(
        db,
        user_id,
        include_scope_denied,
        include_disabled,
        &memberships,
    )
    .await
}

pub(crate) async fn list_user_services_with_sources_and_memberships(
    db: &mongodb::Database,
    user_id: &str,
    include_scope_denied: bool,
    include_disabled: bool,
    memberships: &[crate::models::org_membership::OrgMembership],
) -> AppResult<Vec<UserServiceWithSource>> {
    list_user_services_with_sources_selected(
        db,
        user_id,
        include_scope_denied,
        include_disabled,
        memberships,
        None,
    )
    .await
}

pub(crate) async fn list_user_services_with_sources_selected(
    db: &mongodb::Database,
    user_id: &str,
    include_scope_denied: bool,
    include_disabled: bool,
    memberships: &[crate::models::org_membership::OrgMembership],
    selected: Option<&[String]>,
) -> AppResult<Vec<UserServiceWithSource>> {
    list_user_services_with_sources_selected_in_group(
        db,
        user_id,
        include_scope_denied,
        include_disabled,
        memberships,
        ServiceSelection {
            ids: selected,
            catalog_service_id: None,
        },
    )
    .await
}

pub(crate) struct ServiceSelection<'a> {
    pub ids: Option<&'a [String]>,
    pub catalog_service_id: Option<&'a str>,
}

pub(crate) async fn list_user_services_with_sources_selected_in_group(
    db: &mongodb::Database,
    user_id: &str,
    include_scope_denied: bool,
    include_disabled: bool,
    memberships: &[crate::models::org_membership::OrgMembership],
    selection: ServiceSelection<'_>,
) -> AppResult<Vec<UserServiceWithSource>> {
    let mut services = scoped_service_candidates(
        db,
        user_id,
        include_scope_denied,
        include_disabled,
        memberships,
        selection,
    )
    .await?;
    retain_current_catalogs(db, &mut services).await?;
    Ok(services)
}

async fn retain_current_catalogs(
    db: &Database,
    services: &mut Vec<UserServiceWithSource>,
) -> AppResult<()> {
    let retired = retired_catalog_ids(db, services.iter().map(|row| &row.service)).await?;
    services.retain(|row| {
        row.service
            .catalog_service_id
            .as_ref()
            .is_none_or(|id| !retired.contains(id))
    });
    Ok(())
}

/// The personal tier has already been exhausted. Keep the inventory's
/// membership, role, visibility, ordering and catalog retirement rules.
pub(crate) async fn organization_catalog_candidates(
    db: &Database,
    memberships: &[crate::models::org_membership::OrgMembership],
    catalog: &str,
) -> AppResult<Vec<UserServiceWithSource>> {
    let mut rows =
        organization_candidates(db, false, false, memberships, None, Some(catalog)).await?;
    retain_current_catalogs(db, &mut rows).await?;
    Ok(rows)
}

async fn scoped_service_candidates(
    db: &mongodb::Database,
    user_id: &str,
    include_scope_denied: bool,
    include_disabled: bool,
    memberships: &[crate::models::org_membership::OrgMembership],
    selection: ServiceSelection<'_>,
) -> AppResult<Vec<UserServiceWithSource>> {
    let ServiceSelection {
        ids: selected,
        catalog_service_id,
    } = selection;
    let mut out: Vec<UserServiceWithSource> = list_user_services_selected(
        db,
        &[user_id],
        include_disabled,
        selected,
        catalog_service_id,
    )
    .await?
    .into_iter()
    .map(|s| UserServiceWithSource {
        service: s,
        source: CredentialSource::Personal,
    })
    .collect();

    out.extend(
        organization_candidates(
            db,
            include_scope_denied,
            include_disabled,
            memberships,
            selected,
            catalog_service_id,
        )
        .await?,
    );
    Ok(out)
}

async fn organization_candidates(
    db: &Database,
    include_scope_denied: bool,
    include_disabled: bool,
    memberships: &[crate::models::org_membership::OrgMembership],
    selected: Option<&[String]>,
    catalog_service_id: Option<&str>,
) -> AppResult<Vec<UserServiceWithSource>> {
    let mut out = Vec::new();
    // Bound the owner and role predicates even for unfiltered inventory reads.
    // A member has at most one membership per org (unique compound index).
    const ORG_BATCH_SIZE: usize = 100;
    for batch in memberships.chunks(ORG_BATCH_SIZE) {
        let owners: Vec<_> = batch.iter().map(|m| m.org_user_id.as_str()).collect();
        let services = list_user_services_selected(
            db,
            &owners,
            include_disabled,
            selected,
            catalog_service_id,
        )
        .await?;
        if services.is_empty() {
            continue;
        }

        // Preserve newest-first within each owner, then replay membership order.
        let mut by_owner = std::collections::HashMap::<_, Vec<_>>::new();
        for svc in services {
            by_owner.entry(svc.user_id.clone()).or_default().push(svc);
        }
        let matched: Vec<_> = batch
            .iter()
            .filter(|m| by_owner.contains_key(&m.org_user_id))
            .collect();
        let profiles = org_profiles(db, by_owner.keys().collect()).await?;
        let scopes =
            super::org_role_scope_service::effective_scopes_for_memberships(db, &matched).await?;
        for (m, effective_scope) in matched.into_iter().zip(scopes) {
            let profile = profiles.get(&m.org_user_id);
            let org_name = profile
                .and_then(|p| p.display_name.as_deref())
                .unwrap_or("Unnamed Org");
            let org_avatar_url = profile.and_then(|p| p.avatar_url.as_ref());
            let org_services = by_owner.remove(&m.org_user_id).unwrap_or_default();
            for svc in org_services {
                // The normal listing drops services outside the effective member
                // scope because its response contains endpoint, key, and auth
                // metadata. Internal policy projections retain them only so a
                // known denial is not misreported as absence.
                //
                // Role-based "can see but not proxy" (viewer) remains visible
                // with `allowed: false` because viewers are explicitly entitled
                // to see the listing of services their org has.
                let scope_allowed = crate::services::org_role_scope_service::scope_allows(
                    &effective_scope,
                    &svc.id,
                );
                if !scope_allowed && !include_scope_denied {
                    continue;
                }
                // Viewer can see but not proxy. Admin-only services are also
                // visible to members, but not executable by them.
                let allowed = scope_allowed && role_can_proxy_service(m.role, &svc);

                out.push(UserServiceWithSource {
                    service: svc,
                    source: CredentialSource::Org {
                        org_user_id: m.org_user_id.clone(),
                        org_name: org_name.to_owned(),
                        org_avatar_url: org_avatar_url.cloned(),
                        role: m.role,
                        allowed,
                    },
                });
            }
        }
    }
    Ok(out)
}

#[derive(serde::Deserialize)]
struct OrgProfile {
    #[serde(rename = "_id")]
    id: String,
    display_name: Option<String>,
    avatar_url: Option<String>,
}

async fn org_profiles(
    db: &Database,
    owners: Vec<&String>,
) -> AppResult<std::collections::HashMap<String, OrgProfile>> {
    let mut cursor = db
        .collection::<OrgProfile>(USERS)
        .find(doc! {"_id": {"$in": owners}})
        .projection(doc! {"display_name": 1, "avatar_url": 1})
        .await?;
    let mut profiles = std::collections::HashMap::new();
    while let Some(profile) = cursor.try_next().await? {
        profiles.insert(profile.id.clone(), profile);
    }
    Ok(profiles)
}

/// Look up a `UserService` by id alone, WITHOUT ownership filtering.
///
/// Used by the `?_nyxid_via=` proxy path, which needs to load the row
/// first and then separately check access via `resolve_owner_access`.
/// Returns `None` if no active row exists with this id.
pub async fn find_user_service_by_id(
    db: &mongodb::Database,
    service_id: &str,
) -> AppResult<Option<UserService>> {
    Ok(
        crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
            .find_one(doc! { "_id": service_id, "is_active": true })
            .await?,
    )
}

/// Get single user service by ID, verifying ownership.
pub async fn get_user_service(
    db: &mongodb::Database,
    user_id: &str,
    service_id: &str,
) -> AppResult<UserService> {
    crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
        .find_one(doc! { "_id": service_id, "user_id": user_id })
        .await?
        .ok_or_else(|| AppError::NotFound("User service not found".to_string()))
}

/// Find a user service by slug for a given user.
pub async fn find_by_slug(
    db: &mongodb::Database,
    user_id: &str,
    slug: &str,
) -> AppResult<Option<UserService>> {
    Ok(
        crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
            .find_one(doc! { "user_id": user_id, "slug": slug, "is_active": true })
            .await?,
    )
}

/// Resolve a user-service identifier by UUID or slug for a specific owner.
///
/// UUIDs are looked up first without an ownership filter so callers get a
/// clear forbidden error when the service exists but belongs to another owner.
/// Slugs are first resolved within the requested owner and then checked
/// globally to distinguish unknown slugs from cross-owner attempts.
pub async fn resolve_service_id(
    db: &mongodb::Database,
    owner_user_id: &str,
    slug_or_uuid: &str,
) -> AppResult<String> {
    let value = slug_or_uuid.trim();
    if value.is_empty() {
        return Err(AppError::ValidationError(
            "Service identifier must not be empty".to_string(),
        ));
    }

    let collection =
        crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME);
    if Uuid::parse_str(value).is_ok() {
        let service = collection
            .find_one(doc! { "_id": value, "is_active": true })
            .await?;
        return match service {
            Some(service) if service.user_id == owner_user_id => Ok(service.id),
            Some(_) => Err(AppError::Forbidden(format!(
                "service {value} not owned by approver"
            ))),
            None => Err(AppError::NotFound(format!("service {value} not found"))),
        };
    }

    if let Some(service) = collection
        .find_one(doc! { "user_id": owner_user_id, "slug": value, "is_active": true })
        .await?
    {
        return Ok(service.id);
    }

    if collection
        .find_one(doc! { "slug": value, "is_active": true })
        .await?
        .is_some()
    {
        return Err(AppError::Forbidden(format!(
            "service {value} not owned by approver"
        )));
    }

    Err(AppError::NotFound(format!("service {value} not found")))
}

fn active_catalog_filter(user_id: &str, catalog_service_id: &str) -> mongodb::bson::Document {
    doc! { "user_id": user_id, "catalog_service_id": catalog_service_id, "is_active": true }
}

pub(crate) async fn has_active_catalog_connection(
    db: &mongodb::Database,
    user_id: &str,
    catalog_service_id: &str,
) -> AppResult<bool> {
    Ok(
        crate::services::service_history::collection::<mongodb::bson::Document>(
            db,
            COLLECTION_NAME,
        )
        .find_one(active_catalog_filter(user_id, catalog_service_id))
        .projection(doc! { "_id": 1 })
        .await?
        .is_some(),
    )
}

/// Find a user service by catalog_service_id for a given user.
pub async fn find_by_catalog_service_id(
    db: &mongodb::Database,
    user_id: &str,
    catalog_service_id: &str,
) -> AppResult<Option<UserService>> {
    Ok(
        crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
            .find_one(active_catalog_filter(user_id, catalog_service_id))
            .await?,
    )
}

/// Translate a service allowlist into owner-bound endpoint and credential IDs
/// in one query. Disabled services remain valid inventory references.
#[derive(serde::Deserialize)]
struct InventoryReference {
    endpoint_id: String,
    api_key_id: Option<String>,
}

pub struct InventoryReferences {
    pub endpoint_ids: std::collections::HashSet<String>,
    pub api_key_ids: std::collections::HashSet<String>,
}

pub async fn inventory_references_for_services(
    db: &mongodb::Database,
    owner_id: &str,
    service_ids: &[String],
) -> AppResult<InventoryReferences> {
    let mut references = InventoryReferences {
        endpoint_ids: Default::default(),
        api_key_ids: Default::default(),
    };
    if service_ids.is_empty() {
        return Ok(references);
    }
    let rows: Vec<InventoryReference> = db
        .collection::<InventoryReference>(COLLECTION_NAME)
        .find(doc! { "user_id": owner_id, "_id": { "$in": service_ids } })
        .projection(doc! { "_id": 0, "endpoint_id": 1, "api_key_id": 1 })
        .await?
        .try_collect()
        .await?;
    for row in rows {
        references.endpoint_ids.insert(row.endpoint_id);
        if let Some(id) = row.api_key_id {
            references.api_key_ids.insert(id);
        }
    }
    Ok(references)
}

/// Return the IDs of every active `UserService` for `user_id` that
/// references the given endpoint. Used by org-scope checks: an
/// `OrgMembership.allowed_service_ids` is a set of `UserService` ids,
/// so to gate write access on a `UserEndpoint` we have to translate
/// the endpoint id back to the services it backs.
pub async fn user_service_ids_for_endpoint(
    db: &mongodb::Database,
    user_id: &str,
    endpoint_id: &str,
) -> AppResult<Vec<String>> {
    let services: Vec<UserService> =
        crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
            .find(doc! { "user_id": user_id, "endpoint_id": endpoint_id })
            .await?
            .try_collect()
            .await?;
    Ok(services.into_iter().map(|s| s.id).collect())
}

/// Return the IDs of every active `UserService` for `user_id` that
/// references the given external `UserApiKey`. See the endpoint helper
/// above for the rationale.
pub async fn user_service_ids_for_api_key(
    db: &mongodb::Database,
    user_id: &str,
    user_api_key_id: &str,
) -> AppResult<Vec<String>> {
    let services: Vec<UserService> =
        crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
            .find(doc! { "user_id": user_id, "api_key_id": user_api_key_id })
            .await?
            .try_collect()
            .await?;
    Ok(services.into_iter().map(|s| s.id).collect())
}

/// Return the IDs of every `UserService` (active or inactive) for
/// `user_id` that points at the given catalog `DownstreamService.id`.
/// Used by the approval scope check, which needs the `UserService.id`
/// space because that is what `OrgMembership.allowed_service_ids`
/// stores. Inactive services are included so a member who deactivated
/// their UserService cannot dodge an outstanding approval.
pub async fn user_service_ids_for_catalog(
    db: &mongodb::Database,
    user_id: &str,
    catalog_service_id: &str,
) -> AppResult<Vec<String>> {
    let services: Vec<UserService> =
        crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
            .find(doc! { "user_id": user_id, "catalog_service_id": catalog_service_id })
            .await?
            .try_collect()
            .await?;
    Ok(services.into_iter().map(|s| s.id).collect())
}

/// Create a new user service.
///
/// `user_id` is the *effective owner* of the new service (the actor when
/// creating personal services, the org user_id when creating org-owned
/// services). `actor_user_id` is the human/API key actually making the
/// request -- it's used for the node ownership check, because nodes are
/// owned by individual people and an admin should be able to route an
/// org service through their personal node without re-registering it.
#[allow(clippy::too_many_arguments)]
pub async fn create_user_service(
    db: &mongodb::Database,
    user_id: &str,
    actor_user_id: &str,
    slug: &str,
    endpoint_id: &str,
    api_key_id: Option<&str>,
    auth_method: &str,
    auth_key_name: &str,
    catalog_service_id: Option<&str>,
    node_id: Option<&str>,
    node_priority: i32,
    service_type: &str,
    ssh_auth_mode: SshAuthMode,
    source: Option<&str>,
    source_id: Option<&str>,
    source_app_id: Option<&str>,
    identity: &IdentityConfig,
    ws_frame_injections: Option<&[WsFrameInjection]>,
    admin_only: bool,
) -> AppResult<UserService> {
    create_user_service_with_id(
        db,
        user_id,
        actor_user_id,
        slug,
        endpoint_id,
        api_key_id,
        auth_method,
        auth_key_name,
        catalog_service_id,
        node_id,
        node_priority,
        service_type,
        ssh_auth_mode,
        source,
        source_id,
        source_app_id,
        identity,
        ws_frame_injections,
        admin_only,
        None,
        None,
    )
    .await
}

pub(super) struct HostedResources<'a> {
    pub link: &'a crate::models::connect_link::ConnectLink,
    pub endpoint: &'a crate::models::user_endpoint::UserEndpoint,
    pub key: Option<&'a crate::models::user_api_key::UserApiKey>,
}

/// Create a user service with an optional caller-reserved UUID.
#[allow(clippy::too_many_arguments)]
pub(super) async fn create_user_service_with_id(
    db: &mongodb::Database,
    user_id: &str,
    actor_user_id: &str,
    slug: &str,
    endpoint_id: &str,
    api_key_id: Option<&str>,
    auth_method: &str,
    auth_key_name: &str,
    catalog_service_id: Option<&str>,
    node_id: Option<&str>,
    node_priority: i32,
    service_type: &str,
    ssh_auth_mode: SshAuthMode,
    source: Option<&str>,
    source_id: Option<&str>,
    source_app_id: Option<&str>,
    identity: &IdentityConfig,
    ws_frame_injections: Option<&[WsFrameInjection]>,
    admin_only: bool,
    reserved_id: Option<&str>,
    hosted: Option<HostedResources<'_>>,
) -> AppResult<UserService> {
    validate_slug(slug)?;
    validate_auth_method(auth_method)?;
    super::ifttt_oauth_service::validate_key_route(
        db,
        api_key_id,
        auth_method,
        endpoint_id,
        None,
        node_id,
    )
    .await?;
    let identity = normalize_identity_config(identity)?;
    validate_ifttt_identity(
        auth_method,
        &identity.identity_propagation_mode,
        identity.forward_access_token,
        identity.inject_delegation_token,
    )?;
    if matches!(
        auth_method,
        nyxid_service_adapters::ifttt::AUTH_METHOD | nyxid_service_adapters::ifttt_mcp::AUTH_METHOD
    ) && ws_frame_injections.is_some_and(|rules| !rules.is_empty())
    {
        return Err(AppError::ValidationError(
            "IFTTT does not support WebSocket frame injection".into(),
        ));
    }
    let node_id = node_id.filter(|nid| !nid.is_empty());
    validate_ifttt_endpoint(db, auth_method, endpoint_id, None, node_id).await?;
    if let Some(rules) = ws_frame_injections {
        ws_frame_injector::validate_rules(rules)?;
    }

    if source.is_some() != source_id.is_some() {
        return Err(AppError::ValidationError(
            "source and source_id must be provided together".to_string(),
        ));
    }

    if auth_key_name.len() > 200 || auth_key_name.contains('\r') || auth_key_name.contains('\n') {
        return Err(AppError::ValidationError(
            "Invalid auth_key_name".to_string(),
        ));
    }

    if auth_method_requires_key_name(auth_method) && auth_key_name.trim().is_empty() {
        return Err(AppError::ValidationError(auth_key_name_required_message(
            auth_method,
        )));
    }

    // `body` auth credential injection happens inside the backend proxy's
    // `forward_request()`. Node-routed requests bypass that path, so body
    // injection would silently not happen. Reject up front.
    if auth_method == "body" && node_id.is_some() {
        return Err(AppError::ValidationError(
            "auth_method 'body' is not supported for node-routed services. \
             Credential body injection only works for direct (non-node) routing."
                .to_string(),
        ));
    }

    // `token_exchange` performs server-side token exchange against the
    // configured endpoint directly from the backend process. Node-routed
    // requests would have to relay the exchange through the node agent,
    // which is not implemented. Reject at bind time.
    if auth_method == "token_exchange" && node_id.is_some() {
        return Err(AppError::ValidationError(
            "auth_method 'token_exchange' is not supported for node-routed services. \
             The token exchange runs server-side and does not flow through nodes."
                .to_string(),
        ));
    }

    let platform_managed_catalog_service = api_key_id.is_none()
        && auth_method != "none"
        && catalog_service_id.is_some()
        && matches!(source, Some(AUTO_PROVISION_SOURCE | "platform_key"));
    if api_key_id.is_none() && auth_method != "none" && !platform_managed_catalog_service {
        return Err(AppError::ValidationError(
            "Services without an API key must use auth_method 'none'".to_string(),
        ));
    }

    if let Some(rows) = &hosted {
        if rows.link.user_id != user_id
            || rows.endpoint.user_id != user_id
            || rows.endpoint.id != endpoint_id
            || rows.key.map(|k| k.id.as_str()) != api_key_id
            || rows.key.is_some_and(|k| k.user_id != user_id)
            || node_id.is_some()
            || catalog_service_id.is_some()
        {
            return Err(AppError::ConnectLinkNotFound);
        }
    } else {
        // Verify endpoint exists and belongs to user
        let ep_count = crate::services::service_history::collection::<mongodb::bson::Document>(
            db,
            USER_ENDPOINTS,
        )
        .count_documents(doc! { "_id": endpoint_id, "user_id": user_id })
        .await?;
        if ep_count == 0 {
            return Err(AppError::NotFound(
                "Endpoint not found or does not belong to user".to_string(),
            ));
        }

        // Verify api_key exists and belongs to user (skip for no-auth services)
        if let Some(ak_id) = api_key_id {
            let ak_count = crate::services::service_history::collection::<mongodb::bson::Document>(
                db,
                USER_API_KEYS,
            )
            .count_documents(doc! { "_id": ak_id, "user_id": user_id })
            .await?;
            if ak_count == 0 {
                return Err(AppError::NotFound(
                    "API key not found or does not belong to user".to_string(),
                ));
            }
        }
    }
    // Check slug uniqueness for active services
    let existing = find_by_slug(db, user_id, slug).await?;
    if existing.is_some() {
        return Err(AppError::Conflict(format!(
            "You already have an active service with slug '{slug}'"
        )));
    }
    let existing_pool = db
        .collection::<mongodb::bson::Document>(crate::models::service_pool::COLLECTION_NAME)
        .find_one(doc! { "user_id": user_id, "slug": slug })
        .await?;
    if existing_pool.is_some() {
        return Err(AppError::ServicePoolSlugTaken(slug.to_string()));
    }

    let target = match node_id {
        Some(id) => Some(node_service::RouteNode::authorize(db, actor_user_id, id).await?),
        None => None,
    };

    let now = Utc::now();
    let service = UserService {
        deleted_at: None,
        created_by: None,
        last_change: None,
        id: reserved_id
            .map(str::to_string)
            .unwrap_or_else(|| Uuid::new_v4().to_string()),
        user_id: user_id.to_string(),
        slug: slug.to_string(),
        endpoint_id: endpoint_id.to_string(),
        api_key_id: api_key_id.map(|s| s.to_string()),
        credential_binding: (source == Some("platform_key")).then(|| "platform".to_string()),
        auth_method: auth_method.to_string(),
        auth_key_name: auth_key_name.to_string(),
        catalog_service_id: catalog_service_id.map(|s| s.to_string()),
        icon_url: None,
        node_id: node_id.map(|s| s.to_string()),
        node_priority,
        service_type: service_type.to_string(),
        ssh_auth_mode,
        admin_only,
        ssh_node_keys_stale: false,
        identity_propagation_mode: identity.identity_propagation_mode,
        identity_include_user_id: identity.identity_include_user_id,
        identity_include_email: identity.identity_include_email,
        identity_include_name: identity.identity_include_name,
        identity_jwt_audience: identity.identity_jwt_audience,
        forward_access_token: identity.forward_access_token,
        inject_delegation_token: identity.inject_delegation_token,
        delegation_token_scope: identity.delegation_token_scope,
        custom_user_agent: None,
        default_request_headers: None,
        ws_frame_injections: ws_frame_injections.unwrap_or_default().to_vec(),
        is_active: true,
        source: source.map(str::to_string),
        source_id: source_id.map(str::to_string),
        source_app_id: source_app_id.map(str::to_string),
        created_at: now,
        updated_at: now,
        state_version: 1,
        rotation_predecessor_id: None,
        credential_verification: None,
    };

    if let Some(rows) = hosted {
        let context = (db, &service, &rows);
        transaction::run_send(db, &context, |tx, &(db, service, rows)| {
            Box::pin(async move {
                super::connect_link_service::finish_custom_claim(db, tx, rows.link, &service.id)
                    .await?;
                service_history::collection::<crate::models::user_endpoint::UserEndpoint>(
                    db,
                    USER_ENDPOINTS,
                )
                .insert_one(rows.endpoint)
                .session(&mut *tx)
                .await?;
                if let Some(key) = rows.key {
                    service_history::collection::<crate::models::user_api_key::UserApiKey>(
                        db,
                        USER_API_KEYS,
                    )
                    .insert_one(key)
                    .session(&mut *tx)
                    .await?;
                }
                service_history::collection::<UserService>(db, COLLECTION_NAME)
                    .insert_one(service)
                    .session(&mut *tx)
                    .await?;
                Ok(())
            })
        })
        .await
        .map_err(map_transaction_error)?;
    } else if let (Some(target), Some(catalog)) = (target.as_ref(), catalog_service_id) {
        let context = (db, &service, catalog, target);
        transaction::run_send(db, &context, |tx, &(db, service, catalog, target)| {
            Box::pin(async move {
                service_history::collection::<UserService>(db, COLLECTION_NAME)
                    .insert_one(service)
                    .session(&mut *tx)
                    .await?;
                transaction_result(
                    node_service::sync_node_binding_for_user_service(
                        db,
                        tx,
                        &service.user_id,
                        Some(catalog),
                        None,
                        Some(target),
                    )
                    .await,
                )
            })
        })
        .await
        .map_err(map_transaction_error)?;
    } else {
        service_history::collection::<UserService>(db, COLLECTION_NAME)
            .insert_one(&service)
            .await?;
    }

    if !service.admin_only {
        crate::services::org_role_scope_service::add_service_to_configured_role_scope(
            db,
            user_id,
            OrgRole::Member,
            &service.id,
            actor_user_id,
        )
        .await?;
    }

    Ok(service)
}

/// Attach immutable developer-app provenance to a newly provisioned service.
pub async fn set_source_app_id(
    db: &mongodb::Database,
    user_id: &str,
    service_id: &str,
    source_app_id: &str,
    connect_link_id: &str,
) -> AppResult<()> {
    let result = crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
        .update_one(
            doc! {
                "_id": service_id,
                "user_id": user_id,
                "$or": [
                    {
                        "source": null,
                        "source_id": null,
                        "source_app_id": null,
                    },
                    {
                        "source": { "$exists": false },
                        "source_id": { "$exists": false },
                        "source_app_id": { "$exists": false },
                    },
                    {
                        "source": null,
                        "source_id": null,
                        "source_app_id": source_app_id,
                    },
                ],
            },
            doc! { "$set": {
                "source": "connect_link",
                "source_id": connect_link_id,
                "source_app_id": source_app_id,
                "updated_at": bson::DateTime::from_chrono(Utc::now()),
            }},
        )
        .await?;
    if result.matched_count != 1 {
        return Err(AppError::Internal(
            "Failed to attach connect-link developer app provenance to user service".to_string(),
        ));
    }
    Ok(())
}

/// Validate a `custom_user_agent` update value. Empty/whitespace-only clears
/// the override (`Ok(None)`); non-empty values must fit in 256 bytes and be
/// valid HTTP header values (visible ASCII + space/HTAB, no controls or
/// non-ASCII) so outbound requests succeed under `http` 1.6+.
pub(crate) fn validate_custom_user_agent_update(ua: &str) -> AppResult<Option<&str>> {
    let trimmed = ua.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 256 {
        return Err(AppError::ValidationError(
            "custom_user_agent must not exceed 256 characters".to_string(),
        ));
    }
    if reqwest::header::HeaderValue::from_str(trimmed).is_err() {
        return Err(AppError::ValidationError(
            "custom_user_agent must contain only visible ASCII characters (no control or non-ASCII characters)".to_string(),
        ));
    }
    Ok(Some(trimmed))
}

/// Update service config (auth method, node routing, identity propagation, etc.).
///
/// `user_id` is the *effective owner* of the service (caller for personal,
/// org user_id for org-owned). `actor_user_id` is the human/API key making
/// the request -- used for the node ownership check (see
/// `create_user_service` for rationale).
#[allow(clippy::too_many_arguments)]
pub async fn update_user_service(
    db: &mongodb::Database,
    user_id: &str,
    actor_user_id: &str,
    service_id: &str,
    auth_method: Option<&str>,
    auth_key_name: Option<&str>,
    node_id: Option<&str>,
    node_priority: Option<i32>,
    is_active: Option<bool>,
    identity: Option<&IdentityConfig>,
    custom_user_agent: Option<&str>,
    default_request_headers: Option<
        &Option<Vec<crate::models::default_request_header::DefaultRequestHeader>>,
    >,
    ws_frame_injections: Option<&[WsFrameInjection]>,
    admin_only: Option<bool>,
) -> AppResult<()> {
    update_user_service_with_keys(
        db,
        None,
        user_id,
        actor_user_id,
        service_id,
        auth_method,
        auth_key_name,
        node_id,
        node_priority,
        is_active,
        identity,
        custom_user_agent,
        default_request_headers,
        ws_frame_injections,
        admin_only,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn update_user_service_with_keys(
    db: &mongodb::Database,
    encryption_keys: Option<&crate::crypto::aes::EncryptionKeys>,
    user_id: &str,
    actor_user_id: &str,
    service_id: &str,
    auth_method: Option<&str>,
    auth_key_name: Option<&str>,
    node_id: Option<&str>,
    node_priority: Option<i32>,
    is_active: Option<bool>,
    identity: Option<&IdentityConfig>,
    custom_user_agent: Option<&str>,
    default_request_headers: Option<
        &Option<Vec<crate::models::default_request_header::DefaultRequestHeader>>,
    >,
    ws_frame_injections: Option<&[WsFrameInjection]>,
    admin_only: Option<bool>,
) -> AppResult<()> {
    let prepared = prepare_service_update(
        db,
        encryption_keys,
        user_id,
        actor_user_id,
        service_id,
        auth_method,
        auth_key_name,
        node_id,
        node_priority,
        is_active,
        identity,
        custom_user_agent,
        default_request_headers,
        ws_frame_injections,
        admin_only,
    )
    .await?;
    let header_intent = prepared
        .audit_default_header_names
        .as_deref()
        .map(|names| build_default_headers_audit_intent(actor_user_id, user_id, service_id, names))
        .transpose()?;
    let matched = if node_id.is_some() {
        prepared
            .commit_route_with_intents(db, header_intent.as_slice())
            .await?
    } else if let Some(intent) = header_intent.as_ref() {
        let context = (db, &prepared.filter, &prepared.update, intent);
        transaction::run_send(db, &context, |tx, &(db, filter, update, intent)| {
            Box::pin(async move {
                let result: AppResult<bool> = async {
                    let updated = service_history::collection::<UserService>(db, COLLECTION_NAME)
                        .update_one(filter.clone(), update.clone())
                        .session(&mut *tx)
                        .await?;
                    if updated.matched_count == 0 {
                        return Ok(false);
                    }
                    super::security_effect_service::enqueue_in_session(
                        db,
                        tx,
                        std::slice::from_ref(intent),
                    )
                    .await?;
                    Ok(true)
                }
                .await;
                transaction_result(result)
            })
        })
        .await
        .map_err(map_transaction_error)?
    } else {
        service_history::collection::<UserService>(db, COLLECTION_NAME)
            .update_one(prepared.filter, prepared.update)
            .await?
            .matched_count
            > 0
    };
    if !matched {
        if default_request_headers.is_some() {
            return Err(AppError::Conflict(
                "Default headers or owner changed; reload and retry".into(),
            ));
        }
        return Err(AppError::NotFound("User service not found".to_string()));
    }

    if admin_only == Some(false) {
        crate::services::org_role_scope_service::add_service_to_configured_role_scope(
            db,
            user_id,
            OrgRole::Member,
            service_id,
            actor_user_id,
        )
        .await?;
    }

    Ok(())
}

/// Build the durable metadata-only audit intent for per-user default header
/// mutations (NyxID#356). Preserves exact parity with the historical detached
/// row (`user_id = Some(actor_user_id)`, network/key actor fields `None`) and
/// bounds `header_names` with `required::identifier_list`.
pub(crate) fn build_default_headers_audit_intent(
    actor_user_id: &str,
    owner_user_id: &str,
    service_id: &str,
    names: &[String],
) -> AppResult<crate::models::security_effect_intent::SecurityEffectIntent> {
    let actor = crate::services::audit_service::AuditActor {
        user_id: actor_user_id.to_owned(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    };
    let mut data = crate::services::audit_service::required::identifier_list("header_names", names);
    data.insert("user_service_id".into(), serde_json::json!(service_id));
    data.insert("owner_user_id".into(), serde_json::json!(owner_user_id));
    crate::services::audit_service::required::intent_preserving_actor(
        &actor,
        "user_service_default_headers_updated",
        Some(serde_json::Value::Object(data)),
    )
}

pub(crate) struct PreparedServiceUpdate {
    pub(crate) filter: Document,
    pub(crate) update: Document,
    target: Option<node_service::RouteNode>,
    pub(crate) audit_default_header_names: Option<Vec<String>>,
}

impl PreparedServiceUpdate {
    async fn commit_route(&self, db: &Database) -> AppResult<bool> {
        self.commit_route_with_intents(db, &[]).await
    }

    async fn commit_route_with_intents(
        &self,
        db: &Database,
        intents: &[crate::models::security_effect_intent::SecurityEffectIntent],
    ) -> AppResult<bool> {
        let context = (db, self, intents);
        transaction::run_send(db, &context, |tx, &(db, edit, intents)| {
            Box::pin(async move {
                transaction_result(edit.apply_route_with_intents(db, tx, intents).await)
            })
        })
        .await
        .map_err(map_transaction_error)
    }

    async fn apply_route(&self, db: &Database, tx: &mut Transaction) -> AppResult<bool> {
        self.apply_route_with_intents(db, tx, &[]).await
    }

    async fn apply_route_with_intents(
        &self,
        db: &Database,
        tx: &mut Transaction,
        intents: &[crate::models::security_effect_intent::SecurityEffectIntent],
    ) -> AppResult<bool> {
        let before = service_history::collection::<UserService>(db, COLLECTION_NAME)
            .find_one_and_update(self.filter.clone(), self.update.clone())
            .return_document(ReturnDocument::Before)
            .session(&mut *tx)
            .await?;
        let Some(before) = before else {
            return Ok(false);
        };
        node_service::sync_node_binding_for_user_service(
            db,
            tx,
            &before.user_id,
            before.catalog_service_id.as_deref(),
            before.node_id.as_deref(),
            self.target.as_ref(),
        )
        .await?;
        super::security_effect_service::enqueue_in_session(db, tx, intents).await?;
        Ok(true)
    }
}

pub(crate) async fn set_service_route(
    db: &Database,
    owner: &str,
    id: &str,
    target: Option<node_service::RouteNode>,
) -> AppResult<()> {
    if target.is_none() {
        let current = get_user_service(db, owner, id).await?;
        validate_direct_route(db, &current).await?;
    }
    let edit = PreparedServiceUpdate {
        filter: doc! {"_id": id, "user_id": owner},
        update: versioned_service_update(doc! {"node_id":target.as_ref().map(|node| node.id())}),
        target,
        audit_default_header_names: None,
    };
    if !edit.commit_route(db).await? {
        return Err(AppError::NotFound("User service not found".into()));
    }
    Ok(())
}

async fn validate_direct_route(db: &Database, current: &UserService) -> AppResult<()> {
    if current.service_type == "ssh" {
        return Ok(());
    }
    let endpoint =
        super::user_endpoint_service::get_endpoint(db, &current.user_id, &current.endpoint_id)
            .await?;
    super::url_validation::validate_user_endpoint_url(&endpoint.url, false, "endpoint_url").await
}

fn versioned_service_update(mut fields: Document) -> Document {
    fields.insert("updated_at", bson::DateTime::now());
    doc! { "$set":fields, "$inc":{"state_version":1_i64} }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn prepare_service_update(
    db: &mongodb::Database,
    encryption_keys: Option<&crate::crypto::aes::EncryptionKeys>,
    user_id: &str,
    actor_user_id: &str,
    service_id: &str,
    auth_method: Option<&str>,
    auth_key_name: Option<&str>,
    node_id: Option<&str>,
    node_priority: Option<i32>,
    is_active: Option<bool>,
    identity: Option<&IdentityConfig>,
    custom_user_agent: Option<&str>,
    default_request_headers: Option<
        &Option<Vec<crate::models::default_request_header::DefaultRequestHeader>>,
    >,
    ws_frame_injections: Option<&[WsFrameInjection]>,
    admin_only: Option<bool>,
) -> AppResult<PreparedServiceUpdate> {
    let current = get_user_service(db, user_id, service_id).await?;
    super::ifttt_oauth_service::validate_key_route(
        db,
        current.api_key_id.as_deref(),
        auth_method.unwrap_or(&current.auth_method),
        &current.endpoint_id,
        None,
        node_id.or(current.node_id.as_deref()),
    )
    .await?;
    ensure_service_fields_editable(
        &current,
        &[
            ("auth_method", auth_method.is_some()),
            ("auth_key_name", auth_key_name.is_some()),
            ("node_id", node_id.is_some()),
            ("node_priority", node_priority.is_some()),
            ("identity propagation or delegation", identity.is_some()),
            ("ws_frame_injections", ws_frame_injections.is_some()),
        ],
    )?;
    if is_active == Some(true) && current.credential_binding.as_deref() == Some("platform") {
        let catalog_id = current
            .catalog_service_id
            .as_deref()
            .ok_or_else(|| AppError::NotFound("Service is no longer available".into()))?;
        let catalog = db
            .collection::<crate::models::downstream_service::DownstreamService>(
                crate::models::downstream_service::COLLECTION_NAME,
            )
            .find_one(doc! { "_id": catalog_id })
            .await?
            .ok_or_else(|| AppError::NotFound("Service is no longer available".into()))?;
        crate::services::platform_key_service::require(db, &catalog, user_id).await?;
    }
    validate_ifttt_identity(
        auth_method.unwrap_or(&current.auth_method),
        identity.map_or(current.identity_propagation_mode.as_str(), |cfg| {
            cfg.identity_propagation_mode.as_str()
        }),
        identity.map_or(current.forward_access_token, |cfg| cfg.forward_access_token),
        identity.map_or(current.inject_delegation_token, |cfg| {
            cfg.inject_delegation_token
        }),
    )?;
    if matches!(
        auth_method.unwrap_or(&current.auth_method),
        nyxid_service_adapters::ifttt::AUTH_METHOD | nyxid_service_adapters::ifttt_mcp::AUTH_METHOD
    ) && !ws_frame_injections
        .unwrap_or(&current.ws_frame_injections)
        .is_empty()
    {
        return Err(AppError::ValidationError(
            "IFTTT does not support WebSocket frame injection".into(),
        ));
    }
    let mut set_doc = Document::new();

    if let Some(am) = auth_method {
        validate_auth_method(am)?;
        if am != "none" && current.api_key_id.is_none() {
            return Err(AppError::BadRequest(
                "This service has no stored credential. Add one before changing auth_method."
                    .to_string(),
            ));
        }
        set_doc.insert("auth_method", am);
    }
    if let Some(akn) = auth_key_name {
        set_doc.insert("auth_key_name", akn);
    }
    let mut target = None;
    if let Some(nid) = node_id {
        if nid.is_empty() {
            validate_direct_route(db, &current).await?;
            // Empty string clears the node_id
            set_doc.insert("node_id", bson::Bson::Null);
        } else {
            // Actor-based check: see `create_user_service` for rationale.
            target = Some(node_service::RouteNode::authorize(db, actor_user_id, nid).await?);
            set_doc.insert("node_id", nid);
        }
    }

    // Cross-field validation for credential injection methods. We check the
    // effective post-update state: incoming values override current values.
    let effective_auth_method = auth_method.unwrap_or(&current.auth_method);
    validate_ifttt_endpoint(
        db,
        effective_auth_method,
        &current.endpoint_id,
        None,
        node_id.or(current.node_id.as_deref()),
    )
    .await?;
    if auth_method_requires_key_name(effective_auth_method) {
        let effective_auth_key_name = auth_key_name.unwrap_or(&current.auth_key_name);
        if effective_auth_key_name.trim().is_empty() {
            return Err(AppError::ValidationError(auth_key_name_required_message(
                effective_auth_method,
            )));
        }
    }

    if effective_auth_method == "body" {
        // Normalize legacy `current.node_id == Some("")` to `None`.
        // Matches the normalization in `validate_update_inputs` (fifteenth-
        // round Codex P1) and in the `PUT /keys` handler so the
        // body/token_exchange guards don't incorrectly treat a legacy
        // direct-routed service as node-routed (nineteenth-round Codex P2).
        let effective_node_id: Option<&str> = match node_id {
            Some("") => None,
            Some(nid) => Some(nid),
            None => current.node_id.as_deref().filter(|n| !n.is_empty()),
        };
        if effective_node_id.is_some() {
            return Err(AppError::ValidationError(
                "auth_method 'body' is not supported for node-routed services. \
                 Credential body injection only works for direct (non-node) routing."
                    .to_string(),
            ));
        }
    }

    // Same node-routing reject for token_exchange post-update.
    if effective_auth_method == "token_exchange" {
        // Normalize legacy `current.node_id == Some("")` to `None`.
        // Matches the normalization in `validate_update_inputs` (fifteenth-
        // round Codex P1) and in the `PUT /keys` handler so the
        // body/token_exchange guards don't incorrectly treat a legacy
        // direct-routed service as node-routed (nineteenth-round Codex P2).
        let effective_node_id: Option<&str> = match node_id {
            Some("") => None,
            Some(nid) => Some(nid),
            None => current.node_id.as_deref().filter(|n| !n.is_empty()),
        };
        if effective_node_id.is_some() {
            return Err(AppError::ValidationError(
                "auth_method 'token_exchange' is not supported for node-routed services. \
                 The token exchange runs server-side and does not flow through nodes."
                    .to_string(),
            ));
        }
    }
    if let Some(np) = node_priority {
        set_doc.insert("node_priority", np);
    }
    if let Some(active) = is_active {
        if active
            && current.credential_binding.as_deref() != Some("platform")
            && let Some(api_key_id) = current.api_key_id.as_deref()
            && crate::services::user_api_key_service::find_api_key(db, user_id, api_key_id)
                .await?
                .is_none()
        {
            return Err(AppError::BadRequest(
                "Cannot enable this service because its stored credential is missing. Reconnect or delete the service first."
                    .to_string(),
            ));
        }
        set_doc.insert("is_active", active);
    }
    if let Some(admin_only) = admin_only {
        set_doc.insert("admin_only", admin_only);
    }
    if let Some(id_config) = identity {
        let id_config = normalize_identity_config(id_config)?;
        set_doc.insert(
            "identity_propagation_mode",
            &id_config.identity_propagation_mode,
        );
        set_doc.insert(
            "identity_include_user_id",
            id_config.identity_include_user_id,
        );
        set_doc.insert("identity_include_email", id_config.identity_include_email);
        set_doc.insert("identity_include_name", id_config.identity_include_name);
        match &id_config.identity_jwt_audience {
            Some(aud) => {
                set_doc.insert("identity_jwt_audience", aud);
            }
            None => {
                set_doc.insert("identity_jwt_audience", bson::Bson::Null);
            }
        }
        set_doc.insert("forward_access_token", id_config.forward_access_token);
        set_doc.insert("inject_delegation_token", id_config.inject_delegation_token);
        set_doc.insert("delegation_token_scope", &id_config.delegation_token_scope);
    }
    if let Some(ua) = custom_user_agent {
        match validate_custom_user_agent_update(ua)? {
            None => {
                set_doc.insert("custom_user_agent", bson::Bson::Null);
            }
            Some(trimmed) => {
                set_doc.insert("custom_user_agent", trimmed);
            }
        }
    }

    // default_request_headers: None means "no change". Some(None) means
    // explicitly clear the field. Some(Some(list)) means replace with list.
    // Validation is delegated to the shared module so admin + user paths
    // enforce the same denylist / length caps. NyxID#356.
    let mut audit_default_header_names: Option<Vec<String>> = None;
    let mut header_source_filter = None;
    if let Some(drh) = default_request_headers {
        header_source_filter = Some(
            super::default_header_service::source_filter(
                db,
                COLLECTION_NAME,
                service_id,
                "user_id",
                user_id,
                current.default_request_headers.as_deref(),
            )
            .await?,
        );
        let prepared = super::default_header_service::prepare_update(
            encryption_keys,
            COLLECTION_NAME,
            service_id,
            user_id,
            drh.clone().unwrap_or_default(),
            current.default_request_headers.as_deref(),
        )
        .await?;
        audit_default_header_names = Some(
            prepared
                .as_deref()
                .unwrap_or_default()
                .iter()
                .map(|header| header.name.clone())
                .collect(),
        );
        set_doc.insert(
            "default_request_headers",
            bson::to_bson(&prepared)
                .map_err(|_| AppError::Internal("Header storage encoding failed".into()))?,
        );
    }

    if let Some(rules) = ws_frame_injections {
        ws_frame_injector::validate_rules(rules)?;
        set_doc.insert(
            "ws_frame_injections",
            bson::to_bson(rules)
                .map_err(|e| AppError::Internal(format!("BSON serialization error: {e}")))?,
        );
    }

    Ok(PreparedServiceUpdate {
        filter: header_source_filter
            .unwrap_or_else(|| doc! { "_id": service_id, "user_id": user_id }),
        update: versioned_service_update(set_doc),
        target,
        audit_default_header_names,
    })
}

pub fn validate_service_icon_url(raw_url: &str) -> AppResult<()> {
    if raw_url.len() > 2048 {
        return Err(AppError::ValidationError(
            "Icon URL must be at most 2048 characters".to_string(),
        ));
    }
    let parsed = url::Url::parse(raw_url).map_err(|_| {
        AppError::ValidationError("Icon URL must be a valid HTTP(S) URL".to_string())
    })?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return Err(AppError::ValidationError(
            "Icon URL must be an HTTP(S) URL without credentials or a fragment".to_string(),
        ));
    }
    Ok(())
}

/// Update display metadata without changing an auto-connected service's route.
pub async fn update_service_icon(
    db: &mongodb::Database,
    owner_id: &str,
    service_id: &str,
    raw_url: &str,
) -> AppResult<()> {
    let trimmed = raw_url.trim();
    let value = if trimmed.is_empty() {
        bson::Bson::Null
    } else {
        validate_service_icon_url(trimmed)?;
        bson::Bson::String(trimmed.to_string())
    };
    let result = crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
        .update_one(
            doc! { "_id": service_id, "user_id": owner_id },
            doc! {
                "$set": {
                    "icon_url": value,
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                },
                "$inc": { "state_version": 1_i64 },
            },
        )
        .await?;
    if result.matched_count == 0 {
        return Err(AppError::NotFound("User service not found".to_string()));
    }
    Ok(())
}

#[cfg(test)]
mod service_icon_url_tests {
    use super::validate_service_icon_url;

    #[test]
    fn accepts_http_images_and_rejects_unsafe_urls() {
        assert!(validate_service_icon_url("https://example.com/icon.svg?version=2").is_ok());
        assert!(validate_service_icon_url("http://localhost:5173/icon.png").is_ok());
        for url in [
            "data:image/svg+xml,<svg/>",
            "javascript:alert(1)",
            "https://user:secret@example.com/icon.svg",
            "https://example.com/icon.svg#private",
        ] {
            assert!(validate_service_icon_url(url).is_err(), "{url}");
        }
        assert!(
            validate_service_icon_url(&format!("https://example.com/{}", "x".repeat(2048)))
                .is_err()
        );
    }
}

/// Pre-validate the field combination a `PUT /keys` request intends to
/// apply to a `UserService`, without touching state. Runs every rule that
/// `update_user_service` would enforce later — auth_method string,
/// node-write permission for the actor, body/token_exchange cross-field
/// constraints, identity config shape, custom_user_agent length/control
/// chars, and default_request_headers denylist/length caps — so callers
/// can provision side-effecting records (e.g., a new `UserApiKey` via
/// `unified_key_service::ensure_user_api_key_for_update`) only after
/// validation passes. This prevents orphaned credentials when the request
/// eventually fails in the service layer (NyxID#419 follow-up raised by
/// the Codex review of the fix).
///
/// Mirrors the exact checks performed inside `update_user_service` for the
/// same `(current, incoming)` pair. Keep them in sync.
#[allow(clippy::too_many_arguments)]
pub async fn validate_update_inputs(
    db: &mongodb::Database,
    actor_user_id: &str,
    current: &UserService,
    auth_method: Option<&str>,
    auth_key_name: Option<&str>,
    node_id: Option<&str>,
    identity: Option<&IdentityConfig>,
    custom_user_agent: Option<&str>,
    default_request_headers: Option<
        &Option<Vec<crate::models::default_request_header::DefaultRequestHeader>>,
    >,
    credential: Option<&str>,
    new_endpoint_url: Option<&str>,
    new_openapi_spec_url: Option<&str>,
) -> AppResult<()> {
    ensure_user_managed_service(current)?;

    super::ifttt_oauth_service::validate_key_route(
        db,
        current.api_key_id.as_deref(),
        auth_method.unwrap_or(&current.auth_method),
        &current.endpoint_id,
        new_endpoint_url,
        node_id.or(current.node_id.as_deref()),
    )
    .await?;

    if let Some(am) = auth_method {
        validate_auth_method(am)?;
    }

    let effective_auth_method = auth_method.unwrap_or(&current.auth_method);
    if matches!(
        effective_auth_method,
        nyxid_service_adapters::ifttt::AUTH_METHOD | nyxid_service_adapters::ifttt_mcp::AUTH_METHOD
    ) {
        if effective_auth_method == nyxid_service_adapters::ifttt::AUTH_METHOD
            && let Some(key) = credential
        {
            nyxid_service_adapters::ifttt::validate_credential(key)
                .map_err(|error| AppError::ValidationError(error.to_string()))?;
        }
        validate_ifttt_endpoint(
            db,
            effective_auth_method,
            &current.endpoint_id,
            new_endpoint_url,
            node_id.or(current.node_id.as_deref()),
        )
        .await?;
        validate_ifttt_identity(
            effective_auth_method,
            identity.map_or(current.identity_propagation_mode.as_str(), |cfg| {
                cfg.identity_propagation_mode.as_str()
            }),
            identity.map_or(current.forward_access_token, |cfg| cfg.forward_access_token),
            identity.map_or(current.inject_delegation_token, |cfg| {
                cfg.inject_delegation_token
            }),
        )?;
    }
    let effective_auth_key_name = auth_key_name.unwrap_or(&current.auth_key_name);
    // Treat legacy `current.node_id == Some("")` as unset. Some rows
    // in the wild still carry the empty string instead of `None`; every
    // node-routing code path filters those out with `$ne: ""`. Without
    // this normalization, `ensure_node_writable_by_actor("")` below
    // would return `NodeNotFound` and block otherwise valid PUTs on
    // legacy direct-routed services (fifteenth-round Codex P1).
    let effective_node_id: Option<&str> = match node_id {
        Some("") => None,
        Some(nid) => Some(nid),
        None => current.node_id.as_deref().filter(|n| !n.is_empty()),
    };

    if auth_method_requires_key_name(effective_auth_method)
        && effective_auth_key_name.trim().is_empty()
    {
        return Err(AppError::ValidationError(auth_key_name_required_message(
            effective_auth_method,
        )));
    }

    if effective_auth_method == "body" && effective_node_id.is_some() {
        return Err(AppError::ValidationError(
            "auth_method 'body' is not supported for node-routed services. \
             Credential body injection only works for direct (non-node) routing."
                .to_string(),
        ));
    }

    if effective_auth_method == "token_exchange" {
        if effective_node_id.is_some() {
            return Err(AppError::ValidationError(
                "auth_method 'token_exchange' is not supported for node-routed services. \
                 The token exchange runs server-side and does not flow through nodes."
                    .to_string(),
            ));
        }

        // Match the prerequisites `create_key` enforces: the service must
        // be catalog-backed AND the catalog entry must declare a
        // `token_exchange_config`. A PUT that leaves the service in a
        // token_exchange state without those would 200 the update and
        // then fail every subsequent proxy call inside
        // `load_token_exchange_config_for_user_service`.
        let Some(ref cat_id) = current.catalog_service_id else {
            return Err(AppError::ValidationError(
                "auth_method 'token_exchange' requires a catalog-backed \
                 service. Create the service from its catalog entry \
                 instead of promoting a custom endpoint."
                    .to_string(),
            ));
        };
        let catalog_entry = db
            .collection::<crate::models::downstream_service::DownstreamService>(
                crate::models::downstream_service::COLLECTION_NAME,
            )
            .find_one(doc! { "_id": cat_id })
            .await?
            .ok_or_else(|| {
                AppError::ValidationError(
                    "Catalog service for token_exchange no longer exists".to_string(),
                )
            })?;

        if catalog_entry.token_exchange_config.is_none() {
            return Err(AppError::ValidationError(format!(
                "Catalog service '{}' is not configured for token_exchange. \
                 Contact an admin to add a `token_exchange_config` or pick \
                 a different auth_method.",
                catalog_entry.slug
            )));
        }

        // If the caller is supplying a credential in the same PUT, run
        // the same JSON-object shape check `create_key` performs via
        // `validate_catalog_credential`. An empty/omitted
        // credential is fine — it just means the caller isn't rotating
        // the existing stored value.
        if let Some(cred) = credential
            && !cred.is_empty()
        {
            crate::services::unified_key_service::validate_catalog_credential(
                &catalog_entry,
                cred,
            )?;
        }
    }

    // Identity config: run the same normalize+validate pipeline so we
    // reject bad scope / oversized audience / etc. before provisioning.
    if let Some(cfg) = identity {
        normalize_identity_config(cfg)?;
    }

    // Custom User-Agent: mirror the trim/length/header-value rules applied
    // inside `update_user_service`. Empty (post-trim) is a "clear" and
    // always valid; non-empty has caps.
    if let Some(ua) = custom_user_agent {
        validate_custom_user_agent_update(ua)?;
    }

    // default_request_headers: run the same reconcile + validate pipeline
    // against the currently-stored list. This catches denylisted names
    // and over-length values before provisioning a credential downstream
    // of a header-only update that would otherwise fail.
    if let Some(Some(list)) = default_request_headers {
        if list.iter().any(|h| {
            h.name
                .eq_ignore_ascii_case(super::apex_oauth_service::API_KEY_HEADER)
        }) && let Some(catalog_id) = &current.catalog_service_id
            && let Some(catalog) = db
                .collection::<crate::models::downstream_service::DownstreamService>(
                    crate::models::downstream_service::COLLECTION_NAME,
                )
                .find_one(doc! {"_id":catalog_id})
                .await?
            && let Some(provider_id) = &catalog.provider_config_id
            && super::apex_oauth_service::provider_is_managed(db, provider_id).await?
        {
            return Err(AppError::ValidationError(
                "The APEX application key is managed by the OAuth application".into(),
            ));
        }
        super::default_header_service::validate_edit(
            list.clone(),
            current.default_request_headers.as_deref(),
        )?;
    }

    // Node-local credentials cannot be rewritten or moved without promotion.
    // Endpoint-only edits are routing metadata, synchronized separately without
    // sending a credential. Preserve the auth/node guard for combined edits.
    let node_id_actually_changes = match node_id {
        None => false,
        Some(new_raw) => {
            let new_eff: Option<&str> = if new_raw.is_empty() {
                None
            } else {
                Some(new_raw)
            };
            let old_eff = current.node_id.as_deref().filter(|n| !n.is_empty());
            old_eff != new_eff
        }
    };
    let changes_injection_params = auth_method.is_some()
        || auth_key_name.is_some()
        || node_id_actually_changes
        || (new_endpoint_url.is_some() && node_id.is_some());
    let caller_is_promoting = credential.is_some_and(|c| !c.is_empty());
    if changes_injection_params
        && !caller_is_promoting
        && let Some(ref ak_id) = current.api_key_id
        && let Some(ak) =
            crate::services::user_api_key_service::find_api_key(db, &current.user_id, ak_id).await?
        && ak.credential_type == "node_managed"
    {
        return Err(AppError::BadRequest(
            "Cannot change auth_method/auth_key_name/node_id on a node-managed service without a new credential to promote it to a server-held record. To keep the secret on the node, change only endpoint_url via PUT /keys/{id}, or run nyxid node credentials set-url --service <slug> --url <URL> on the node; change injection settings locally on the node."
                .to_string(),
        ));
    }

    // Endpoint URL format: mirror `user_endpoint_service::validate_endpoint_url`.
    // Skipping would let a strict node push forward an unvalidated
    // `target_url` (e.g., `ftp://…`) to the node and only fail the
    // backend commit afterwards — leaving server and node out of sync
    // (tenth-round Codex review P2). Empty + SSH URLs are still allowed.
    if let Some(url) = new_endpoint_url
        && !url.is_empty()
        && !url.starts_with("ssh://")
    {
        crate::services::url_validation::validate_base_url(url)?;
    }

    // OpenAPI spec URL format: same rationale. Without this, a PUT
    // that rotates a credential AND sets a malformed
    // `openapi_spec_url` would commit the credential (and push to the
    // node) before `update_endpoint` rejects the spec URL
    // (twenty-sixth-round Codex P2). Empty string is a valid clear.
    if let Some(url) = new_openapi_spec_url
        && !url.trim().is_empty()
    {
        crate::services::url_validation::validate_optional_spec_url(url)?;
    }

    // Node-write permission check #1: caller is explicitly setting a
    // non-empty node_id. Matches the gated branch inside
    // `update_user_service`; empty-string (clear) and None (keep) skip.
    if let Some(nid) = node_id
        && !nid.is_empty()
    {
        node_service::ensure_node_writable_by_actor(db, actor_user_id, nid).await?;
    }

    // Reject `PUT /keys` that binds a node onto a provider-backed
    // service whose `UserApiKey` is shared with another active
    // service. `create_api_key_from_provider_token` deliberately
    // reuses one `UserApiKey` per `UserProviderToken` (see that
    // function's doc comment), so flipping it to `node_managed` on
    // node bind would clear the access token for every direct-routed
    // service still using it (twenty-eighth-round Codex P1). The user
    // must explicitly recreate the service via the catalog path
    // (which provisions a fresh unshared `UserApiKey`) to move one
    // instance of a provider-backed service onto a node without
    // breaking the others.
    let node_id_changing = match node_id {
        Some("") => current.node_id.as_deref().is_some_and(|n| !n.is_empty()), // clearing
        Some(nid) => current.node_id.as_deref() != Some(nid),
        None => false,
    };
    if node_id_changing
        && effective_node_id.is_some()
        && let Some(ref ak_id) = current.api_key_id
    {
        let ak =
            crate::services::user_api_key_service::get_api_key(db, &current.user_id, ak_id).await?;
        if ak.provider_config_id.is_some() {
            let sibling_count = db
                .collection::<mongodb::bson::Document>(COLLECTION_NAME)
                .count_documents(doc! {
                    "user_id": &current.user_id,
                    "api_key_id": ak_id,
                    "is_active": true,
                    "_id": { "$ne": &current.id },
                })
                .await?;
            if sibling_count > 0 {
                return Err(AppError::BadRequest(
                    "Cannot bind this service to a node: the underlying provider \
                     credential is shared with other services, and moving one onto \
                     a node would invalidate the others. Recreate this service \
                     from its catalog entry to get a dedicated credential, or \
                     unbind the shared provider token first."
                        .to_string(),
                ));
            }
        }
    }

    // Provider-backed node-routed credential guard. `create_key`
    // refuses `{node_id, provider_config_id, credential}` at creation
    // time; the PUT path must do the same *before* any key mutation so
    // a rejected request never leaves a rotated `UserApiKey` behind
    // (fourteenth-round Codex P1). Two provider-source checks cover
    // both "existing service has provider-linked key" and "upgrade
    // from auth_method=none on a provider-backed catalog entry":
    if credential.is_some_and(|c| !c.is_empty()) && effective_node_id.is_some() {
        // (a) An already-linked api_key carrying a provider_config_id.
        if let Some(ref ak_id) = current.api_key_id {
            let ak =
                crate::services::user_api_key_service::get_api_key(db, &current.user_id, ak_id)
                    .await?;
            if ak.provider_config_id.is_some() {
                return Err(AppError::BadRequest(
                    "Node-routed provider-backed services must be authorized on the node agent. \
                     Rotate the credential through the provider's OAuth/device-code/API-key flow, \
                     or clear `node_id` before storing a server-held credential."
                        .to_string(),
                ));
            }
        }
        // (b) First-time upgrade: no api_key yet, but the catalog entry
        //     is provider-backed.
        if current.api_key_id.is_none()
            && let Some(ref cat_id) = current.catalog_service_id
            && let Some(cat) = db
                .collection::<crate::models::downstream_service::DownstreamService>(
                    crate::models::downstream_service::COLLECTION_NAME,
                )
                .find_one(doc! { "_id": cat_id })
                .await?
            && cat.provider_config_id.is_some()
        {
            return Err(AppError::BadRequest(
                "Node-routed provider-backed services must be authorized on the node agent. \
                 Use the provider flow instead of sending a credential through this endpoint, \
                 or clear `node_id` first."
                    .to_string(),
            ));
        }
    }

    // Node-write permission check #2: caller may cause a credential
    // push to the effectively-bound node even when `node_id` itself
    // isn't in the body. The handler pushes on any of:
    //   (a) a new `credential` being stored server-side
    //   (b) a node-delivery-relevant field change (`auth_method`,
    //       `auth_key_name`, `endpoint_url`) on a service that already
    //       holds a server credential
    // In both cases the PUT ends up rewriting the node's local
    // credential config, so the actor must own the node regardless of
    // whether they touched `node_id`. Without this check, an org admin
    // with write access to the service but not the node could push
    // credentials into someone else's node config (tenth-round Codex
    // review P1). Skipped when `node_id` was already verified with the
    // same value above.
    let credential_supplied = credential.is_some_and(|c| !c.is_empty());
    let touches_node_delivery_field =
        auth_method.is_some() || auth_key_name.is_some() || new_endpoint_url.is_some();
    let may_push_to_node = credential_supplied || touches_node_delivery_field;
    if may_push_to_node
        && let Some(eff_node) = effective_node_id
        && node_id != Some(eff_node)
    {
        node_service::ensure_node_writable_by_actor(db, actor_user_id, eff_node).await?;
    }

    // Pre-commit check: when reassigning to a different node (or clearing
    // the binding), verify the actor can write to the *previous* node too.
    // The handler will later send `credential_remove` to that node; if we
    // discover the permission mismatch only after `update_user_service`
    // has persisted the new `node_id`, the PUT returns an error while the
    // routing change has already committed — the client sees a failure
    // and may retry, but the service is already moved
    // (twenty-ninth-round Codex P1). Doing the check here keeps the
    // commit/cleanup pair all-or-nothing from the caller's perspective.
    if let Some(new_nid_raw) = node_id {
        let new_effective: Option<&str> = if new_nid_raw.is_empty() {
            None
        } else {
            Some(new_nid_raw)
        };
        let old_effective: Option<&str> = current.node_id.as_deref().filter(|n| !n.is_empty());
        if let Some(old_nid) = old_effective
            && old_effective != new_effective
        {
            node_service::ensure_node_writable_by_actor(db, actor_user_id, old_nid).await?;
        }
    }

    Ok(())
}

/// Attach a newly-provisioned `UserApiKey` to an existing `UserService`.
///
/// Used by the PUT /keys upgrade path when a service that was created with
/// `auth_method: "none"` is switched to a credential-bearing method or
/// receives its first stored credential. This is the only writer that sets
/// `api_key_id` on an existing `UserService` row — `create_user_service`
/// already attaches the key at creation time. See `unified_key_service::
/// ensure_user_api_key_for_update` for the full upgrade protocol and
/// NyxID#419 for the bug this closes.
pub async fn link_api_key(
    db: &mongodb::Database,
    user_id: &str,
    service_id: &str,
    api_key_id: &str,
) -> AppResult<()> {
    let ak_count =
        crate::services::service_history::collection::<mongodb::bson::Document>(db, USER_API_KEYS)
            .count_documents(doc! { "_id": api_key_id, "user_id": user_id })
            .await?;
    if ak_count == 0 {
        return Err(AppError::NotFound(
            "API key not found or does not belong to user".to_string(),
        ));
    }

    // Compare-and-set on `api_key_id`. Two concurrent upgrade PUTs for
    // the same no-auth service both provision their own `UserApiKey`
    // and race here; without the `api_key_id: null` predicate the last
    // write wins and the earlier one is orphaned — a "leaked" credential
    // that still appears under external key management (twenty-ninth-
    // round Codex P2). We also accept a re-attach of the same
    // `api_key_id` so an idempotent retry of a single request doesn't
    // return Conflict.
    let current = crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
        .find_one(doc! { "_id": service_id, "user_id": user_id })
        .await?
        .ok_or_else(|| AppError::NotFound("User service not found".to_string()))?;
    let stale_api_key_id = match current.api_key_id.as_deref() {
        Some(current_id) if current_id != api_key_id => {
            let exists = crate::services::service_history::collection::<mongodb::bson::Document>(
                db,
                USER_API_KEYS,
            )
            .count_documents(doc! { "_id": current_id, "user_id": user_id })
            .await?
                > 0;
            (!exists).then_some(current_id.to_string())
        }
        _ => None,
    };
    let mut binding_options = vec![
        doc! { "api_key_id": null },
        doc! { "api_key_id": { "$exists": false } },
        doc! { "api_key_id": api_key_id },
    ];
    if let Some(stale_id) = stale_api_key_id {
        binding_options.push(doc! { "api_key_id": stale_id });
    }

    let result = crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
        .update_one(
            doc! {
                "_id": service_id,
                "user_id": user_id,
                "$or": binding_options,
            },
            doc! {
                "$set": {
                    "api_key_id": api_key_id,
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                }
            },
        )
        .await?;

    if result.matched_count == 0 {
        // Distinguish "service missing" from "service already bound to a
        // different api_key" so the caller can reclaim the orphan
        // credential it just provisioned.
        let existing =
            crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
                .find_one(doc! { "_id": service_id, "user_id": user_id })
                .await?;
        return match existing {
            None => Err(AppError::NotFound("User service not found".to_string())),
            Some(_) => Err(AppError::Conflict(
                "User service already has an API key bound (concurrent upgrade); \
                 the duplicate credential has been discarded. Retry the PUT to \
                 see the current state."
                    .to_string(),
            )),
        };
    }

    Ok(())
}

/// Re-point an existing `UserService` (looked up by `slug`) at a
/// different API key, scoped to the owner. Unlike `link_api_key` (which
/// only binds when `api_key_id` is currently null), this deliberately
/// *replaces* an existing binding — the use case is switching a Google
/// Cloud service off a (failed) user-OAuth credential and onto a
/// service-account credential. It also forces `auth_method: "bearer"`,
/// since the minted GCP access token is injected as `Authorization:
/// Bearer`.
///
/// The new key is validated to belong to `user_id` so a rebind can't
/// point a service at someone else's credential.
pub async fn rebind_user_service_api_key(
    db: &mongodb::Database,
    user_id: &str,
    slug: &str,
    api_key_id: &str,
) -> AppResult<()> {
    let ak_count =
        crate::services::service_history::collection::<mongodb::bson::Document>(db, USER_API_KEYS)
            .count_documents(doc! { "_id": api_key_id, "user_id": user_id, "status": "active" })
            .await?;
    if ak_count == 0 {
        return Err(AppError::NotFound(
            "API key not found, inactive, or does not belong to user".to_string(),
        ));
    }

    let result = crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
        .update_one(
            doc! { "user_id": user_id, "slug": slug, "is_active": true },
            doc! { "$set": {
                "api_key_id": api_key_id,
                "auth_method": "bearer",
                "updated_at": bson::DateTime::from_chrono(Utc::now()),
            }},
        )
        .await?;

    if result.matched_count == 0 {
        return Err(AppError::NotFound(format!(
            "Service '{slug}' not found for this user"
        )));
    }

    Ok(())
}

pub(crate) fn ssh_node_keys_stale_after_transition(
    current_stale: bool,
    from: SshAuthMode,
    to: SshAuthMode,
) -> bool {
    current_stale || (from == SshAuthMode::NodeKey && to != SshAuthMode::NodeKey)
}

/// Update only the SSH auth mode on a user service. All v1 transitions are
/// accepted; switching away from NodeKey marks node-side keys stale so
/// `nyxid node ssh-credentials prune --stale` can clean orphaned entries.
pub async fn update_ssh_auth_mode(
    db: &mongodb::Database,
    user_id: &str,
    actor_user_id: &str,
    service_id: &str,
    mode: SshAuthMode,
) -> AppResult<UserService> {
    let current = get_user_service(db, user_id, service_id).await?;
    ensure_user_managed_service(&current)?;
    if current.service_type != "ssh" {
        return Err(AppError::ValidationError(
            "SSH auth mode can only be changed for SSH services".to_string(),
        ));
    }

    validate_ssh_auth_mode_transition(db, &current, mode).await?;

    let from = current.ssh_auth_mode;
    let ssh_node_keys_stale =
        ssh_node_keys_stale_after_transition(current.ssh_node_keys_stale, from, mode);
    let now = Utc::now();

    crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
        .update_one(
            doc! { "_id": service_id, "user_id": user_id },
            doc! {
                "$set": {
                    "ssh_auth_mode": mode.as_str(),
                    "ssh_node_keys_stale": ssh_node_keys_stale,
                    "updated_at": bson::DateTime::from_chrono(now),
                }
            },
        )
        .await?;

    if from != mode {
        audit_service::log_async(
            db.clone(),
            Some(actor_user_id.to_string()),
            "service.ssh_auth_mode_changed".to_string(),
            Some(serde_json::json!({
                "service_id": service_id,
                "owner_user_id": user_id,
                "from": from.as_str(),
                "to": mode.as_str(),
                "actor": actor_user_id,
            })),
            None,
            None,
            None,
            None,
        );
    }

    get_user_service(db, user_id, service_id).await
}

async fn validate_ssh_auth_mode_transition(
    db: &mongodb::Database,
    current: &UserService,
    mode: SshAuthMode,
) -> AppResult<()> {
    if mode == SshAuthMode::ProxyOnly {
        return Ok(());
    }

    let Some(ref catalog_service_id) = current.catalog_service_id else {
        return Err(AppError::ValidationError(
            "SSH auth mode cert or node_key requires a catalog-backed SSH service".to_string(),
        ));
    };
    let catalog = db
        .collection::<crate::models::downstream_service::DownstreamService>(
            crate::models::downstream_service::COLLECTION_NAME,
        )
        .find_one(doc! { "_id": catalog_service_id })
        .await?
        .ok_or_else(|| {
            AppError::ValidationError(
                "Catalog service for SSH auth mode no longer exists".to_string(),
            )
        })?;
    let ssh_config = catalog.ssh_config.as_ref().ok_or_else(|| {
        AppError::ValidationError(
            "Catalog service for SSH auth mode is missing ssh_config".to_string(),
        )
    })?;

    crate::services::ssh_service::validate_ssh_auth_mode_settings(
        mode,
        ssh_config.certificate_ttl_minutes,
        &ssh_config.allowed_principals,
    )
}

/// Deactivate a connection and remove its unshared catalog binding.
pub async fn deactivate_user_service(
    db: &Database,
    user_id: &str,
    actor_user_id: &str,
    service_id: &str,
) -> AppResult<()> {
    deactivate_user_services(db, user_id, actor_user_id, &[service_id.to_owned()]).await
}

pub(super) async fn prepare_service_deactivation(
    db: &Database,
    user_id: &str,
    actor_user_id: &str,
    service_id: &str,
) -> AppResult<PreparedServiceUpdate> {
    prepare_service_update(
        db,
        None,
        user_id,
        actor_user_id,
        service_id,
        None,
        None,
        None,
        None,
        Some(false),
        None,
        None,
        None,
        None,
        None,
    )
    .await
}

impl PreparedServiceUpdate {
    pub(super) fn require_api_key(&mut self, id: &str) {
        self.filter.insert("api_key_id", id);
    }

    pub(super) async fn deactivate_in_transaction(
        &self,
        db: &Database,
        tx: &mut Transaction,
    ) -> AppResult<()> {
        if !self.apply_route(db, tx).await? {
            return Err(AppError::NotFound("User service not found".into()));
        }
        Ok(())
    }
}

pub(super) async fn deactivate_user_services(
    db: &Database,
    user_id: &str,
    actor_user_id: &str,
    service_ids: &[String],
) -> AppResult<()> {
    if service_ids.is_empty() {
        return Ok(());
    }
    let mut edits = Vec::with_capacity(service_ids.len());
    for id in service_ids {
        edits.push(prepare_service_deactivation(db, user_id, actor_user_id, id).await?);
    }
    transaction::run_send(db, &(db, edits), |tx, (db, edits)| {
        Box::pin(async move {
            for edit in edits {
                transaction_result(edit.deactivate_in_transaction(db, tx).await)?;
            }
            Ok(())
        })
    })
    .await
    .map_err(map_transaction_error)?;
    for id in service_ids {
        cleanup_deactivated_service(db, user_id, id).await?;
    }
    Ok(())
}

pub(super) async fn cleanup_deactivated_service(
    db: &Database,
    user_id: &str,
    service_id: &str,
) -> AppResult<()> {
    // Cascade-clean any agent service bindings that referenced this
    // service. Without this, the Agent Key detail page keeps showing
    // bindings pointing at a now-inactive service (issue #324).
    agent_binding_service::cleanup_bindings_for_user_service(db, user_id, service_id).await?;
    crate::services::org_role_scope_service::remove_service_from_all_scopes(
        db, user_id, service_id,
    )
    .await?;

    Ok(())
}

/// Migrate stale `UserService.auth_method = "none"` snapshots taken from
/// provider-delegated catalog entries (Anthropic, OpenAI, Gemini, ...)
/// before the provisioning path derived the effective injection config
/// from the SPR.
///
/// Background: `DownstreamService` rows for those services intentionally
/// store `auth_method = "none"` on the catalog row and carry the real
/// injection config on the `ServiceProviderRequirement`. Earlier versions
/// of `unified_key_service::create_key` copied the raw
/// `svc.auth_method` / `svc.auth_key_name` onto the UserService, so the
/// proxy (which reads `auth_method` straight off the UserService) never
/// injected the caller's credential and upstream returned
/// `"x-api-key header is required"`.
///
/// Scope:
/// - Match by `catalog_service_id` (so we never touch custom-endpoint
///   UserServices that carry no catalog link).
/// - Require `auth_method = "none"` AND `auth_key_name = ""` so an
///   admin's deliberate `"none"` customization with a named key is left
///   alone.
/// - Require `api_key_id` to be set -- auto-provisioned no-auth rows
///   (which have no api_key_id) are handled separately by
///   `reconcile_stale_auto_provisions` and must not be mutated here.
///
/// Idempotent: once the snapshot matches the SPR, `auth_method` is no
/// longer `"none"` and the filter no longer matches the row.
pub async fn backfill_stale_catalog_auth_snapshots(db: &mongodb::Database) -> AppResult<()> {
    use crate::models::downstream_service::{
        COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
    };
    use crate::models::service_provider_requirement::{
        COLLECTION_NAME as SPR_COLLECTION, ServiceProviderRequirement,
    };

    let stale_catalog_services: Vec<DownstreamService> = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find(doc! { "auth_method": "none", "is_active": true })
        .await?
        .try_collect()
        .await?;

    let mut updated: u64 = 0;
    for svc in stale_catalog_services {
        let Some(spr) = db
            .collection::<ServiceProviderRequirement>(SPR_COLLECTION)
            .find_one(doc! { "service_id": &svc.id })
            .await?
        else {
            continue;
        };

        let injection_key = spr
            .injection_key
            .clone()
            .unwrap_or_else(|| "Authorization".to_string());

        let result =
            crate::services::service_history::collection::<UserService>(db, COLLECTION_NAME)
                .update_many(
                    doc! {
                        "catalog_service_id": &svc.id,
                        "auth_method": "none",
                        "auth_key_name": "",
                        "api_key_id": { "$ne": null },
                    },
                    doc! {
                        "$set": {
                            "auth_method": &spr.injection_method,
                            "auth_key_name": &injection_key,
                            "updated_at": bson::DateTime::from_chrono(Utc::now()),
                        }
                    },
                )
                .await?;

        if result.modified_count > 0 {
            tracing::info!(
                catalog_slug = %svc.slug,
                injection_method = %spr.injection_method,
                injection_key = %injection_key,
                matched = result.matched_count,
                modified = result.modified_count,
                "Migrated stale UserService auth_method snapshots"
            );
            updated += result.modified_count;
        }
    }

    if updated > 0 {
        tracing::info!(
            count = updated,
            "UserService auth_method snapshot migration complete"
        );
    }

    Ok(())
}

/// Remove the org-owned automatic rows that could be created by the pre-0.26.1
/// public-platform provisioning bug. Public platform keys are personal
/// auto-connections; restricted audience rows remain eligible for org owners.
///
/// This sweep is deliberately idempotent and only matches the automatic source
/// marker plus an org owner and a public platform catalog row. It does not touch
/// personal rows, explicit org platform bindings, or restricted-audience rows.
/// Endpoint and (defensive) credential cleanup is limited to resources no longer
/// referenced by any remaining user service (or agent credential binding).
/// Each service and its orphan resources are removed in one journaled transaction.
/// API-key allowlists and agent bindings follow the existing stale-row cleanup
/// behavior and are left intact.
pub async fn cleanup_public_org_auto_provisions(db: &mongodb::Database) -> AppResult<()> {
    let org_user_ids = db
        .collection::<Document>(USERS)
        .distinct("_id", doc! { "user_type": "org" })
        .await?;
    if org_user_ids.is_empty() {
        return Ok(());
    }

    let public_catalog_ids = db
        .collection::<Document>(DOWNSTREAM_SERVICES)
        .distinct("_id", doc! { "platform_key.audience": "public" })
        .await?;
    if public_catalog_ids.is_empty() {
        return Ok(());
    }

    let wrong_rows: Vec<UserService> = db
        .collection::<UserService>(COLLECTION_NAME)
        .find(doc! {
            "source": AUTO_PROVISION_SOURCE,
            "user_id": { "$in": &org_user_ids },
            "catalog_service_id": { "$in": &public_catalog_ids },
        })
        .await?
        .try_collect()
        .await?;
    if wrong_rows.is_empty() {
        return Ok(());
    }

    let (mut deleted_services, mut deleted_endpoints, mut deleted_credentials) = (0, 0, 0);
    for candidate in wrong_rows {
        let result = crate::services::service_history::context::scope(
            crate::services::service_history::context::system("public_org_auto_provision_cleanup"),
            crate::services::service_history::transaction::run(db, async |session| {
                let rows = crate::services::service_history::collection::<UserService>(
                    db,
                    COLLECTION_NAME,
                );
                // Re-read the current references inside the same snapshot as cleanup.
                let Some(row) = rows
                    .find_one(doc! {
                        "_id": &candidate.id,
                        "user_id": &candidate.user_id,
                        "source": AUTO_PROVISION_SOURCE,
                        "catalog_service_id": &candidate.catalog_service_id,
                    })
                    .session(&mut *session)
                    .await?
                else {
                    return Ok((0, 0, 0));
                };
                let owner_is_org = db
                    .collection::<Document>(USERS)
                    .find_one(doc! { "_id": &row.user_id, "user_type": "org" })
                    .session(&mut *session)
                    .await?
                    .is_some();
                let catalog_is_public = db
                    .collection::<Document>(DOWNSTREAM_SERVICES)
                    .find_one(
                        doc! { "_id": &row.catalog_service_id, "platform_key.audience": "public" },
                    )
                    .session(&mut *session)
                    .await?
                    .is_some();
                if !owner_is_org || !catalog_is_public {
                    return Ok((0, 0, 0));
                }

                let (mut endpoints, mut credentials) = (0, 0);
                // Automatic rows normally have no key; preserve any shared legacy key.
                if let Some(key_id) = &row.api_key_id {
                    let service_reference = rows
                        .find_one(doc! { "_id": { "$ne": &row.id }, "api_key_id": key_id })
                        .session(&mut *session)
                        .await?
                        .is_some();
                    let binding_reference = db
                        .collection::<Document>(
                            crate::models::agent_service_binding::COLLECTION_NAME,
                        )
                        .find_one(doc! { "user_api_key_id": key_id })
                        .session(&mut *session)
                        .await?
                        .is_some();
                    if !service_reference && !binding_reference {
                        credentials = crate::services::service_history::collection::<Document>(
                            db,
                            USER_API_KEYS,
                        )
                        .delete_one(doc! { "_id": key_id, "user_id": &row.user_id })
                        .session(&mut *session)
                        .await?
                        .deleted_count;
                    }
                }
                let endpoint_referenced = rows
                    .find_one(doc! { "_id": { "$ne": &row.id }, "endpoint_id": &row.endpoint_id })
                    .session(&mut *session)
                    .await?
                    .is_some();
                if !endpoint_referenced {
                    endpoints = crate::services::service_history::collection::<Document>(
                        db,
                        USER_ENDPOINTS,
                    )
                    .delete_one(doc! { "_id": &row.endpoint_id, "user_id": &row.user_id })
                    .session(&mut *session)
                    .await?
                    .deleted_count;
                }
                let services = rows
                    .delete_one(doc! { "_id": &row.id })
                    .session(&mut *session)
                    .await?
                    .deleted_count;
                Ok((services, endpoints, credentials))
            }),
        )
        .await;
        match result {
            Ok((services, endpoints, credentials)) => {
                deleted_services += services;
                deleted_endpoints += endpoints;
                deleted_credentials += credentials;
            }
            Err(error) => {
                tracing::warn!(
                    deleted_services,
                    deleted_endpoints,
                    deleted_credentials,
                    "Public platform org cleanup stopped after partial progress"
                );
                return Err(error.into());
            }
        }
    }

    tracing::info!(
        deleted_services,
        deleted_endpoints,
        deleted_credentials,
        "Removed stale public platform org auto-provisions"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::downstream_service::{
        COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService, PlatformKeyAudience,
        PlatformKeyConfig, SshServiceConfig,
    };
    use crate::models::user::{User, UserType};
    use crate::models::user_endpoint::UserEndpoint;
    use crate::models::ws_frame_injection::{
        WsFrameDirection, WsFrameInjection, WsFrameKind, WsFrameTrigger,
    };
    use crate::test_utils::{
        connect_test_database, test_user, test_user_endpoint, test_user_service,
    };
    use mongodb::bson::doc;

    #[tokio::test]
    async fn ordinary_header_preflight_keeps_dangling_provider_compatibility_and_managed_guards() {
        let db =
            crate::test_utils::connect_transaction_test_database("headers_dangling_provider").await;
        let owner = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.provider_config_id = Some(provider_id.clone());
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();
        let mut current = test_user_service(
            "fixture-service",
            &owner,
            "fixture",
            "fixture-endpoint",
            Some(&catalog.id),
            None,
        );
        let headers = Some(vec![
            crate::models::default_request_header::DefaultRequestHeader {
                name: "x-apex-apikey".into(),
                value: "ordinary fixture header".to_owned().into(),
                overridable: false,
                sensitive: false,
            },
        ]);
        validate_update_inputs(
            &db,
            &owner,
            &current,
            None,
            None,
            None,
            None,
            None,
            Some(&headers),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let denied = Some(vec![
            crate::models::default_request_header::DefaultRequestHeader {
                name: "Authorization".into(),
                value: "denied".to_owned().into(),
                overridable: false,
                sensitive: false,
            },
        ]);
        assert!(matches!(
            validate_update_inputs(
                &db,
                &owner,
                &current,
                None,
                None,
                None,
                None,
                None,
                Some(&denied),
                None,
                None,
                None
            )
            .await,
            Err(AppError::ValidationError(_))
        ));
        let provider: crate::models::provider_config::ProviderConfig = bson::from_document(doc! {
            "_id":&provider_id,"slug":"fixture","name":"Fixture","provider_type":"oauth2",
            "credential_mode":"admin","is_active":true,"created_by":&owner,
            "apex_profile":{"environment":"sandbox","resources":[]},
            "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
        })
        .unwrap();
        db.collection::<crate::models::provider_config::ProviderConfig>(
            crate::models::provider_config::COLLECTION_NAME,
        )
        .insert_one(&provider)
        .await
        .unwrap();
        assert!(
            matches!(validate_update_inputs(&db, &owner, &current, None, None, None, None, None, Some(&headers), None, None, None).await,
            Err(AppError::ValidationError(message)) if message.contains("APEX application key"))
        );
        db.collection::<Document>(crate::models::provider_config::COLLECTION_NAME)
            .delete_one(doc! {"_id":&provider_id})
            .await
            .unwrap();
        let key: crate::models::user_api_key::UserApiKey = bson::from_document(doc! {
            "_id":"fixture-key","user_id":&owner,"label":"Fixture","credential_type":"oauth2","status":"active",
            "provider_config_id":&provider_id,"credential_epoch":1_i64,
            "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now(),
            "oauth_app_observation":{"source":"platform","credential_epoch":1_i64,"observed_at":bson::DateTime::now(),
                "issuing_app":{"configuration_revision":1_i64,"catalog_service_id":&catalog.id,
                    "provider_config_id":&provider_id,"client_fingerprint":"fixture","environment":"sandbox"}}
        }).unwrap();
        current.api_key_id = Some(key.id.clone());
        let admission = super::super::apex_oauth_service::resource_binding(
            &db,
            None,
            &key,
            &current,
            &catalog,
            &catalog.base_url,
        )
        .await;
        assert!(
            matches!(admission, Err(AppError::CredentialUnavailable(message)) if message.contains("reconnect this connection"))
        );
        crate::test_utils::drop_test_database(&db).await;
    }

    fn sample_identity_config() -> IdentityConfig {
        IdentityConfig {
            identity_propagation_mode: "headers".to_string(),
            identity_include_user_id: true,
            identity_include_email: true,
            identity_include_name: false,
            identity_jwt_audience: None,
            forward_access_token: false,
            inject_delegation_token: true,
            delegation_token_scope: "llm:proxy".to_string(),
        }
    }

    #[tokio::test]
    async fn proxy_destination_node_clear_validates_saved_endpoint() {
        let db = connect_test_database("proxy_destination_node_clear")
            .await
            .unwrap();
        let owner = uuid::Uuid::new_v4().to_string();
        let endpoint = test_user_endpoint("ep", &owner, "node", "http://192.168.1.1", None, None);
        db.collection::<UserEndpoint>(crate::models::user_endpoint::COLLECTION_NAME)
            .insert_one(endpoint)
            .await
            .unwrap();
        let service = test_user_service("svc", &owner, "test-node", "ep", None, Some("node"));
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(service)
            .await
            .unwrap();
        let result = update_user_service(
            &db,
            &owner,
            &owner,
            "svc",
            None,
            None,
            Some(""),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await;
        assert!(matches!(result, Err(AppError::ValidationError(_))));
        assert_eq!(
            get_user_service(&db, &owner, "svc")
                .await
                .unwrap()
                .node_id
                .as_deref(),
            Some("node")
        );
    }

    #[tokio::test]
    async fn update_user_service_round_trips_admin_only_policy() {
        let Some(db) = connect_test_database("user_service_admin_only_update").await else {
            eprintln!("skipping user service admin-only update test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(test_user_service(
                &service_id,
                &user_id,
                "org-service",
                "endpoint-id",
                None,
                None,
            ))
            .await
            .expect("insert user service");
        crate::services::org_role_scope_service::set_scope(
            &db,
            &user_id,
            OrgRole::Member,
            Some(Vec::new()),
            &user_id,
        )
        .await
        .expect("set restricted member role scope");

        for expected in [true, false] {
            update_user_service(
                &db,
                &user_id,
                &user_id,
                &service_id,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(expected),
            )
            .await
            .expect("update admin-only policy");

            let stored = get_user_service(&db, &user_id, &service_id)
                .await
                .expect("reload updated service");
            assert_eq!(stored.admin_only, expected);
        }

        let member_scope =
            crate::services::org_role_scope_service::get_scope(&db, &user_id, OrgRole::Member)
                .await
                .expect("get member role scope")
                .expect("stored member role scope");
        assert_eq!(member_scope.allowed_service_ids, Some(vec![service_id]));
    }

    #[tokio::test]
    async fn update_user_service_rejects_auto_connected_service() {
        let Some(db) = connect_test_database("user_service_auto_managed_update").await else {
            eprintln!("skipping user_service_service integration test: no local MongoDB available");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let mut service = test_user_service(
            &service_id,
            &user_id,
            "platform-service",
            "ep-auto",
            Some("cat-1"),
            None,
        );
        service.source = Some(AUTO_PROVISION_SOURCE.to_string());
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(&service)
            .await
            .unwrap();

        let error = update_user_service(
            &db,
            &user_id,
            &user_id,
            &service_id,
            None,
            None,
            None,
            None,
            Some(false),
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .expect_err("auto-connected services must reject user mutations");
        assert!(matches!(error, AppError::Forbidden(_)));

        let stored = get_user_service(&db, &user_id, &service_id).await.unwrap();
        assert!(stored.is_active);
        assert_eq!(stored.source.as_deref(), Some(AUTO_PROVISION_SOURCE));
    }

    fn test_downstream_ssh_service(
        service_id: &str,
        slug: &str,
        allowed_principals: Vec<String>,
    ) -> DownstreamService {
        let now = Utc::now();
        DownstreamService {
            secret_context_versions: Default::default(),
            offering_kind: Default::default(),
            topics: Vec::new(),
            supplier: None,
            import_source: None,
            destination_targets: Default::default(),
            owner_user_id: None,
            recommended_skill_refs: None,
            skills_revision: 0,
            id: service_id.to_string(),
            name: slug.to_string(),
            slug: slug.to_string(),
            description: None,
            base_url: "ssh://10.0.0.1:22".to_string(),
            service_type: "ssh".to_string(),
            visibility: "private".to_string(),
            auth_method: "none".to_string(),
            auth_key_name: String::new(),
            credential_encrypted: Vec::new(),
            platform_key: None,
            auth_type: Some("ssh".to_string()),
            auth_scheme: None,
            openapi_spec_url: None,
            asyncapi_spec_url: None,
            streaming_supported: false,
            ssh_config: Some(SshServiceConfig {
                ca_context_version: None,
                host: "10.0.0.1".to_string(),
                port: 22,
                ssh_auth_mode: SshAuthMode::ProxyOnly,
                certificate_auth_enabled: false,
                certificate_ttl_minutes: 30,
                allowed_principals,
                ca_private_key_encrypted: None,
                ca_public_key: None,
            }),
            oauth_client_id: None,
            service_category: "connection".to_string(),
            requires_user_credential: false,
            is_active: true,
            deactivation_cleanup_pending_at: None,
            created_by: "test".to_string(),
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
            identity_include_principal: false,
            identity_jwt_audience: None,
            identity_token_issuer: None,
            forward_access_token: false,
            inject_delegation_token: false,
            delegation_token_scope: "llm:proxy".to_string(),
            provider_config_id: None,
            homepage_url: None,
            repository_url: None,
            issues_url: None,
            capabilities: None,
            inference: None,
            git_http: None,
            concurrency_policy: None,
            inference_admin_modified: false,
            credential_verification: None,
            credential_verification_admin_modified: false,
            billing: None,
            auth_notes: None,
            known_limitations: None,
            required_permissions: None,
            examples_url: None,
            recommended_skills: None,
            custom_user_agent: None,
            default_request_headers: None,
            ws_frame_injections: Vec::new(),
            developer_app_ids: None,
            app_access: None,
            refused_app_ids: Vec::new(),
            introspection_client_ids: None,
            token_exchange_config: None,
            anonymous_endpoints: Vec::new(),
            proxy_operation_policy: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn normalize_identity_config_defaults_blank_scope() {
        let mut config = sample_identity_config();
        config.delegation_token_scope = "   ".to_string();

        let normalized = normalize_identity_config(&config).expect("scope should normalize");
        assert_eq!(normalized.delegation_token_scope, "llm:proxy");
    }

    #[test]
    fn normalize_identity_config_rejects_invalid_scope() {
        let mut config = sample_identity_config();
        config.delegation_token_scope = "admin:full".to_string();

        let error = normalize_identity_config(&config).expect_err("scope should be rejected");
        assert!(matches!(
            error,
            AppError::ValidationError(message)
                if message.contains("Invalid delegation_token_scope")
        ));
    }

    #[test]
    fn normalize_identity_config_rejects_overlong_audience() {
        let mut config = sample_identity_config();
        config.identity_jwt_audience = Some("a".repeat(2049));

        let error =
            normalize_identity_config(&config).expect_err("audience length should be enforced");
        assert!(matches!(
            error,
            AppError::ValidationError(message)
                if message.contains("identity_jwt_audience must not exceed 2048 characters")
        ));
    }

    #[test]
    fn normalize_identity_config_preserves_valid_multiple_scopes() {
        let mut config = sample_identity_config();
        config.delegation_token_scope = "proxy:*   llm:status".to_string();

        let normalized = normalize_identity_config(&config).expect("scopes should validate");
        assert_eq!(normalized.delegation_token_scope, "proxy:* llm:status");
    }

    #[test]
    fn ssh_auth_mode_state_machine_marks_orphans_only_when_leaving_node_key() {
        let modes = [
            SshAuthMode::Cert,
            SshAuthMode::NodeKey,
            SshAuthMode::ProxyOnly,
        ];

        for from in modes {
            for to in modes {
                let expected = from == SshAuthMode::NodeKey && to != SshAuthMode::NodeKey;
                assert_eq!(
                    ssh_node_keys_stale_after_transition(false, from, to),
                    expected,
                    "unexpected stale transition from {from} to {to}",
                );
                assert!(
                    ssh_node_keys_stale_after_transition(true, from, to),
                    "already-stale services must stay stale from {from} to {to}",
                );
            }
        }
    }

    #[tokio::test]
    async fn update_ssh_auth_mode_revalidates_catalog_principals() {
        let Some(db) = connect_test_database("user_service_ssh_auth_mode_validation").await else {
            eprintln!("skipping user_service_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let catalog_id = uuid::Uuid::new_v4().to_string();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(test_downstream_ssh_service(
                &catalog_id,
                "router-empty-principals",
                Vec::new(),
            ))
            .await
            .unwrap();

        let service_id = uuid::Uuid::new_v4().to_string();
        let mut service = test_user_service(
            &service_id,
            &user_id,
            "router-empty-principals",
            "endpoint-1",
            Some(&catalog_id),
            Some("node-1"),
        );
        service.service_type = "ssh".to_string();
        service.ssh_auth_mode = SshAuthMode::ProxyOnly;
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(&service)
            .await
            .unwrap();

        let err = update_ssh_auth_mode(&db, &user_id, &user_id, &service_id, SshAuthMode::NodeKey)
            .await
            .expect_err("node_key should require catalog principals");
        assert!(matches!(
            err,
            AppError::ValidationError(message)
                if message.contains("allowed_principals is required")
        ));
        let unchanged = get_user_service(&db, &user_id, &service_id).await.unwrap();
        assert_eq!(unchanged.ssh_auth_mode, SshAuthMode::ProxyOnly);

        let proxy_service_id = uuid::Uuid::new_v4().to_string();
        let mut proxy_service = test_user_service(
            &proxy_service_id,
            &user_id,
            "router-proxy-only",
            "endpoint-1",
            Some(&catalog_id),
            Some("node-1"),
        );
        proxy_service.service_type = "ssh".to_string();
        proxy_service.ssh_auth_mode = SshAuthMode::NodeKey;
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(&proxy_service)
            .await
            .unwrap();

        let updated = update_ssh_auth_mode(
            &db,
            &user_id,
            &user_id,
            &proxy_service_id,
            SshAuthMode::ProxyOnly,
        )
        .await
        .expect("proxy_only should not require catalog principals");
        assert_eq!(updated.ssh_auth_mode, SshAuthMode::ProxyOnly);
        assert!(updated.ssh_node_keys_stale);
        let event = db
            .collection::<crate::models::service_change_event::ServiceChangeEvent>(
                crate::models::service_change_event::COLLECTION_NAME,
            )
            .find_one(doc! { "service_id": &proxy_service_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.action, "service.ssh_changed");
        let mode = event
            .changes
            .iter()
            .find(|change| change.field == "ssh_auth_mode")
            .unwrap();
        assert_eq!(mode.before, Some(serde_json::json!("node_key")));
        assert_eq!(mode.after, Some(serde_json::json!("proxy_only")));
    }

    #[test]
    fn validate_auth_method_accepts_token_exchange() {
        // Regression: token_exchange was missing from VALID_AUTH_METHODS
        // which made every api-lark-bot / api-feishu-bot key creation
        // fail with "Invalid auth_method 'token_exchange'" at the
        // user_service_service validation boundary.
        validate_auth_method("token_exchange").expect("token_exchange must be accepted");
    }

    #[test]
    fn validate_auth_method_accepts_all_known_methods() {
        for method in [
            "bearer",
            "bot_bearer",
            "header",
            "query",
            "basic",
            "body",
            "token_exchange",
            "path",
            "none",
        ] {
            validate_auth_method(method)
                .unwrap_or_else(|e| panic!("method {method} must be valid: {e}"));
        }
    }

    #[test]
    fn validate_auth_method_rejects_unknown() {
        assert!(validate_auth_method("lark_token_exchange").is_err());
        assert!(validate_auth_method("oauth2").is_err());
        assert!(validate_auth_method("").is_err());
    }

    #[test]
    fn validate_slug_accepts_eighty_characters_and_rejects_double_hyphens() {
        validate_slug(&"a".repeat(80)).expect("80-char slug should validate");
        assert!(matches!(
            validate_slug("bad--slug"),
            Err(AppError::ValidationError(message))
                if message == "Slug must not contain consecutive hyphens"
        ));
    }

    fn home_assistant_ws_rule() -> WsFrameInjection {
        WsFrameInjection {
            trigger: WsFrameTrigger::JsonFieldEquals {
                path: "$.type".to_string(),
                value: serde_json::json!("auth_required"),
            },
            template: r#"{"type":"auth","access_token":"${credential}"}"#.to_string(),
            frame_kind: WsFrameKind::Text,
            consume_trigger: true,
            direction: WsFrameDirection::Downstream,
        }
    }

    async fn assert_create_user_service_rejects_empty_auth_key_name(method: &str) {
        let Some(db) = connect_test_database(&format!("user_service_empty_{method}")).await else {
            eprintln!("skipping user_service_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let err = create_user_service(
            &db,
            &user_id,
            &user_id,
            &format!("svc-{method}"),
            "endpoint-1",
            Some("api-key-1"),
            method,
            "",
            None,
            None,
            0,
            "http",
            SshAuthMode::ProxyOnly,
            None,
            None,
            None,
            &IdentityConfig::none(),
            None,
            false,
        )
        .await
        .expect_err("empty auth_key_name should be rejected");

        assert!(matches!(
            err,
            AppError::ValidationError(message)
                if message.contains(&format!("auth_method is '{method}'"))
        ));
    }

    #[tokio::test]
    async fn create_user_service_rejects_header_with_empty_auth_key_name() {
        assert_create_user_service_rejects_empty_auth_key_name("header").await;
    }

    #[tokio::test]
    async fn create_user_service_rejects_query_with_empty_auth_key_name() {
        assert_create_user_service_rejects_empty_auth_key_name("query").await;
    }

    #[tokio::test]
    async fn create_user_service_rejects_path_with_empty_auth_key_name() {
        assert_create_user_service_rejects_empty_auth_key_name("path").await;
    }

    #[tokio::test]
    async fn create_user_service_allows_bearer_with_empty_auth_key_name() {
        let Some(db) = connect_test_database("user_service_bearer_empty_auth_key_name").await
        else {
            eprintln!("skipping user_service_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let endpoint_id = uuid::Uuid::new_v4().to_string();
        let api_key_id = uuid::Uuid::new_v4().to_string();
        db.collection::<mongodb::bson::Document>(USER_ENDPOINTS)
            .insert_one(doc! { "_id": &endpoint_id, "user_id": &user_id })
            .await
            .unwrap();
        db.collection::<mongodb::bson::Document>(USER_API_KEYS)
            .insert_one(doc! {
                "_id": &api_key_id,
                "user_id": &user_id,
                "label": "Bearer test key",
                "credential_type": "bearer",
                "status": "active",
                "created_at": mongodb::bson::DateTime::now(),
                "updated_at": mongodb::bson::DateTime::now(),
            })
            .await
            .unwrap();

        let service = create_user_service(
            &db,
            &user_id,
            &user_id,
            "bearer-empty-key-name",
            &endpoint_id,
            Some(&api_key_id),
            "bearer",
            "",
            None,
            None,
            0,
            "http",
            SshAuthMode::ProxyOnly,
            None,
            None,
            None,
            &IdentityConfig::none(),
            None,
            false,
        )
        .await
        .expect("bearer auth should not require auth_key_name");

        assert_eq!(service.auth_method, "bearer");
        assert_eq!(service.auth_key_name, "");
    }

    #[tokio::test]
    async fn update_user_service_rejects_switch_to_header_without_auth_key_name() {
        let Some(db) =
            connect_test_database("user_service_update_header_empty_auth_key_name").await
        else {
            eprintln!("skipping user_service_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let mut service = test_user_service(
            &service_id,
            &user_id,
            "header-update",
            "endpoint-1",
            None,
            None,
        );
        service.api_key_id = Some("api-key-1".to_string());
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(&service)
            .await
            .unwrap();

        let err = update_user_service(
            &db,
            &user_id,
            &user_id,
            &service_id,
            Some("header"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .expect_err("switching to header without auth_key_name should fail");

        assert!(matches!(
            err,
            AppError::ValidationError(message)
                if message.contains("auth_method is 'header'")
        ));
    }

    #[tokio::test]
    async fn update_user_service_round_trips_ws_frame_injections() {
        let Some(db) = connect_test_database("user_service_ws_frames").await else {
            eprintln!("skipping user_service_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let service = test_user_service(
            &service_id,
            &user_id,
            "home-assistant",
            "endpoint-1",
            None,
            None,
        );
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(&service)
            .await
            .unwrap();

        let rules = vec![home_assistant_ws_rule()];
        update_user_service(
            &db,
            &user_id,
            &user_id,
            &service_id,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(&rules),
            None,
        )
        .await
        .unwrap();

        let updated = get_user_service(&db, &user_id, &service_id).await.unwrap();
        assert_eq!(updated.ws_frame_injections.len(), 1);
        let rule = &updated.ws_frame_injections[0];
        assert_eq!(
            rule.template,
            r#"{"type":"auth","access_token":"${credential}"}"#
        );
        assert_eq!(rule.frame_kind, WsFrameKind::Text);
        assert_eq!(rule.direction, WsFrameDirection::Downstream);
        assert!(rule.consume_trigger);
        match &rule.trigger {
            WsFrameTrigger::JsonFieldEquals { path, value } => {
                assert_eq!(path, "$.type");
                assert_eq!(value, &serde_json::json!("auth_required"));
            }
            other => panic!("unexpected trigger: {other:?}"),
        }
    }

    #[tokio::test]
    async fn update_user_service_rejects_invalid_ws_frame_injections() {
        let Some(db) = connect_test_database("user_service_ws_frames_invalid").await else {
            eprintln!("skipping user_service_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let service = test_user_service(
            &service_id,
            &user_id,
            "home-assistant",
            "endpoint-1",
            None,
            None,
        );
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(&service)
            .await
            .unwrap();

        let too_many = vec![home_assistant_ws_rule(); 5];
        let err = update_user_service(
            &db,
            &user_id,
            &user_id,
            &service_id,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(&too_many),
            None,
        )
        .await
        .expect_err("more than four rules should be rejected");
        assert!(matches!(
            err,
            AppError::ValidationError(message)
                if message.contains("ws_frame_injections must not exceed 4 entries")
        ));

        let mut overlong = home_assistant_ws_rule();
        overlong.template = "a".repeat(4097);
        let overlong_rules = vec![overlong];
        let err = update_user_service(
            &db,
            &user_id,
            &user_id,
            &service_id,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(&overlong_rules),
            None,
        )
        .await
        .expect_err("overlong templates should be rejected");
        assert!(matches!(
            err,
            AppError::ValidationError(message)
                if message.contains("template must not exceed 4096 bytes")
        ));
    }

    #[test]
    fn validate_slug_rejects_empty() {
        let err = validate_slug("").expect_err("empty slug");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[test]
    fn validate_slug_rejects_over_eighty_characters() {
        let long = "a".repeat(81);
        let err = validate_slug(&long).expect_err("too long");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[test]
    fn validate_slug_rejects_uppercase_letters() {
        let err = validate_slug("Bad-Slug").expect_err("uppercase");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[test]
    fn validate_slug_rejects_leading_hyphen() {
        let err = validate_slug("-leading").expect_err("leading hyphen");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[test]
    fn validate_slug_rejects_trailing_hyphen() {
        let err = validate_slug("trailing-").expect_err("trailing hyphen");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[test]
    fn validate_slug_accepts_valid_slug() {
        validate_slug("my-service-123").expect("valid slug");
    }

    #[test]
    fn validate_auth_method_accepts_aws_sigv4() {
        validate_auth_method("aws_sigv4").expect("aws_sigv4 must be accepted");
    }

    #[test]
    fn auth_method_requires_key_name_for_body() {
        assert!(auth_method_requires_key_name("body"));
        assert!(auth_method_requires_key_name("header"));
        assert!(auth_method_requires_key_name("query"));
        assert!(auth_method_requires_key_name("path"));
        assert!(!auth_method_requires_key_name("bearer"));
        assert!(!auth_method_requires_key_name("none"));
        assert!(!auth_method_requires_key_name("bot_bearer"));
    }

    #[tokio::test]
    async fn list_user_services_returns_empty_for_unknown_user() {
        let Some(db) = connect_test_database("user_svc_ext_list_empty").await else {
            return;
        };
        let services = list_user_services(&db, "nonexistent").await.unwrap();
        assert!(services.is_empty());
    }

    #[tokio::test]
    async fn get_user_service_returns_not_found_for_wrong_user() {
        let Some(db) = connect_test_database("user_svc_ext_get_wrong_user").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let svc = test_user_service(&service_id, &user_id, "svc-a", "ep-1", None, None);
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(&svc)
            .await
            .unwrap();
        let err = get_user_service(&db, "other-user", &service_id)
            .await
            .expect_err("wrong user");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn find_by_slug_returns_none_for_inactive_service() {
        let Some(db) = connect_test_database("user_svc_ext_find_inactive").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let mut svc = test_user_service(&service_id, &user_id, "inactive-svc", "ep-1", None, None);
        svc.is_active = false;
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(&svc)
            .await
            .unwrap();
        let found = find_by_slug(&db, &user_id, "inactive-svc").await.unwrap();
        assert!(found.is_none());
    }

    #[tokio::test]
    async fn deactivate_user_service_sets_is_active_false() {
        let Some(db) = connect_test_database("user_svc_ext_deactivate").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let svc = test_user_service(&service_id, &user_id, "to-deactivate", "ep-1", None, None);
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(&svc)
            .await
            .unwrap();
        deactivate_user_service(&db, &user_id, &user_id, &service_id)
            .await
            .unwrap();
        let after = db
            .collection::<UserService>(COLLECTION_NAME)
            .find_one(doc! { "_id": &service_id })
            .await
            .unwrap()
            .unwrap();
        assert!(!after.is_active);
    }

    #[tokio::test]
    async fn scoped_candidates_batch_matching_owners_and_only_read_inherited_roles() {
        use crate::models::org_membership::MemberScopeSource;
        use crate::test_utils::{connect_test_database_with_command_handler, test_membership};
        use mongodb::event::{EventHandler, command::CommandEvent};
        use std::sync::{Arc, Mutex};

        let finds = Arc::new(Mutex::new(Vec::new()));
        let recorder = finds.clone();
        let db = connect_test_database_with_command_handler(
            "candidate_batches",
            EventHandler::callback(move |event| {
                if let CommandEvent::Started(event) = event
                    && let Ok(name) = event.command.get_str("find")
                    && matches!(name, "user_services" | "users" | "org_role_scopes")
                {
                    recorder.lock().unwrap().push(name.to_owned());
                }
            }),
        )
        .await
        .unwrap();
        let mut memberships: Vec<_> = (0..101)
            .map(|i| {
                let mut m = test_membership(&format!("org-{i}"), "me", OrgRole::Member, None);
                m.scope_source = MemberScopeSource::Inherit;
                m
            })
            .collect();
        for i in [0, 4, 49, 100] {
            let id = format!("svc-{i}");
            let svc = test_user_service(
                &id,
                &memberships[i].org_user_id,
                &id,
                "ep",
                Some("cat"),
                None,
            );
            db.collection::<UserService>(COLLECTION_NAME)
                .insert_one(svc)
                .await
                .unwrap();
        }
        for (n, catalog, expected, reads) in [
            (0, "cat", 0, 0),
            (1, "cat", 1, 3),
            (10, "cat", 2, 3),
            (50, "other", 0, 1),
            (50, "cat", 3, 3),
            (101, "cat", 4, 6),
        ] {
            finds.lock().unwrap().clear();
            let rows = scoped_service_candidates(
                &db,
                "me",
                false,
                false,
                &memberships[..n],
                ServiceSelection {
                    ids: None,
                    catalog_service_id: Some(catalog),
                },
            )
            .await
            .unwrap();
            assert_eq!(rows.len(), expected);
            // The personal lookup is separate. Cursor getMore is not another find.
            assert_eq!(finds.lock().unwrap().len(), 1 + reads, "{n} / {catalog}");
        }
        for m in &mut memberships {
            m.scope_source = MemberScopeSource::Override;
        }
        finds.lock().unwrap().clear();
        let rows = list_user_services_with_sources_selected(
            &db,
            "me",
            false,
            false,
            &memberships[..50],
            Some(&["svc-4".into()]),
        )
        .await
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].service.id, "svc-4");
        assert_eq!(
            *finds.lock().unwrap(),
            ["user_services", "user_services", "users"]
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn scoped_candidates_preserve_order_visibility_and_live_role_changes() {
        use crate::models::org_membership::MemberScopeSource;
        use crate::test_utils::test_membership;

        let db = connect_test_database("candidate_scopes").await.unwrap();
        let mut member = test_membership("b", "me", OrgRole::Member, Some(vec![]));
        member.scope_source = MemberScopeSource::Inherit;
        let memberships = [
            member,
            test_membership("a", "me", OrgRole::Viewer, None),
            test_membership("c", "me", OrgRole::Admin, Some(vec!["admin".into()])),
            test_membership("d", "me", OrgRole::Member, Some(vec![])),
        ];
        let mut services = Vec::new();
        for (i, (owner, id)) in [
            ("b", "older"),
            ("a", "view"),
            ("me", "own"),
            ("b", "privileged"),
            ("b", "paused"),
            ("c", "admin"),
            ("c", "hidden"),
            ("d", "denied"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut svc = test_user_service(id, owner, id, "ep", None, None);
            svc.created_at += chrono::Duration::seconds(i as i64);
            svc.admin_only = matches!(id, "privileged" | "admin");
            svc.is_active = id != "paused";
            services.push(svc);
        }
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_many(services)
            .await
            .unwrap();
        let scopes = db.collection::<Document>("org_role_scopes");
        for (org, role) in [("b", "admin"), ("c", "admin")] {
            scopes
                .insert_one(doc! {"_id":org, "org_user_id":org, "role":role,
                "allowed_service_ids":[], "updated_at":bson::DateTime::now(), "updated_by":"actor"})
                .await
                .unwrap();
        }
        let list = |denied, disabled| {
            list_user_services_with_sources_and_memberships(
                &db,
                "me",
                denied,
                disabled,
                &memberships,
            )
        };
        let summarize = |rows: Vec<UserServiceWithSource>| {
            rows.into_iter()
                .map(|r| {
                    let allowed = match r.source {
                        CredentialSource::Personal => true,
                        CredentialSource::Org { allowed, .. } => allowed,
                    };
                    (r.service.id, allowed)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            summarize(list(false, false).await.unwrap()),
            [
                ("own".into(), true),
                ("privileged".into(), false),
                ("older".into(), true),
                ("view".into(), false),
                ("admin".into(), true)
            ]
        );
        assert_eq!(list(false, true).await.unwrap()[1].service.id, "paused");
        scopes
            .insert_one(doc! {"_id":"new", "org_user_id":"b", "role":"member",
            "allowed_service_ids":[], "updated_at":bson::DateTime::now(), "updated_by":"actor"})
            .await
            .unwrap();
        assert_eq!(
            summarize(list(false, false).await.unwrap()),
            [
                ("own".into(), true),
                ("view".into(), false),
                ("admin".into(), true)
            ]
        );
        assert_eq!(
            summarize(list(true, false).await.unwrap()),
            [
                ("own".into(), true),
                ("privileged".into(), false),
                ("older".into(), false),
                ("view".into(), false),
                ("hidden".into(), false),
                ("admin".into(), true),
                ("denied".into(), false)
            ]
        );
        db.drop().await.unwrap();
    }

    /// The management listing must keep disabled services, and the
    /// enforcement listing must keep dropping them. These two live together
    /// because the pair is the invariant: "Disable" is advertised as a
    /// reversible pause, which only holds while the row stays visible on the
    /// screen that owns the Enable control — and it is only *safe* while the
    /// active-only listing every credential-resolving consumer reads
    /// (proxy discovery, MCP catalog, OAuth resource indicators, API-key
    /// scope, assistant readiness) continues to exclude it.
    #[tokio::test]
    async fn disabled_services_are_listed_for_management_but_not_for_enforcement() {
        let Some(db) = connect_test_database("user_svc_ext_disabled_listing").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let enabled_id = uuid::Uuid::new_v4().to_string();
        let disabled_id = uuid::Uuid::new_v4().to_string();

        let enabled = test_user_service(&enabled_id, &user_id, "still-on", "ep-1", None, None);
        let mut disabled = test_user_service(&disabled_id, &user_id, "paused", "ep-2", None, None);
        disabled.is_active = false;
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_many(vec![enabled, disabled])
            .await
            .unwrap();

        let enforcement = list_user_services(&db, &user_id).await.unwrap();
        assert_eq!(
            enforcement.len(),
            1,
            "active-only listing must hide the disabled service"
        );
        assert_eq!(enforcement[0].id, enabled_id);

        let memberships = org_service::list_memberships_for_member(&db, &user_id, false)
            .await
            .unwrap();
        let management =
            list_user_services_with_sources_including_disabled(&db, &user_id, &memberships)
                .await
                .unwrap();
        let mut listed: Vec<&str> = management
            .iter()
            .map(|tagged| tagged.service.id.as_str())
            .collect();
        listed.sort_unstable();
        let mut expected = vec![enabled_id.as_str(), disabled_id.as_str()];
        expected.sort_unstable();
        assert_eq!(
            listed, expected,
            "management listing must keep the disabled service so it can be re-enabled"
        );
    }

    #[test]
    fn identity_config_none_returns_defaults() {
        let config = IdentityConfig::none();
        assert_eq!(config.identity_propagation_mode, "none");
        assert!(!config.identity_include_user_id);
        assert!(!config.forward_access_token);
        assert!(!config.inject_delegation_token);
        assert_eq!(config.delegation_token_scope, "llm:proxy");
    }

    #[test]
    fn normalize_identity_config_accepts_proxy_star_scope() {
        let mut config = sample_identity_config();
        config.delegation_token_scope = "proxy:*".to_string();
        let normalized = normalize_identity_config(&config).unwrap();
        assert_eq!(normalized.delegation_token_scope, "proxy:*");
    }

    // ────────────────────────────────────────────────────────────────────
    // Additional pure-function tests
    // ────────────────────────────────────────────────────────────────────

    // --- validate_slug: edge cases ---

    #[test]
    fn validate_slug_accepts_single_character() {
        validate_slug("a").expect("single char slug should be valid");
    }

    #[test]
    fn validate_slug_accepts_all_digits() {
        validate_slug("12345").expect("all-digit slug should be valid");
    }

    #[test]
    fn validate_slug_accepts_digits_and_hyphens() {
        validate_slug("a-1-b-2").expect("mixed slug should be valid");
    }

    #[test]
    fn validate_slug_rejects_underscore() {
        let err = validate_slug("my_service").expect_err("underscore not allowed");
        assert!(matches!(err, AppError::ValidationError(msg) if msg.contains("lowercase")));
    }

    #[test]
    fn validate_slug_rejects_period() {
        let err = validate_slug("my.service").expect_err("period not allowed");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[test]
    fn validate_slug_rejects_spaces() {
        let err = validate_slug("my service").expect_err("spaces not allowed");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[test]
    fn validate_slug_rejects_consecutive_hyphens_at_various_positions() {
        for slug in ["a--b", "--ab", "ab--", "a---b"] {
            let err = validate_slug(slug).expect_err(&format!("should reject: {slug}"));
            assert!(
                matches!(err, AppError::ValidationError(ref msg) if msg.contains("hyphen")),
                "slug={slug}: unexpected error: {err:?}"
            );
        }
    }

    // --- validate_auth_method: exhaustive ---

    #[test]
    fn validate_auth_method_rejects_whitespace_only() {
        assert!(validate_auth_method("  ").is_err());
    }

    #[test]
    fn validate_auth_method_is_case_sensitive() {
        assert!(validate_auth_method("Bearer").is_err());
        assert!(validate_auth_method("HEADER").is_err());
        assert!(validate_auth_method("None").is_err());
    }

    // --- auth_method_requires_key_name: full matrix ---

    #[test]
    fn auth_method_requires_key_name_full_matrix() {
        let expected_true = ["header", "query", "path", "body"];
        let expected_false = [
            "bearer",
            "bot_bearer",
            "basic",
            "token_exchange",
            "aws_sigv4",
            "ifttt_webhook",
            "none",
        ];
        for method in expected_true {
            assert!(
                auth_method_requires_key_name(method),
                "expected true for {method}"
            );
        }
        for method in expected_false {
            assert!(
                !auth_method_requires_key_name(method),
                "expected false for {method}"
            );
        }
    }

    #[test]
    fn auth_method_requires_key_name_unknown_method_returns_false() {
        assert!(!auth_method_requires_key_name("custom_unknown"));
        assert!(!auth_method_requires_key_name(""));
    }

    // --- auth_key_name_required_message ---

    #[test]
    fn auth_key_name_required_message_contains_method() {
        let msg = auth_key_name_required_message("header");
        assert!(msg.contains("'header'"));
        assert!(msg.contains("auth_key_name"));
    }

    #[test]
    fn auth_key_name_required_message_for_query() {
        let msg = auth_key_name_required_message("query");
        assert!(msg.contains("'query'"));
        assert!(msg.contains("key"));
    }

    #[test]
    fn auth_key_name_required_message_for_body() {
        let msg = auth_key_name_required_message("body");
        assert!(msg.contains("'body'"));
        assert!(msg.contains("app_secret"));
    }

    // --- IdentityConfig::none ---

    #[test]
    fn identity_config_none_all_booleans_false() {
        let config = IdentityConfig::none();
        assert!(!config.identity_include_user_id);
        assert!(!config.identity_include_email);
        assert!(!config.identity_include_name);
        assert!(!config.forward_access_token);
        assert!(!config.inject_delegation_token);
        assert!(config.identity_jwt_audience.is_none());
    }

    // --- validate_identity_config ---

    #[test]
    fn validate_identity_config_accepts_all_valid_modes() {
        for mode in ["none", "headers", "jwt", "both"] {
            let config = IdentityConfig {
                identity_propagation_mode: mode.to_string(),
                ..IdentityConfig::none()
            };
            validate_identity_config(&config)
                .unwrap_or_else(|e| panic!("mode {mode} should be valid: {e}"));
        }
    }

    #[test]
    fn validate_identity_config_rejects_unknown_mode() {
        let config = IdentityConfig {
            identity_propagation_mode: "custom".to_string(),
            ..IdentityConfig::none()
        };
        let err = validate_identity_config(&config).expect_err("unknown mode");
        assert!(
            matches!(err, AppError::ValidationError(msg) if msg.contains("identity_propagation_mode"))
        );
    }

    #[test]
    fn validate_identity_config_rejects_empty_mode() {
        let config = IdentityConfig {
            identity_propagation_mode: String::new(),
            ..IdentityConfig::none()
        };
        assert!(validate_identity_config(&config).is_err());
    }

    #[test]
    fn validate_identity_config_accepts_exactly_2048_char_audience() {
        let config = IdentityConfig {
            identity_jwt_audience: Some("a".repeat(2048)),
            ..IdentityConfig::none()
        };
        validate_identity_config(&config).expect("2048-char audience should be accepted");
    }

    #[test]
    fn validate_identity_config_accepts_none_audience() {
        let config = IdentityConfig {
            identity_jwt_audience: None,
            ..IdentityConfig::none()
        };
        validate_identity_config(&config).expect("None audience should be fine");
    }

    #[test]
    fn validate_identity_config_accepts_all_valid_scopes() {
        for scope in [
            "llm:proxy",
            "proxy:*",
            "llm:status",
            "account:read",
            "sandbox:execute",
        ] {
            let config = IdentityConfig {
                delegation_token_scope: scope.to_string(),
                ..IdentityConfig::none()
            };
            validate_identity_config(&config)
                .unwrap_or_else(|e| panic!("scope {scope} should be valid: {e}"));
        }
    }

    #[test]
    fn validate_identity_config_accepts_multiple_valid_scopes() {
        let config = IdentityConfig {
            delegation_token_scope: "llm:proxy proxy:* account:read".to_string(),
            ..IdentityConfig::none()
        };
        validate_identity_config(&config).expect("combined scopes should be valid");
    }

    #[test]
    fn validate_identity_config_rejects_scope_with_one_invalid() {
        let config = IdentityConfig {
            delegation_token_scope: "llm:proxy admin:full".to_string(),
            ..IdentityConfig::none()
        };
        let err = validate_identity_config(&config).expect_err("mixed scope has invalid");
        assert!(matches!(err, AppError::ValidationError(msg) if msg.contains("admin:full")));
    }

    // --- normalize_identity_config ---

    #[test]
    fn normalize_identity_config_collapses_whitespace_in_scope() {
        let config = IdentityConfig {
            delegation_token_scope: "llm:proxy    llm:status".to_string(),
            ..IdentityConfig::none()
        };
        let normalized = normalize_identity_config(&config).unwrap();
        assert_eq!(normalized.delegation_token_scope, "llm:proxy llm:status");
    }

    #[test]
    fn normalize_identity_config_preserves_booleans() {
        let config = IdentityConfig {
            identity_propagation_mode: "headers".to_string(),
            identity_include_user_id: true,
            identity_include_email: true,
            identity_include_name: true,
            identity_jwt_audience: Some("https://example.com".to_string()),
            forward_access_token: true,
            inject_delegation_token: true,
            delegation_token_scope: "proxy:*".to_string(),
        };
        let normalized = normalize_identity_config(&config).unwrap();
        assert!(normalized.identity_include_user_id);
        assert!(normalized.identity_include_email);
        assert!(normalized.identity_include_name);
        assert!(normalized.forward_access_token);
        assert!(normalized.inject_delegation_token);
        assert_eq!(
            normalized.identity_jwt_audience,
            Some("https://example.com".to_string())
        );
    }

    #[test]
    fn normalize_identity_config_propagates_validation_errors() {
        let config = IdentityConfig {
            identity_propagation_mode: "bogus".to_string(),
            ..IdentityConfig::none()
        };
        assert!(normalize_identity_config(&config).is_err());
    }

    // --- ssh_node_keys_stale_after_transition: additional edge cases ---

    #[test]
    fn ssh_stale_identity_transition_node_key_to_node_key_not_stale() {
        assert!(!ssh_node_keys_stale_after_transition(
            false,
            SshAuthMode::NodeKey,
            SshAuthMode::NodeKey
        ));
    }

    #[test]
    fn ssh_stale_cert_to_node_key_not_stale() {
        assert!(!ssh_node_keys_stale_after_transition(
            false,
            SshAuthMode::Cert,
            SshAuthMode::NodeKey
        ));
    }

    #[test]
    fn ssh_stale_node_key_to_cert_is_stale() {
        assert!(ssh_node_keys_stale_after_transition(
            false,
            SshAuthMode::NodeKey,
            SshAuthMode::Cert
        ));
    }

    #[test]
    fn ssh_stale_node_key_to_proxy_only_is_stale() {
        assert!(ssh_node_keys_stale_after_transition(
            false,
            SshAuthMode::NodeKey,
            SshAuthMode::ProxyOnly
        ));
    }

    #[test]
    fn ssh_already_stale_stays_stale_regardless_of_transition() {
        for from in [
            SshAuthMode::Cert,
            SshAuthMode::NodeKey,
            SshAuthMode::ProxyOnly,
        ] {
            for to in [
                SshAuthMode::Cert,
                SshAuthMode::NodeKey,
                SshAuthMode::ProxyOnly,
            ] {
                assert!(
                    ssh_node_keys_stale_after_transition(true, from, to),
                    "already stale must stay stale: {from} -> {to}"
                );
            }
        }
    }

    #[test]
    fn ssh_proxy_only_to_cert_not_stale() {
        assert!(!ssh_node_keys_stale_after_transition(
            false,
            SshAuthMode::ProxyOnly,
            SshAuthMode::Cert
        ));
    }

    #[test]
    fn ssh_cert_to_proxy_only_not_stale() {
        assert!(!ssh_node_keys_stale_after_transition(
            false,
            SshAuthMode::Cert,
            SshAuthMode::ProxyOnly
        ));
    }

    async fn insert_rebind_key(db: &mongodb::Database, user_id: &str, key_id: &str, status: &str) {
        db.collection::<mongodb::bson::Document>(USER_API_KEYS)
            .insert_one(doc! { "_id": key_id, "user_id": user_id, "status": status })
            .await
            .unwrap();
    }

    async fn insert_rebind_service(
        db: &mongodb::Database,
        user_id: &str,
        slug: &str,
        is_active: bool,
    ) -> String {
        let mut service = test_user_service(
            &uuid::Uuid::new_v4().to_string(),
            user_id,
            slug,
            &uuid::Uuid::new_v4().to_string(),
            None,
            None,
        );
        service.is_active = is_active;
        let id = service.id.clone();
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(service)
            .await
            .unwrap();
        id
    }

    async fn rebind_test_subject(
        db_name: &str,
    ) -> Option<(mongodb::Database, String, String, String)> {
        let db = connect_test_database(db_name).await?;
        let user_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();
        let service_id = insert_rebind_service(&db, &user_id, "google-bigquery", true).await;
        insert_rebind_key(&db, &user_id, &key_id, "active").await;
        Some((db, user_id, key_id, service_id))
    }

    async fn find_test_service(db: &mongodb::Database, service_id: &str) -> UserService {
        db.collection::<UserService>(COLLECTION_NAME)
            .find_one(doc! { "_id": service_id })
            .await
            .unwrap()
            .unwrap()
    }

    fn assert_rebind_not_found(err: AppError) {
        assert!(matches!(err, AppError::NotFound(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn rebind_user_service_api_key_active_service_repoints_and_forces_bearer() {
        let Some((db, user_id, key_id, service_id)) =
            rebind_test_subject("rebind_user_service_api_key_active").await
        else {
            return;
        };

        rebind_user_service_api_key(&db, &user_id, "google-bigquery", &key_id)
            .await
            .unwrap();

        let rebound = find_test_service(&db, &service_id).await;
        assert_eq!(rebound.api_key_id.as_deref(), Some(key_id.as_str()));
        assert_eq!(rebound.auth_method, "bearer");
    }

    #[tokio::test]
    async fn rebind_user_service_api_key_inactive_duplicate_ignored() {
        let Some((db, user_id, key_id, _)) =
            rebind_test_subject("rebind_user_service_api_key_inactive_duplicate").await
        else {
            return;
        };
        let inactive_id = insert_rebind_service(&db, &user_id, "google-bigquery", false).await;

        rebind_user_service_api_key(&db, &user_id, "google-bigquery", &key_id)
            .await
            .unwrap();

        let inactive_duplicate = find_test_service(&db, &inactive_id).await;
        assert!(inactive_duplicate.api_key_id.is_none());
        assert_eq!(inactive_duplicate.auth_method, "none");
    }

    #[tokio::test]
    async fn rebind_user_service_api_key_inactive_only_lookup_rejected() {
        let Some((db, user_id, key_id, _)) =
            rebind_test_subject("rebind_user_service_api_key_inactive_only").await
        else {
            return;
        };
        insert_rebind_service(&db, &user_id, "inactive-only", false).await;

        let inactive = rebind_user_service_api_key(&db, &user_id, "inactive-only", &key_id)
            .await
            .unwrap_err();
        assert_rebind_not_found(inactive);
    }

    #[tokio::test]
    async fn rebind_user_service_api_key_unknown_or_foreign_slug_rejected() {
        let Some((db, user_id, key_id, _)) =
            rebind_test_subject("rebind_user_service_api_key_unknown_slug").await
        else {
            return;
        };
        let foreign_user_id = uuid::Uuid::new_v4().to_string();
        insert_rebind_service(&db, &foreign_user_id, "foreign-google-bigquery", true).await;

        let err = rebind_user_service_api_key(&db, &user_id, "no-such-slug", &key_id)
            .await
            .unwrap_err();
        assert_rebind_not_found(err);
        let foreign =
            rebind_user_service_api_key(&db, &user_id, "foreign-google-bigquery", &key_id)
                .await
                .unwrap_err();
        assert_rebind_not_found(foreign);
    }

    #[tokio::test]
    async fn rebind_user_service_api_key_foreign_key_rejected() {
        let Some((db, user_id, _, _)) =
            rebind_test_subject("rebind_user_service_api_key_foreign_key").await
        else {
            return;
        };
        let foreign_user_id = uuid::Uuid::new_v4().to_string();
        let foreign_key_id = uuid::Uuid::new_v4().to_string();
        insert_rebind_key(&db, &foreign_user_id, &foreign_key_id, "active").await;

        let foreign =
            rebind_user_service_api_key(&db, &user_id, "google-bigquery", &foreign_key_id)
                .await
                .unwrap_err();
        assert_rebind_not_found(foreign);
    }

    #[tokio::test]
    async fn rebind_user_service_api_key_failed_and_revoked_keys_rejected_as_inactive() {
        let Some((db, user_id, _, _)) =
            rebind_test_subject("rebind_user_service_api_key_inactive_keys").await
        else {
            return;
        };
        let failed_key_id = uuid::Uuid::new_v4().to_string();
        let revoked_key_id = uuid::Uuid::new_v4().to_string();
        insert_rebind_key(&db, &user_id, &failed_key_id, "failed").await;
        insert_rebind_key(&db, &user_id, &revoked_key_id, "revoked").await;

        let failed = rebind_user_service_api_key(&db, &user_id, "google-bigquery", &failed_key_id)
            .await
            .unwrap_err();
        assert_rebind_not_found(failed);

        let revoked =
            rebind_user_service_api_key(&db, &user_id, "google-bigquery", &revoked_key_id)
                .await
                .unwrap_err();
        assert_rebind_not_found(revoked);
    }

    #[tokio::test]
    async fn startup_cleanup_finishes_after_endpoint_was_already_deleted() {
        let db = connect_test_database("user_svc_public_org_cleanup_retry")
            .await
            .expect("MongoDB is required");
        let org_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&org_id, UserType::Org))
            .await
            .unwrap();
        let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
        catalog.platform_key = Some(PlatformKeyConfig {
            purpose: Default::default(),
            enabled: true,
            audience: PlatformKeyAudience::Public,
            allowed_owner_ids: vec![],
        });
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();
        let endpoint_id = uuid::Uuid::new_v4().to_string();
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &endpoint_id,
                &org_id,
                "Interrupted cleanup",
                &catalog.base_url,
                None,
                Some(&catalog.id),
            ))
            .await
            .unwrap();
        let service_id = uuid::Uuid::new_v4().to_string();
        let mut row = test_user_service(
            &service_id,
            &org_id,
            &catalog.slug,
            &endpoint_id,
            Some(&catalog.id),
            None,
        );
        row.source = Some(AUTO_PROVISION_SOURCE.to_string());
        row.source_id = Some(format!("{org_id}:{}", catalog.id));
        row.credential_binding = Some("platform".to_string());
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(row)
            .await
            .unwrap();
        // Simulate a crash after deleting the endpoint but before its service.
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .delete_one(doc! { "_id": &endpoint_id })
            .await
            .unwrap();

        for _ in 0..2 {
            cleanup_public_org_auto_provisions(&db).await.unwrap();
            assert_eq!(
                db.collection::<UserService>(COLLECTION_NAME)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0,
            );
            assert_eq!(
                db.collection::<UserEndpoint>(USER_ENDPOINTS)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0,
            );
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn startup_cleanup_removes_only_public_platform_org_auto_rows() {
        let db = connect_test_database("user_svc_public_org_cleanup")
            .await
            .expect("MongoDB is required");
        let person_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_many(vec![
                test_user(&person_id, UserType::Person),
                test_user(&org_id, UserType::Org),
            ])
            .await
            .unwrap();

        let mut public_catalog = crate::models::downstream_service::test_helpers::dummy_service();
        public_catalog.id = uuid::Uuid::new_v4().to_string();
        public_catalog.slug = "cleanup-public".to_string();
        public_catalog.platform_key = Some(PlatformKeyConfig {
            purpose: Default::default(),
            enabled: true,
            audience: PlatformKeyAudience::Public,
            allowed_owner_ids: vec![],
        });
        public_catalog.credential_encrypted = vec![1];
        public_catalog.auth_method = "bearer".to_string();
        public_catalog.auth_key_name = "Authorization".to_string();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&public_catalog)
            .await
            .unwrap();

        let mut restricted_catalog = public_catalog.clone();
        restricted_catalog.id = uuid::Uuid::new_v4().to_string();
        restricted_catalog.slug = "cleanup-restricted".to_string();
        restricted_catalog.platform_key = Some(PlatformKeyConfig {
            purpose: Default::default(),
            enabled: true,
            audience: PlatformKeyAudience::Restricted,
            allowed_owner_ids: vec![org_id.clone()],
        });
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&restricted_catalog)
            .await
            .unwrap();

        let wrong_endpoint_id = uuid::Uuid::new_v4().to_string();
        let wrong_service_id = uuid::Uuid::new_v4().to_string();
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &wrong_endpoint_id,
                &org_id,
                "Wrong public row",
                "https://public.example.com",
                None,
                Some(&public_catalog.id),
            ))
            .await
            .unwrap();
        let mut wrong = test_user_service(
            &wrong_service_id,
            &org_id,
            "cleanup-public",
            &wrong_endpoint_id,
            Some(&public_catalog.id),
            None,
        );
        wrong.source = Some(AUTO_PROVISION_SOURCE.to_string());
        wrong.source_id = Some(format!("{org_id}:{}", public_catalog.id));
        wrong.credential_binding = Some("platform".to_string());
        wrong.auth_method = "bearer".to_string();
        wrong.auth_key_name = "Authorization".to_string();
        // Normal automatic rows carry no key. Also clean a malformed legacy
        // credential reference without needing to load its encrypted material.
        let wrong_key_id = uuid::Uuid::new_v4().to_string();
        wrong.api_key_id = Some(wrong_key_id.clone());
        db.collection::<Document>(USER_API_KEYS)
            .insert_one(doc! { "_id": &wrong_key_id, "user_id": &org_id })
            .await
            .unwrap();
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(wrong)
            .await
            .unwrap();

        let personal_endpoint_id = uuid::Uuid::new_v4().to_string();
        let personal_service_id = uuid::Uuid::new_v4().to_string();
        let mut personal = test_user_service(
            &personal_service_id,
            &person_id,
            "cleanup-public",
            &personal_endpoint_id,
            Some(&public_catalog.id),
            None,
        );
        personal.source = Some(AUTO_PROVISION_SOURCE.to_string());
        personal.source_id = Some(format!("{person_id}:{}", public_catalog.id));
        personal.credential_binding = Some("platform".to_string());
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &personal_endpoint_id,
                &person_id,
                "Personal public row",
                "https://public.example.com",
                None,
                Some(&public_catalog.id),
            ))
            .await
            .unwrap();
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(&personal)
            .await
            .unwrap();

        let restricted_endpoint_id = uuid::Uuid::new_v4().to_string();
        let restricted_service_id = uuid::Uuid::new_v4().to_string();
        let mut restricted = test_user_service(
            &restricted_service_id,
            &org_id,
            "cleanup-restricted",
            &restricted_endpoint_id,
            Some(&restricted_catalog.id),
            None,
        );
        restricted.source = Some(AUTO_PROVISION_SOURCE.to_string());
        restricted.source_id = Some(format!("{org_id}:{}", restricted_catalog.id));
        restricted.credential_binding = Some("platform".to_string());
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &restricted_endpoint_id,
                &org_id,
                "Restricted org row",
                "https://restricted.example.com",
                None,
                Some(&restricted_catalog.id),
            ))
            .await
            .unwrap();
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(&restricted)
            .await
            .unwrap();

        let explicit_endpoint_id = uuid::Uuid::new_v4().to_string();
        let explicit_service_id = uuid::Uuid::new_v4().to_string();
        let mut explicit = test_user_service(
            &explicit_service_id,
            &org_id,
            "explicit-public",
            &explicit_endpoint_id,
            Some(&public_catalog.id),
            None,
        );
        explicit.source = None;
        explicit.source_id = None;
        explicit.credential_binding = Some("platform".to_string());
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &explicit_endpoint_id,
                &org_id,
                "Explicit org binding",
                "https://public.example.com",
                None,
                Some(&public_catalog.id),
            ))
            .await
            .unwrap();
        db.collection::<UserService>(COLLECTION_NAME)
            .insert_one(&explicit)
            .await
            .unwrap();

        use crate::models::service_change_event::{
            COLLECTION_NAME as EVENTS, HistoryActorKind, ServiceChangeEvent,
        };
        use crate::services::service_history::context;

        // Fail the final service event after backing-resource events succeeded:
        // the whole service cleanup, including both backing deletes, must abort.
        db.create_collection(EVENTS)
            .validator(doc! { "action": { "$ne": "service.deleted" } })
            .await
            .unwrap();
        assert!(cleanup_public_org_auto_provisions(&db).await.is_err());
        for (collection, id) in [
            (COLLECTION_NAME, &wrong_service_id),
            (USER_ENDPOINTS, &wrong_endpoint_id),
            (USER_API_KEYS, &wrong_key_id),
        ] {
            assert!(
                db.collection::<Document>(collection)
                    .find_one(doc! { "_id": id })
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        assert_eq!(
            db.collection::<Document>(EVENTS)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        db.run_command(doc! { "collMod": EVENTS, "validator": {} })
            .await
            .unwrap();

        context::scope(context::system("unrelated_caller"), async {
            cleanup_public_org_auto_provisions(&db).await.unwrap();
            assert_eq!(context::current().unwrap().actor.id, "unrelated_caller");
        })
        .await;
        cleanup_public_org_auto_provisions(&db)
            .await
            .expect("the second startup sweep is a no-op");
        let events: Vec<ServiceChangeEvent> = db
            .collection::<ServiceChangeEvent>(EVENTS)
            .find(doc! {})
            .sort(doc! { "service_sequence": 1 })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(
            events.len(),
            3,
            "one event for each removal; retries add none"
        );
        assert_eq!(events[0].action, "service.credential_removed");
        assert_eq!(events[1].entity_type, USER_ENDPOINTS);
        assert_eq!(events[2].action, "service.deleted");
        assert!(
            events
                .iter()
                .all(|event| event.service_id == wrong_service_id
                    && event.owner_id == org_id
                    && event.actor.kind == HistoryActorKind::System
                    && event.actor.id == "public_org_auto_provision_cleanup"
                    && event.change_group_id == events[0].change_group_id)
        );
        let serialized = serde_json::to_string(&events).unwrap();
        assert!(!serialized.contains("https://public.example.com"));

        assert!(
            db.collection::<UserService>(COLLECTION_NAME)
                .find_one(doc! { "_id": &wrong_service_id })
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db.collection::<UserEndpoint>(USER_ENDPOINTS)
                .find_one(doc! { "_id": &wrong_endpoint_id })
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db.collection::<Document>(USER_API_KEYS)
                .find_one(doc! { "_id": &wrong_key_id })
                .await
                .unwrap()
                .is_none()
        );
        for id in [
            &personal_service_id,
            &restricted_service_id,
            &explicit_service_id,
        ] {
            assert!(
                db.collection::<UserService>(COLLECTION_NAME)
                    .find_one(doc! { "_id": id })
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        for id in [
            &personal_endpoint_id,
            &restricted_endpoint_id,
            &explicit_endpoint_id,
        ] {
            assert!(
                db.collection::<UserEndpoint>(USER_ENDPOINTS)
                    .find_one(doc! { "_id": id })
                    .await
                    .unwrap()
                    .is_some()
            );
        }
    }

    #[test]
    fn custom_user_agent_validation_rejects_non_ascii_and_del() {
        assert_eq!(
            validate_custom_user_agent_update("  NyxID-Client/1.0  ").unwrap(),
            Some("NyxID-Client/1.0")
        );
        assert_eq!(validate_custom_user_agent_update("   ").unwrap(), None);
        for invalid in [
            "MyApp/1.0 (café)",
            "MyApp/1.0\r\nX-Injected: 1",
            "MyApp/1.0\x7f",
            "MyApp/1.0\0",
        ] {
            assert!(
                matches!(
                    validate_custom_user_agent_update(invalid),
                    Err(AppError::ValidationError(_))
                ),
                "expected ValidationError for {invalid:?}"
            );
        }
    }
}
