//! Live authorization for catalog-held credentials. No credential material leaves
//! this module's callers except through the authorized proxy transport.
use crate::models::org_membership::OrgMembership;
use crate::models::provider_config::{COLLECTION_NAME as PROVIDERS, ProviderConfig};
use futures::TryStreamExt;
use mongodb::bson::doc;
use std::collections::{HashMap, HashSet};

use crate::errors::{AppError, AppResult};
use crate::models::downstream_service::{
    DownstreamService, PlatformKeyAudience, PlatformKeyConfig,
};
use crate::models::service_provider_requirement::{
    COLLECTION_NAME as REQUIREMENTS, ServiceProviderRequirement,
};
use crate::models::user::{COLLECTION_NAME as USERS, User};
use crate::models::user_service::{AUTO_PROVISION_SOURCE, UserService};
use crate::services::org_service;

/// Read-only status for management responses. Old creators encrypted even an
/// absent credential. Decrypt through the version-aware API, never infer usable
/// material from ciphertext length. None means stored material is unreadable.
pub async fn credential_configured(
    keys: &crate::crypto::aes::EncryptionKeys,
    service: &DownstreamService,
) -> Option<bool> {
    if super::catalog_credential_record_service::validate(service).is_err() {
        return None;
    }
    if service.credential_encrypted.is_empty() {
        return Some(false);
    }
    match super::catalog_credential_record_service::bytes(keys, service).await {
        Ok(material) => Some(!material.is_empty()),
        Err(_) => None,
    }
}

pub fn model_only(service: &DownstreamService) -> bool {
    service.platform_key.as_ref().is_some_and(|c| {
        c.purpose != crate::models::downstream_service::PlatformKeyPurpose::Ordinary
    })
}

pub fn require_ordinary_use(service: &DownstreamService) -> AppResult<()> {
    if model_only(service) {
        return Err(AppError::NotFound("Service not found".into()));
    }
    Ok(())
}

pub fn legacy_master_credential(service: &DownstreamService) -> bool {
    !model_only(service)
        && !super::retired_service_service::is_retired(service)
        && service.service_category == "internal"
        && service.auth_method != "none"
        && !service.requires_user_credential
        && service.service_type == "http"
        && !service.credential_encrypted.is_empty()
        && service.provider_config_id.is_none()
}

pub fn legacy_public_master(service: &DownstreamService) -> bool {
    !model_only(service)
        && !super::retired_service_service::is_retired(service)
        && service.visibility == "public"
        && service.service_category == "internal"
        && !matches!(service.auth_method.as_str(), "none" | "token_exchange")
        && !service.requires_user_credential
        && service.service_type == "http"
        && service.is_active
        && !service.credential_encrypted.is_empty()
        && service.provider_config_id.is_none()
}

pub fn has_platform_key(service: &DownstreamService) -> bool {
    PlatformKeyView::from(service).has_platform_key()
}

/// Linked catalog rows can declare `none` while their provider requirement
/// supplies credential injection. Only provider-less rows are truly no-auth.
pub fn no_auth_platform_service(service: &DownstreamService) -> bool {
    service.auth_method == "none" && service.provider_config_id.is_none()
}

/// Only ordinary AI services take the no-auth path during provisioning.
/// Tools keep their own platform credential rules.
pub(super) fn no_auth_platform_ai_service(service: &DownstreamService) -> bool {
    service.offering_kind == crate::models::downstream_service::OfferingKind::AiService
        && no_auth_platform_service(service)
}

/// The exact fields needed for metadata-only platform ACL checks. Listings can
/// project these fields without loading unrelated catalog configuration.
#[derive(serde::Deserialize)]
pub struct PlatformKeyMetadata {
    pub slug: String,
    pub is_active: bool,
    #[serde(default = "http_service_type")]
    pub service_type: String,
    #[serde(default = "public_visibility")]
    pub visibility: String,
    #[serde(default = "connection_category")]
    pub service_category: String,
    pub auth_method: String,
    #[serde(default = "requires_credential")]
    pub requires_user_credential: bool,
    pub provider_config_id: Option<String>,
    pub platform_key: Option<PlatformKeyConfig>,
    /// Computed in the database projection; encrypted bytes never enter discovery.
    pub credential_present: bool,
}

fn http_service_type() -> String {
    "http".into()
}
fn public_visibility() -> String {
    "public".into()
}
fn connection_category() -> String {
    "connection".into()
}
fn requires_credential() -> bool {
    true
}

struct PlatformKeyView<'a> {
    slug: &'a str,
    is_active: bool,
    service_type: &'a str,
    visibility: &'a str,
    service_category: &'a str,
    auth_method: &'a str,
    requires_user_credential: bool,
    provider_config_id: Option<&'a str>,
    platform_key: Option<&'a PlatformKeyConfig>,
    credential_present: bool,
}

impl<'a> From<&'a DownstreamService> for PlatformKeyView<'a> {
    fn from(service: &'a DownstreamService) -> Self {
        Self {
            slug: &service.slug,
            is_active: service.is_active,
            service_type: &service.service_type,
            visibility: &service.visibility,
            service_category: &service.service_category,
            auth_method: &service.auth_method,
            requires_user_credential: service.requires_user_credential,
            provider_config_id: service.provider_config_id.as_deref(),
            platform_key: service.platform_key.as_ref(),
            credential_present: !service.credential_encrypted.is_empty(),
        }
    }
}

impl<'a> From<&'a PlatformKeyMetadata> for PlatformKeyView<'a> {
    fn from(service: &'a PlatformKeyMetadata) -> Self {
        Self {
            slug: &service.slug,
            is_active: service.is_active,
            service_type: &service.service_type,
            visibility: &service.visibility,
            service_category: &service.service_category,
            auth_method: &service.auth_method,
            requires_user_credential: service.requires_user_credential,
            provider_config_id: service.provider_config_id.as_deref(),
            platform_key: service.platform_key.as_ref(),
            credential_present: service.credential_present,
        }
    }
}

impl PlatformKeyView<'_> {
    fn has_platform_key(&self) -> bool {
        if self.service_category == super::retired_service_service::RETIRED_CATEGORY
            || (self.service_category == "internal" && self.slug.starts_with("platform-"))
            || !self.is_active
            || self.service_type != "http"
            || !self.credential_present
        {
            return false;
        }
        match &self.platform_key {
            Some(config) => {
                config.enabled
                    && config.purpose
                        == crate::models::downstream_service::PlatformKeyPurpose::Ordinary
            }
            None => {
                self.visibility == "public"
                    && self.service_category == "internal"
                    && !matches!(self.auth_method, "none" | "token_exchange")
                    && !self.requires_user_credential
                    && self.provider_config_id.is_none()
            }
        }
    }
}

pub fn binding(service: &UserService) -> &str {
    service.credential_binding.as_deref().unwrap_or_else(|| {
        if service.api_key_id.is_none() && service.source.as_deref() == Some(AUTO_PROVISION_SOURCE)
        {
            "platform"
        } else {
            "user"
        }
    })
}

/// One request's active personal/org grants. Never cache across requests: access
/// removal must take effect at the next credential resolution.
pub struct OwnerGrants {
    actor_id: String,
    active_owner_ids: HashSet<String>,
    readable_owner_ids: HashSet<String>,
    org_owner_ids: HashSet<String>,
    memberships: Vec<OrgMembership>,
}

impl OwnerGrants {
    pub async fn load(db: &mongodb::Database, owner_id: &str) -> AppResult<Self> {
        let memberships = org_service::find_active_memberships_with_timeout(db, owner_id).await?;
        Self::from_memberships(db, owner_id, &memberships).await
    }

    /// Listings already need memberships for org rows, including viewers. Keep
    /// that snapshot with the grants so provisioning and rendering can share it.
    pub async fn load_for_listing(db: &mongodb::Database, owner_id: &str) -> AppResult<Self> {
        let memberships = org_service::list_memberships_for_member(db, owner_id, false).await?;
        Self::from_memberships(db, owner_id, &memberships).await
    }

    pub fn readable_owner_ids(&self) -> &HashSet<String> {
        &self.readable_owner_ids
    }

    pub fn memberships(&self) -> &[OrgMembership] {
        &self.memberships
    }

    /// Reuse an existing request membership snapshot (e.g. LLM status).
    pub async fn from_memberships(
        db: &mongodb::Database,
        owner_id: &str,
        memberships: &[OrgMembership],
    ) -> AppResult<Self> {
        Ok(Self::from_memberships_with_actor(db, owner_id, memberships)
            .await?
            .0)
    }

    pub(crate) async fn from_memberships_with_actor(
        db: &mongodb::Database,
        owner_id: &str,
        memberships: &[OrgMembership],
    ) -> AppResult<(Self, Option<User>)> {
        let mut ids = vec![owner_id.to_string()];
        ids.extend(
            memberships
                .iter()
                .filter(|m| m.revoked_at.is_none() && m.member_user_id == owner_id)
                .map(|m| m.org_user_id.clone()),
        );
        let mut owners: Vec<User> = db
            .collection::<User>(USERS)
            .find(doc! { "_id": { "$in": &ids }, "is_active": true })
            .await?
            .try_collect()
            .await?;
        let actor = owners
            .iter()
            .position(|u| u.id == owner_id)
            .map(|i| owners.swap_remove(i));
        let actor_active = actor.is_some();
        let primary_org_id = actor
            .as_ref()
            .and_then(|user| user.primary_org_id.as_deref());
        let mut ordered_memberships = memberships.to_vec();
        ordered_memberships.sort_by(|left, right| {
            let left_is_primary = primary_org_id == Some(left.org_user_id.as_str());
            let right_is_primary = primary_org_id == Some(right.org_user_id.as_str());
            right_is_primary
                .cmp(&left_is_primary)
                .then_with(|| left.created_at.cmp(&right.created_at))
                .then_with(|| left.org_user_id.cmp(&right.org_user_id))
        });
        let owners = owners.iter().chain(actor.iter());
        let org_owner_ids = owners
            .clone()
            .filter(|u| u.user_type.is_org())
            .map(|u| u.id.clone())
            .collect();
        let readable_owner_ids: HashSet<String> = owners
            .filter(|u| actor_active && (u.id == owner_id || u.user_type.is_org()))
            .map(|u| u.id.clone())
            .collect();
        let active_owner_ids = readable_owner_ids
            .iter()
            .filter(|id| {
                id.as_str() == owner_id
                    || memberships.iter().any(|m| {
                        m.org_user_id == **id
                            && m.member_user_id == owner_id
                            && m.revoked_at.is_none()
                            && m.role.can_proxy()
                    })
            })
            .cloned()
            .collect();
        Ok((
            Self {
                actor_id: owner_id.to_string(),
                active_owner_ids,
                readable_owner_ids,
                org_owner_ids,
                memberships: ordered_memberships,
            },
            actor,
        ))
    }

    pub(crate) fn active_owner_ids(&self) -> &HashSet<String> {
        &self.active_owner_ids
    }

    fn permits(&self, owner_id: &str, allowed: &[String]) -> bool {
        self.active_owner_ids.contains(owner_id)
            && allowed.iter().any(|id| {
                id == owner_id || (owner_id == self.actor_id && self.active_owner_ids.contains(id))
            })
    }
}

async fn provider_supports_platform_key(
    db: &mongodb::Database,
    provider_id: Option<&str>,
) -> AppResult<bool> {
    let Some(id) = provider_id else {
        return Ok(true);
    };
    Ok(db
        .collection::<ProviderConfig>(PROVIDERS)
        .find_one(doc! { "_id": id })
        .await?
        .is_some_and(|p| !p.requires_gateway_url && p.apex_profile.is_none()))
}

pub async fn available(
    db: &mongodb::Database,
    service: &DownstreamService,
    owner_id: &str,
) -> AppResult<bool> {
    if !has_platform_key(service) {
        return Ok(false);
    }
    let provider = if let Some(id) = &service.provider_config_id {
        db.collection::<ProviderConfig>(PROVIDERS)
            .find_one(doc! {"_id": id})
            .await?
    } else {
        None
    };
    available_with_provider(db, service, provider.as_ref(), owner_id).await
}

/// Single-entry callers can reuse a provider already loaded for inference discovery.
pub async fn available_with_provider(
    db: &mongodb::Database,
    service: &DownstreamService,
    provider: Option<&ProviderConfig>,
    owner_id: &str,
) -> AppResult<bool> {
    if !has_platform_key(service)
        || service.provider_config_id.as_deref().is_some_and(|id| {
            !provider
                .is_some_and(|p| p.id == id && !p.requires_gateway_url && p.apex_profile.is_none())
        })
    {
        return Ok(false);
    }
    let Some(config) = &service.platform_key else {
        return Ok(true);
    };
    if config.audience == PlatformKeyAudience::Public {
        return Ok(true);
    }
    Ok(OwnerGrants::load(db, owner_id)
        .await?
        .permits(owner_id, &config.allowed_owner_ids))
}

/// Load provider configuration once for a listing/provisioning request, shared
/// across its personal and org owners. Never retain this snapshot across requests.
/// Catalog/status callers reuse their existing targeted provider batch instead.
pub async fn load_providers(db: &mongodb::Database) -> AppResult<HashMap<String, ProviderConfig>> {
    let providers: Vec<ProviderConfig> = db
        .collection::<ProviderConfig>(PROVIDERS)
        .find(doc! {})
        .await?
        .try_collect()
        .await?;
    Ok(providers.into_iter().map(|p| (p.id.clone(), p)).collect())
}

/// Pure authorization against this request's catalog, provider and owner
/// snapshots. A missing/mismatched provider fails closed for linked services.
pub fn available_with_grants(
    service: &DownstreamService,
    provider: Option<&ProviderConfig>,
    owner_id: &str,
    grants: &OwnerGrants,
) -> bool {
    available_view_with_grants(PlatformKeyView::from(service), provider, owner_id, grants)
}

pub fn available_metadata_with_grants(
    service: &PlatformKeyMetadata,
    provider: Option<&ProviderConfig>,
    owner_id: &str,
    grants: &OwnerGrants,
) -> bool {
    available_view_with_grants(PlatformKeyView::from(service), provider, owner_id, grants)
}

fn available_view_with_grants(
    service: PlatformKeyView<'_>,
    provider: Option<&ProviderConfig>,
    owner_id: &str,
    grants: &OwnerGrants,
) -> bool {
    if !service.has_platform_key()
        || service.provider_config_id.is_some_and(|id| {
            !provider
                .is_some_and(|p| p.id == id && !p.requires_gateway_url && p.apex_profile.is_none())
        })
    {
        return false;
    }
    service.platform_key.as_ref().is_none_or(|config| {
        config.audience == PlatformKeyAudience::Public
            || grants.permits(owner_id, &config.allowed_owner_ids)
    })
}

/// Stored keys require direct grants for restricted automatic connections.
/// No-auth AI services use the execution ACL for personal connections only.
pub fn auto_provisionable_with_grants(
    service: &DownstreamService,
    provider: Option<&ProviderConfig>,
    owner_id: &str,
    grants: &OwnerGrants,
) -> bool {
    let Some(config) = &service.platform_key else {
        return false;
    };
    if !grants.active_owner_ids.contains(owner_id) {
        return false;
    }
    if no_auth_platform_ai_service(service) {
        return !grants.org_owner_ids.contains(owner_id)
            && !super::retired_service_service::is_retired(service)
            && no_auth_available_with_grants(service, owner_id, grants);
    }
    let granted = match config.audience {
        PlatformKeyAudience::Public => !grants.org_owner_ids.contains(owner_id),
        PlatformKeyAudience::Restricted => config.allowed_owner_ids.iter().any(|id| id == owner_id),
    };
    granted && available_with_grants(service, provider, owner_id, grants)
}

pub async fn require(
    db: &mongodb::Database,
    service: &DownstreamService,
    owner_id: &str,
) -> AppResult<()> {
    let allowed = if no_auth_platform_service(service) && service.platform_key.is_some() {
        no_auth_available_with_grants(service, owner_id, &OwnerGrants::load(db, owner_id).await?)
    } else {
        available(db, service, owner_id).await?
    };
    if allowed {
        Ok(())
    } else {
        Err(AppError::NotFound(
            "Service is no longer available".to_string(),
        ))
    }
}

pub async fn effective_auth(
    db: &mongodb::Database,
    service: &DownstreamService,
) -> AppResult<(String, String)> {
    let requirement = db
        .collection::<ServiceProviderRequirement>(REQUIREMENTS)
        .find_one(crate::services::provider_link_service::primary_requirement_filter(service))
        .await?;
    auth_from_requirement(service, requirement.as_ref())
}

pub(super) fn auth_from_requirement(
    service: &DownstreamService,
    requirement: Option<&ServiceProviderRequirement>,
) -> AppResult<(String, String)> {
    let auth = super::unified_key_service::derive_effective_auth(service, requirement);
    if auth.0 == "none" {
        return Err(AppError::ValidationError(
            "A platform key requires a credential injection method".to_string(),
        ));
    }
    Ok(auth)
}

pub async fn validate_config(
    db: &mongodb::Database,
    config: &mut PlatformKeyConfig,
    provider_id: Option<&str>,
) -> AppResult<()> {
    if config.purpose != crate::models::downstream_service::PlatformKeyPurpose::Ordinary {
        if config.enabled {
            super::security_readiness_service::require_serving(
                db,
                super::platform_model_service::REGISTRY_READINESS,
            )
            .await?;
        }
        if config.audience != PlatformKeyAudience::Restricted
            || !config.allowed_owner_ids.is_empty()
            || provider_id.is_some()
        {
            return Err(AppError::ValidationError(
                "Model-only catalog records cannot have public/owner grants or provider bindings"
                    .into(),
            ));
        }
    }
    if config.allowed_owner_ids.len() > 1000 {
        return Err(AppError::ValidationError(
            "platform_key allows at most 1000 owners".to_string(),
        ));
    }
    config.allowed_owner_ids.sort();
    config.allowed_owner_ids.dedup();
    if config.enabled && !provider_supports_platform_key(db, provider_id).await? {
        return Err(AppError::ValidationError(
            "Platform keys are unavailable for providers that require a user gateway URL".into(),
        ));
    }
    let invalid_id = config
        .allowed_owner_ids
        .iter()
        .any(|id| uuid::Uuid::parse_str(id).is_err());
    let owners = if config.allowed_owner_ids.is_empty() {
        0
    } else {
        db.collection::<User>(USERS)
            .count_documents(
                doc! { "_id": { "$in": &config.allowed_owner_ids }, "is_active": true },
            )
            .await?
    };
    if invalid_id || owners as usize != config.allowed_owner_ids.len() {
        return Err(AppError::ValidationError(
            "platform_key owner must identify an active person or organization".into(),
        ));
    }
    Ok(())
}

pub fn no_auth_available_with_grants(
    service: &DownstreamService,
    owner_id: &str,
    grants: &OwnerGrants,
) -> bool {
    !model_only(service)
        && service.is_active
        && no_auth_platform_service(service)
        && service.service_type == "http"
        && service.service_category == "internal"
        && service
            .platform_key
            .as_ref()
            .map_or(service.visibility == "public", |config| {
                config.enabled
                    && (config.audience == PlatformKeyAudience::Public
                        || grants.permits(owner_id, &config.allowed_owner_ids))
            })
}

/// Validate the closed catalog shape on both create and every effective update.
/// Ordinary rows are untouched; model records cannot be repurposed as OIDC or
/// generic forwarding services by a legacy form or alternate catalog writer.
pub fn validate_model_purpose(service: &DownstreamService) -> AppResult<()> {
    use crate::models::downstream_service::PlatformKeyPurpose;
    let purpose = service
        .platform_key
        .as_ref()
        .map(|c| c.purpose)
        .unwrap_or_default();
    if purpose == PlatformKeyPurpose::Ordinary {
        return Ok(());
    }
    if service.platform_key.as_ref().is_some_and(|config| {
        config.audience != PlatformKeyAudience::Restricted || !config.allowed_owner_ids.is_empty()
    }) {
        return Err(AppError::ValidationError(
            "Model-only records cannot have public or owner grants".into(),
        ));
    }
    if service.service_type != "http"
        || service.provider_config_id.is_some()
        || !service.destination_targets.is_empty()
        || service.forward_access_token
        || service.inject_delegation_token
        || service.identity_propagation_mode != "none"
        || !service.anonymous_endpoints.is_empty()
        || service.token_exchange_config.is_some()
    {
        return Err(AppError::ValidationError(
            "Model-only records cannot enable generic forwarding, identity or anonymous access"
                .into(),
        ));
    }
    match purpose {
        PlatformKeyPurpose::ModelRoute
            if service.visibility != "private"
                || !matches!(service.auth_method.as_str(), "bearer" | "header")
                || service.requires_user_credential =>
        {
            Err(AppError::ValidationError(
                "Model routes require a private catalog master credential".into(),
            ))
        }
        PlatformKeyPurpose::ModelOffering
            if service.auth_method != "none" || !service.credential_encrypted.is_empty() =>
        {
            Err(AppError::ValidationError(
                "Model offerings cannot hold credentials".into(),
            ))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests;
