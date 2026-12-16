use std::collections::HashMap;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::TryStreamExt;
use mongodb::bson::doc;

use super::ownership_transfer_service::{catalog_owner, catalog_owner_filter};
use crate::crypto::aes::EncryptionKeys;
use crate::errors::{AppError, AppResult};
use crate::models::downstream_service::{
    COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService, OfferingKind,
};
#[cfg(test)]
use crate::models::org_membership::OrgMembership;
use crate::models::provider_config::{COLLECTION_NAME as PROVIDER_CONFIGS, ProviderConfig};
use crate::models::service_billing::ServiceBilling;
use crate::models::service_provider_requirement::{
    COLLECTION_NAME as SERVICE_PROVIDER_REQUIREMENTS, ServiceProviderRequirement,
};
use crate::models::user::{COLLECTION_NAME as USERS, User};
use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
use crate::services::{org_service, role_service};

/// A catalog entry combining DownstreamService + ProviderConfig info.
pub struct CatalogEntry {
    pub offering_kind: crate::models::downstream_service::OfferingKind,
    pub topics: Vec<String>,
    pub supplier: Option<String>,
    pub import_source: Option<crate::models::downstream_service::CatalogImportSource>,

    pub slug: String,
    pub name: String,
    pub description: Option<String>,
    pub base_url: String,
    pub auth_method: String,
    pub auth_key_name: String,
    pub provider_config_id: Option<String>,
    pub provider_type: Option<String>,
    pub revokes_grant: Option<bool>,
    pub revocation_effect_scope: Option<String>,
    pub requires_gateway_url: bool,
    pub api_key_instructions: Option<String>,
    pub api_key_url: Option<String>,
    pub icon_url: Option<String>,
    pub documentation_url: Option<String>,
    pub credential_mode: Option<String>,
    // SSH fields
    pub service_type: String,
    pub ssh_host: Option<String>,
    pub ssh_port: Option<u16>,
    pub ssh_ca_public_key: Option<String>,
    pub ssh_allowed_principals: Option<Vec<String>>,
    pub ssh_certificate_ttl_minutes: Option<u32>,
    // OAuth config fields (for node-native OAuth)
    pub authorization_url: Option<String>,
    pub token_url: Option<String>,
    pub device_code_url: Option<String>,
    pub device_verification_url: Option<String>,
    pub device_token_url: Option<String>,
    pub default_scopes: Option<Vec<String>>,
    pub supports_oauth_scopes: bool,
    /// Curated menu of notable available scopes for this provider (NyxID#917),
    /// keyed off the provider slug via `scope_catalog::for_provider`. `None`
    /// for providers with no curated catalog. The connect UIs render these as
    /// selectable pills alongside a free-form custom-scope field.
    pub scope_catalog: Option<Vec<crate::services::scope_catalog::ScopeCatalogEntry>>,
    /// How safely granted scopes can be removed from an existing connection to
    /// this provider (drives the Permissions panel). `None` for non-OAuth
    /// catalog entries (no provider).
    pub scope_removal: Option<crate::services::scope_catalog::ScopeRemoval>,
    pub supports_pkce: bool,
    pub device_code_format: Option<String>,
    pub token_endpoint_auth_method: Option<String>,
    pub token_request_encoding: Option<String>,
    pub oauth_request_headers: HashMap<String, String>,
    pub extra_auth_params: Option<HashMap<String, String>>,
    pub oauth_client_id: Option<String>,
    pub client_id_param_name: Option<String>,
    /// Whether the platform ships OAuth app credentials for this provider
    /// (client_id + secret for confidential `oauth2`, client_id only for public
    /// PKCE or `device_code`; via `provider_has_admin_oauth_credentials`). Drives the
    /// one-click connect path for `credential_mode` "both"/"admin". Presence
    /// of ciphertext only -- not proof the flow works end-to-end.
    pub has_platform_oauth_credentials: bool,
    /// Scopes the shared platform OAuth app is permitted to request
    /// (`scope_catalog::platform_scope_allowlist`). `None` when no platform
    /// allowlist is curated. The connect UI uses this to disable non-grantable
    /// scope pills on the platform path (rest route to "use your own app"),
    /// instead of letting the user select a scope the backend will reject.
    pub platform_scope_allowlist: Option<Vec<String>>,
    /// Whether this catalog entry needs credential setup instead of direct no-auth access.
    pub requires_credential: bool,
    // --- Rich metadata for AI agent discovery ---
    pub openapi_spec_url: Option<String>,
    pub asyncapi_spec_url: Option<String>,
    pub homepage_url: Option<String>,
    pub repository_url: Option<String>,
    pub issues_url: Option<String>,
    pub capabilities: Option<crate::services::inference_service::ServiceCapabilitiesView>,
    pub billing: Option<ServiceBilling>,
    pub inference: Option<super::inference_service::InferenceView>,
    pub platform_key: super::inference_service::PlatformKeyView,
    pub byok_pricing: Option<super::inference_service::LanePricingView>,
    pub auth_notes: Option<String>,
    pub known_limitations: Option<String>,
    pub required_permissions: Option<Vec<String>>,
    pub examples_url: Option<String>,
    pub recommended_skills: Option<Vec<String>>,
    pub recommended_skill_refs: Option<Vec<crate::models::catalog_skill_revision::SkillReference>>,
    pub skills_revision: i64,
    pub skills_manifest_digest: String,
    /// Declared credential fields for `token_exchange` services. When set,
    /// clients should render one input per field (text vs password per the
    /// `secret` flag) and compose a JSON object from the values before
    /// submitting. The full `TokenExchangeConfig` stays server-side --
    /// clients never see the endpoint URL, request template, or injection
    /// format, only what to collect from the user.
    pub token_exchange_credential_fields:
        Option<Vec<crate::models::downstream_service::CredentialFieldSpec>>,
    /// Admin-configured default HTTP headers declared on the catalog
    /// `DownstreamService`. Exposed read-only so the per-user AI Services
    /// UI can show catalog inheritance next to the user's overrides
    /// (NyxID#356). `None` when the catalog entry has no defaults.
    pub default_request_headers:
        Option<Vec<crate::models::default_request_header::DefaultRequestHeader>>,
}

fn build_catalog_entry(
    svc: DownstreamService,
    provider: Option<&ProviderConfig>,
    spr: Option<&ServiceProviderRequirement>,
    oauth_client_id: Option<String>,
    platform_secret_present: bool,
    platform_available: bool,
) -> CatalogEntry {
    // A service requires a credential if:
    // 1. It requires per-user credentials (connection services), OR
    // 2. It has an actual auth method (not "none"), OR
    // 3. It has auth_method "none" but an SPR exists (uses master credentials)
    let requires_credential =
        svc.requires_user_credential || svc.auth_method != "none" || spr.is_some();
    let platform_client_id_present = oauth_client_id.is_some();
    let skills_manifest_digest = crate::services::catalog_skill_service::manifest_digest(
        &crate::services::catalog_skill_service::state(&svc),
    );
    let google_product = provider
        .filter(|p| p.slug == "google")
        .and_then(|_| super::google_workspace::GoogleProduct::from_slug(&svc.slug));
    let apex_resource = provider
        .and_then(|p| p.apex_profile.as_ref())
        .and_then(|p| p.resources.iter().find(|r| r.catalog_service_id == svc.id));
    let default_scopes = apex_resource.map(|r| r.default_scopes.clone()).or_else(|| {
        google_product
            .map(|p| p.default_scopes())
            .or_else(|| provider.and_then(|p| p.default_scopes.clone()))
    });
    let mut scope_catalog = provider.and_then(|p| super::scope_catalog::for_provider(&p.slug));
    if let Some(resource) = apex_resource {
        scope_catalog = Some(
            resource
                .allowed_scopes
                .iter()
                .map(|scope| super::scope_catalog::ScopeCatalogEntry {
                    scope: scope.clone(),
                    label: scope.clone(),
                    description: "Approved managed APEX application scope".into(),
                    sensitive: false,
                    required: resource.default_scopes.contains(scope),
                })
                .collect(),
        );
    }
    if let (Some(product), Some(catalog)) = (google_product, scope_catalog.as_mut()) {
        let allowed = product.allowed_scopes();
        catalog.retain(|entry| allowed.contains(&entry.scope));
    }
    let capabilities = super::inference_service::capabilities(&svc);
    let inference =
        super::inference_service::view(&svc, provider.map(|p| p.slug.as_str()), platform_available);
    let platform_key = super::inference_service::PlatformKeyView {
        available: platform_available,
        pricing: svc
            .billing
            .as_ref()
            .and_then(|b| b.platform_key_pricing.as_ref())
            .map(Into::into),
    };
    let byok_pricing = svc
        .billing
        .as_ref()
        .and_then(|b| b.byok_pricing.as_ref())
        .map(Into::into);
    // Computed before the literal moves fields out of `svc`.
    let icon_url = catalog_icon_url(&svc, provider);
    CatalogEntry {
        offering_kind: svc.offering_kind,
        topics: svc.topics,
        supplier: svc.supplier,
        import_source: svc.import_source,
        inference,
        platform_key,
        byok_pricing,
        service_type: svc.service_type,
        ssh_host: svc.ssh_config.as_ref().map(|c| c.host.clone()),
        ssh_port: svc.ssh_config.as_ref().map(|c| c.port),
        ssh_ca_public_key: svc
            .ssh_config
            .as_ref()
            .and_then(|c| c.ca_public_key.clone()),
        ssh_allowed_principals: svc
            .ssh_config
            .as_ref()
            .map(|c| c.allowed_principals.clone()),
        ssh_certificate_ttl_minutes: svc.ssh_config.as_ref().map(|c| c.certificate_ttl_minutes),
        slug: svc.slug,
        name: svc.name,
        description: svc.description,
        base_url: svc.base_url,
        // For internal services (auth_method="none"), resolve actual injection
        // from ServiceProviderRequirement (e.g., bearer/Authorization, header/x-api-key, query/key)
        auth_method: if svc.auth_method == "none" {
            spr.map(|r| r.injection_method.clone())
                .unwrap_or_else(|| svc.auth_method)
        } else {
            svc.auth_method
        },
        auth_key_name: if svc.auth_key_name.is_empty() {
            spr.and_then(|r| r.injection_key.clone())
                .unwrap_or_else(|| "Authorization".to_string())
        } else {
            svc.auth_key_name
        },
        provider_config_id: provider.map(|p| p.id.clone()),
        provider_type: provider.map(|p| p.provider_type.clone()),
        revokes_grant: provider
            .and_then(crate::services::oauth_revocation::effective_revocation)
            .map(|config| crate::services::oauth_revocation::grant_capable(&config)),
        revocation_effect_scope: provider
            .and_then(crate::services::oauth_revocation::effective_revocation)
            .and_then(|config| crate::services::oauth_revocation::effect_scope_name(&config))
            .map(str::to_owned),
        requires_gateway_url: provider.is_some_and(|p| p.requires_gateway_url),
        api_key_instructions: provider.and_then(|p| p.api_key_instructions.clone()),
        api_key_url: provider.and_then(|p| p.api_key_url.clone()),
        icon_url,
        documentation_url: provider.and_then(|p| p.documentation_url.clone()),
        credential_mode: provider.map(|p| p.credential_mode.clone()),
        // OAuth config
        authorization_url: provider.and_then(|p| p.authorization_url.clone()),
        token_url: provider.and_then(|p| p.token_url.clone()),
        device_code_url: provider.and_then(|p| p.device_code_url.clone()),
        device_verification_url: provider.and_then(|p| p.device_verification_url.clone()),
        device_token_url: provider.and_then(|p| p.device_token_url.clone()),
        default_scopes,
        supports_oauth_scopes: provider.is_none_or(|p| p.supports_oauth_scopes),
        scope_catalog,
        scope_removal: provider
            .map(|p| crate::services::scope_catalog::removal_capability(&p.slug)),
        supports_pkce: provider.is_some_and(|p| p.supports_pkce),
        device_code_format: provider.map(|p| p.device_code_format.clone()),
        token_endpoint_auth_method: provider.map(|p| p.token_endpoint_auth_method.clone()),
        token_request_encoding: provider.and_then(|p| p.token_request_encoding.clone()),
        oauth_request_headers: provider
            .map(|p| {
                p.oauth_request_headers
                    .iter()
                    .filter(|(name, value)| {
                        crate::models::provider_config::is_public_oauth_header(name, value)
                    })
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect()
            })
            .unwrap_or_default(),
        extra_auth_params: provider.and_then(|p| p.extra_auth_params.clone()),
        oauth_client_id,
        client_id_param_name: provider.and_then(|p| p.client_id_param_name.clone()),
        has_platform_oauth_credentials: provider.is_some_and(|p| {
            crate::services::user_credentials_service::provider_has_admin_oauth_credentials(p)
                // Belt-and-braces on top of the write-path validation (which
                // rejects empty credentials): a legacy oauth2 row whose stored
                // client_id decrypts to empty must not advertise one-click.
                // `oauth_client_id` is the already-decrypted value for
                // admin/both modes and maps empty -> None; `user` mode never
                // decrypts it, but never shows the managed card either.
                // Confidential oauth2 requires a non-empty decrypted ID and
                // secret; explicit public PKCE requires only the ID.
                // `user` mode never shows the managed card.
                && (p.provider_type != "oauth2"
                    || p.credential_mode == "user"
                    || (platform_client_id_present && (platform_secret_present || p.apex_profile.is_some() || super::oauth_flow::is_public_oauth_client(p))))
        }),
        platform_scope_allowlist: apex_resource.map(|r|r.allowed_scopes.clone()).or_else(||google_product.map(|p| p.allowed_scopes()).or_else(|| {
            provider.and_then(|p| {
                crate::services::scope_catalog::platform_scope_allowlist(&p.slug)
                    .map(|scopes| scopes.iter().map(|s| (*s).to_string()).collect())
            })
        })),
        requires_credential,
        openapi_spec_url: svc.openapi_spec_url,
        asyncapi_spec_url: svc.asyncapi_spec_url,
        homepage_url: svc.homepage_url,
        repository_url: svc.repository_url,
        issues_url: svc.issues_url,
        capabilities,
        billing: svc.billing,
        auth_notes: svc.auth_notes,
        known_limitations: svc.known_limitations,
        required_permissions: svc.required_permissions,
        examples_url: svc.examples_url,
        recommended_skills: svc.recommended_skills,
        recommended_skill_refs: svc.recommended_skill_refs,
        skills_revision: svc.skills_revision,
        skills_manifest_digest,
        token_exchange_credential_fields: svc.token_exchange_config.map(|c| c.credential_fields),
        default_request_headers: None,
    }
}

/// The icon a catalog service displays: a Tool offering's own icon, otherwise
/// its provider's icon. Connection views reuse it as the fallback below a
/// per-connection override.
pub(crate) fn catalog_icon_url(
    svc: &DownstreamService,
    provider: Option<&ProviderConfig>,
) -> Option<String> {
    if svc.offering_kind == crate::models::downstream_service::OfferingKind::Tool {
        svc.icon_url.clone()
    } else {
        provider.and_then(|p| p.icon_url.clone())
    }
}

async fn decrypt_provider_client_id(
    provider: &ProviderConfig,
    encryption_keys: &EncryptionKeys,
) -> AppResult<Option<String>> {
    let Some(encrypted) = provider.client_id_encrypted.as_ref() else {
        return Ok(None);
    };

    let decrypted = super::credential_record_service::CredentialRecord::provider(provider)
        .decrypt(encryption_keys, "client_id_encrypted", encrypted)
        .await?;
    let client_id = std::str::from_utf8(&decrypted)
        .map_err(|_| AppError::Internal("Failed to decode provider client_id".to_string()))?;
    // Whitespace-only counts as absent so a malformed legacy row never
    // advertises a one-click app or builds a broken authorize URL.
    if client_id.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(client_id.to_owned()))
    }
}

/// Whether the provider's stored platform client_secret decrypts to a
/// non-empty (trimmed) value. Complements `decrypt_provider_client_id`: a
/// pre-B5 legacy row could hold a real client_id but an encrypted empty
/// secret, which would break token exchange -- so the managed-card gate must
/// require BOTH to be genuinely present, not merely ciphertext-present.
async fn provider_platform_secret_nonempty(
    provider: &ProviderConfig,
    encryption_keys: &EncryptionKeys,
) -> AppResult<bool> {
    let Some(encrypted) = provider.client_secret_encrypted.as_ref() else {
        return Ok(false);
    };
    let decrypted = super::credential_record_service::CredentialRecord::provider(provider)
        .decrypt(encryption_keys, "client_secret_encrypted", encrypted)
        .await?;
    let secret = std::str::from_utf8(&decrypted)
        .map_err(|_| AppError::Internal("Failed to decode provider client_secret".to_string()))?;
    Ok(!secret.trim().is_empty())
}

/// MongoDB filter for visibility that hides private services from non-owners.
/// Public services and legacy documents without a visibility field are visible to all.
pub(crate) fn visibility_filter(user_id: &str, owner_ids: &[&str]) -> mongodb::bson::Document {
    doc! {
        "platform_key.purpose": {"$nin":["model_route","model_offering"]},
        "$or": [
            { "visibility": { "$ne": "private" } },
            { "visibility": { "$exists": false } },
            { "$and": [{ "visibility": "private" }, catalog_owner_filter(user_id)] },
            { "owner_user_id": { "$in": owner_ids } },
            { "platform_key.enabled": true },
        ],
    }
}

/// MongoDB filter for service_category that handles legacy documents
/// created before the field was added (defaults to "connection").
fn legacy_service_category_filter(categories: &[&str]) -> mongodb::bson::Document {
    doc! {
        "$or": categories.iter().map(|c| doc! { "service_category": c }).chain(
            std::iter::once(doc! { "service_category": { "$exists": false } })
        ).collect::<Vec<_>>(),
    }
}

#[derive(Default, serde::Deserialize, utoipa::IntoParams)]
pub struct CatalogListQuery {
    pub offering_kind: Option<OfferingKind>,
    /// Include all active services, including system services and tools.
    #[serde(default)]
    pub include_all: bool,
    /// Page size. Without limit or cursor the response is unpaged.
    #[param(minimum = 1, maximum = 60)]
    pub limit: Option<u32>,
    /// Opaque next_cursor from the previous response with the same filters.
    pub cursor: Option<String>,
    /// Literal case-insensitive substring of name, slug, category or description.
    /// At most 100 characters after trimming.
    pub q: Option<String>,
    /// Up to 24 comma-separated exact catalog slugs.
    pub slugs: Option<String>,
    /// Only model providers for the assistant picker.
    #[serde(default)]
    pub models_only: bool,
}

pub struct CatalogPage {
    pub entries: Vec<CatalogEntry>,
    pub next_cursor: Option<String>,
}

impl CatalogListQuery {
    pub fn search(&self) -> Option<&str> {
        self.q.as_deref().map(str::trim).filter(|q| !q.is_empty())
    }

    fn filter(&self) -> AppResult<mongodb::bson::Document> {
        let tools = self.offering_kind == Some(OfferingKind::Tool);
        let mut clauses = vec![catalog_filter(self.include_all || tools)];
        if !self.include_all {
            clauses.push(if tools {
                doc! { "offering_kind": "tool" }
            } else {
                doc! { "offering_kind": { "$ne": "tool" } }
            });
        }
        if let Some(q) = self.search() {
            if q.chars().count() > 100 || q.contains('\0') {
                return Err(AppError::BadRequest("Invalid catalog search".into()));
            }
            let literal = regex::escape(q);
            let mut fields = ["name", "slug", "description", "service_category"]
                .map(|field| doc! { (field): { "$regex": &literal, "$options": "i" } })
                .to_vec();
            if "connection".contains(&q.to_lowercase()) {
                fields.push(doc! { "service_category": { "$exists": false } });
            }
            clauses.push(doc! { "$or": fields });
        }
        if let Some(slugs) = &self.slugs {
            let values: Vec<_> = slugs.split(',').collect();
            if values.len() > 24 || values.iter().any(|slug| slug.is_empty()) {
                return Err(AppError::BadRequest(
                    "Expected 1 to 24 catalog slugs".into(),
                ));
            }
            clauses.push(doc! { "slug": { "$in": values } });
        }
        if self.models_only {
            clauses.push(doc! { "$or": [{"inference": {"$ne": null}}, {"slug": "chrono-llm"}] });
        }
        if let Some(cursor) = &self.cursor {
            let (name, id) = URL_SAFE_NO_PAD
                .decode(cursor)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<(String, String)>(&bytes).ok())
                .filter(|(_, id)| !id.is_empty())
                .ok_or_else(|| AppError::BadRequest("Invalid catalog cursor".into()))?;
            clauses.push(doc! { "$or": [
                {"name": {"$gt": &name}},
                {"name": &name, "_id": {"$gt": id}},
            ] });
        }
        Ok(doc! {"$and": clauses})
    }
}

pub async fn browse_catalog(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    query: &CatalogListQuery,
) -> AppResult<CatalogPage> {
    let limit = query.limit.or(query.cursor.as_ref().map(|_| 24));
    if limit.is_some_and(|n| !(1..=60).contains(&n)) {
        return Err(AppError::BadRequest(
            "Catalog limit must be between 1 and 60".into(),
        ));
    }
    list_catalog_filtered(db, encryption_keys, user_id, query.filter()?, limit).await
}

fn catalog_filter(include_all: bool) -> mongodb::bson::Document {
    let mut clauses = vec![
        legacy_service_category_filter(&["connection", "internal"]),
        doc! {
            "$nor": [
                { "service_category": "internal", "slug": { "$regex": "^platform-" } },
                { "service_category": super::retired_service_service::RETIRED_CATEGORY },
            ],
        },
    ];
    if !include_all {
        clauses.push(doc! {
            "service_type": "http",
            "$or": [
                { "requires_user_credential": true },
                { "requires_user_credential": { "$exists": false } },
                { "provider_config_id": { "$ne": null } },
                { "platform_key.enabled": true },
            ],
        });
    }
    doc! { "is_active": true, "$and": clauses }
}

/// List catalog entries available for user key creation.
/// Filters to connection-category + provider-linked services.
///
/// Enforces visibility: private services are only visible to their
/// creator (admin overrides happen at the handler layer if needed).
/// Without this filter, the response would include
/// `default_request_headers` and other metadata for private services,
/// which the slug endpoint already restricts — the list path used to
/// undo that restriction.
#[cfg(test)]
pub async fn list_catalog(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
) -> AppResult<Vec<CatalogEntry>> {
    Ok(
        list_catalog_filtered(db, encryption_keys, user_id, catalog_filter(false), None)
            .await?
            .entries,
    )
}

/// A public discovery entry whose slug may be included in diagnostic metadata.
/// Mirrors `list_catalog_all`; `shutdown_public_catalog_listing_parity` checks
/// the real discovery response. Explicit owners are excluded even though public
/// owned rows can be listed. Creator attribution does not affect discovery.
pub(crate) fn is_public_unowned_discovery_entry(service: &DownstreamService) -> bool {
    service.visibility == "public"
        && service.owner_user_id.is_none()
        && service.is_active
        && matches!(service.service_category.as_str(), "connection" | "internal")
        && !(service.service_category == "internal" && service.slug.starts_with("platform-"))
        && !super::platform_key_service::model_only(service)
}

/// List ALL active catalog entries for discovery (includes system services without auth).
/// Enforces visibility: private services only visible to their creator.
pub async fn list_catalog_all(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
) -> AppResult<Vec<CatalogEntry>> {
    Ok(
        list_catalog_filtered(db, encryption_keys, user_id, catalog_filter(true), None)
            .await?
            .entries,
    )
}

async fn list_catalog_filtered(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    filter: mongodb::bson::Document,
    limit: Option<u32>,
) -> AppResult<CatalogPage> {
    let grants = super::platform_key_service::OwnerGrants::load_for_listing(db, user_id).await?;
    let owner_ids: Vec<&str> = grants
        .readable_owner_ids()
        .iter()
        .map(String::as_str)
        .collect();
    let visible = visibility_filter(user_id, &owner_ids);
    let needs_grant = |svc: &DownstreamService| {
        svc.visibility == "private"
            && catalog_owner(svc) != user_id
            && !grants.readable_owner_ids().contains(catalog_owner(svc))
    };

    // A private platform row may still be denied by the provider or owner ACL.
    // Read through one extra *unconditional* match so those holes can never
    // truncate a page, while keeping a single provider batch for the request.
    let collection = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
    let find = collection
        .find(doc! { "$and": [filter, visible] })
        .projection(doc! {
            "proxy_operation_policy": 0, "ws_frame_injections": 0, "anonymous_endpoints": 0,
            "credential_verification": 0, "ssh_config.ca_private_key_encrypted": 0,
        })
        .sort(doc! { "name": 1, "_id": 1 });
    let mut cursor = if let Some(n) = limit {
        find.batch_size(n + 1).await?
    } else {
        find.await?
    };
    let mut services = Vec::new();
    let mut certain = 0;
    while let Some(svc) = cursor.try_next().await? {
        if !needs_grant(&svc) {
            certain += 1;
        }
        services.push(svc);
        if limit.is_some_and(|n| certain > n) {
            break;
        }
    }

    let provider_ids: Vec<&str> = services
        .iter()
        .filter_map(|s| s.provider_config_id.as_deref())
        .collect();
    let providers: HashMap<String, ProviderConfig> = if provider_ids.is_empty() {
        HashMap::new()
    } else {
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .find(doc! { "_id": { "$in": &provider_ids } })
            .await?
            .map_ok(|p| (p.id.clone(), p))
            .try_collect()
            .await?
    };
    let mut page: Vec<(DownstreamService, Option<&ProviderConfig>, bool)> = Vec::new();
    let mut next_cursor = None;
    for svc in services {
        let provider = svc
            .provider_config_id
            .as_ref()
            .and_then(|id| providers.get(id));
        let available =
            super::platform_key_service::available_with_grants(&svc, provider, user_id, &grants);
        if needs_grant(&svc) && !available {
            continue;
        }
        if limit.is_some_and(|n| page.len() == n as usize) {
            let (last, _, _) = page.last().expect("nonzero page size");
            next_cursor =
                Some(URL_SAFE_NO_PAD.encode(serde_json::json!([last.name, last.id]).to_string()));
            break;
        }
        page.push((svc, provider, available));
    }

    let svc_ids: Vec<&str> = page.iter().map(|(s, _, _)| s.id.as_str()).collect();
    let mut requirements: HashMap<String, Vec<ServiceProviderRequirement>> = HashMap::new();
    if !svc_ids.is_empty() {
        let mut rows = db
            .collection::<ServiceProviderRequirement>(SERVICE_PROVIDER_REQUIREMENTS)
            .find(doc! { "service_id": { "$in": &svc_ids } })
            .await?;
        while let Some(row) = rows.try_next().await? {
            requirements
                .entry(row.service_id.clone())
                .or_default()
                .push(row);
        }
    }

    // Sibling services can share a provider. Reuse only its public client ID
    // and secret-presence bit, never decrypted secrets or cross-request state.
    let mut oauth = HashMap::new();
    let mut resolved_entries = Vec::with_capacity(page.len());
    for (svc, provider, available) in page {
        let spr = requirements.get(&svc.id).and_then(|rows| {
            rows.iter().find(|r| {
                svc.provider_config_id
                    .as_deref()
                    .is_none_or(|id| id == r.provider_config_id)
            })
        });
        let (oauth_client_id, platform_secret_present) =
            if let Some(p) = provider.filter(|p| p.credential_mode != "user") {
                let info = match oauth.entry(&p.id) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let client_id = decrypt_provider_client_id(p, encryption_keys).await?;
                        let has_secret = p.provider_type == "oauth2"
                            && provider_platform_secret_nonempty(p, encryption_keys).await?;
                        entry.insert((client_id, has_secret))
                    }
                };
                info.clone()
            } else {
                (None, false)
            };
        let headers = super::default_header_service::management(
            Some(encryption_keys),
            crate::models::downstream_service::COLLECTION_NAME,
            &svc.id,
            super::ownership_transfer_service::catalog_owner(&svc),
            svc.default_request_headers.as_deref(),
        )
        .await?;
        let mut entry = build_catalog_entry(
            svc,
            provider,
            spr,
            oauth_client_id,
            platform_secret_present,
            available,
        );
        entry.default_request_headers = headers;
        resolved_entries.push(entry);
    }

    Ok(CatalogPage {
        entries: resolved_entries,
        next_cursor,
    })
}

/// Look up the catalog entry's `required_permissions` list by id.
///
/// Returns an empty `Vec` when the catalog row is missing, has the field
/// unset, or the lookup fails. No visibility check is needed: callers
/// already hold the `catalog_service_id` via their own `UserService`
/// row, which is itself how access is granted to the underlying catalog
/// entry. Used by `handlers/keys.rs` to derive the Lark / Feishu
/// permission setup deep link without reaching directly into the
/// `DownstreamService` collection.
pub async fn get_required_permissions(
    db: &mongodb::Database,
    catalog_service_id: &str,
) -> Vec<String> {
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": catalog_service_id })
        .await
        .ok()
        .flatten()
        .and_then(|svc| svc.required_permissions)
        .unwrap_or_default()
}

/// Get the raw DownstreamService by slug (lightweight, no provider/encryption lookup).
///
/// Enforces the same layered visibility rules as `get_catalog_entry`:
/// public services are readable by everyone; private services are
/// readable by the creator, admins, or any user with an active
/// `UserService` (personal or org-owned, membership-scoped) referencing
/// the service. Without this alignment, endpoint-discovery via
/// `/catalog/{slug}/endpoints` would return 404 for private rows that
/// the same caller can access on the parent `/catalog/{slug}`.
pub async fn get_downstream_service_by_slug(
    db: &mongodb::Database,
    slug: &str,
    user_id: &str,
) -> AppResult<DownstreamService> {
    let svc = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "slug": slug, "is_active": true })
        .await?
        .ok_or_else(|| AppError::NotFound("Catalog entry not found".to_string()))?;

    if crate::services::retired_service_service::is_retired(&svc) {
        return Err(AppError::NotFound("Catalog entry not found".to_string()));
    }

    enforce_catalog_read_access(db, user_id, &svc).await?;

    Ok(svc)
}

/// Enforce the layered catalog-read access check for a loaded
/// `DownstreamService`. Returns `Err(NotFound)` (with the same shape as
/// a missing slug) when the caller is not permitted to read the entry.
///
/// Callers are responsible for loading `svc` first; both
/// `get_catalog_entry` and `get_downstream_service_by_slug` use this
/// helper so their visibility rules cannot drift.
pub(crate) async fn enforce_catalog_read_access(
    db: &mongodb::Database,
    user_id: &str,
    svc: &DownstreamService,
) -> AppResult<()> {
    if super::platform_key_service::model_only(svc) {
        // The dedicated first-party admin surface owns private model records.
        // Ordinary catalog readers carry no such authenticated purpose.
        return Err(AppError::NotFound("Catalog entry not found".into()));
    }
    if svc.visibility != "private"
        || catalog_owner(svc) == user_id
        || super::platform_key_service::available(db, svc, user_id).await?
    {
        return Ok(());
    }
    if svc.owner_user_id.is_some()
        && super::platform_key_service::OwnerGrants::load_for_listing(db, user_id)
            .await?
            .readable_owner_ids()
            .contains(catalog_owner(svc))
    {
        return Ok(());
    }
    let is_admin = match db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": user_id })
        .await?
    {
        Some(user) => role_service::resolve_platform_role(db, &user)
            .await?
            .is_admin(),
        None => false,
    };
    let has_active_user_service = if is_admin {
        false
    } else {
        has_active_user_service_for_catalog(db, user_id, &svc.id).await?
    };
    if !caller_may_read_catalog_entry(
        &svc.visibility,
        catalog_owner(svc),
        user_id,
        is_admin,
        has_active_user_service,
    ) {
        return Err(AppError::NotFound("Catalog entry not found".to_string()));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CatalogUse {
    Connection,
    SshCertificate,
}

/// Authorize against the current catalog owner or a live grant. Membership
/// scopes name the owner's concrete connections, including on a slug lookup.
pub(crate) fn require_catalog_use<'a>(
    db: &'a mongodb::Database,
    actor: &'a str,
    service: &'a DownstreamService,
    purpose: CatalogUse,
) -> futures::future::BoxFuture<'a, AppResult<()>> {
    Box::pin(async move {
        let missing = || AppError::NotFound("Catalog entry not found".into());
        if super::platform_key_service::model_only(service)
            || super::retired_service_service::is_retired(service)
        {
            return Err(missing());
        }
        let owner = catalog_owner(service);
        if actor == owner || (purpose == CatalogUse::Connection && service.visibility == "public") {
            return Ok(());
        }

        let access = org_service::resolve_owner_access(db, actor, owner).await?;
        let org_scope = match access {
            org_service::OwnerAccess::AsOrgAdmin {
                allowed_service_ids,
                ..
            } => Some((allowed_service_ids, true)),
            org_service::OwnerAccess::AsOrgMember {
                role,
                allowed_service_ids,
                ..
            } if role.can_proxy() => Some((allowed_service_ids, false)),
            _ => None,
        };
        if let Some((scope, admin)) = org_scope {
            let active_org = db
                .collection::<User>(USERS)
                .count_documents(doc! {"_id":owner, "is_active":true})
                .await?
                != 0;
            if active_org {
                let rows = super::service_history::collection::<mongodb::bson::Document>(
                    db,
                    USER_SERVICES,
                );
                let owner_rows =
                    doc! {"user_id":owner, "catalog_service_id":&service.id, "is_active":true};
                let mut allowed = owner_rows.clone();
                if let Some(ids) = &scope {
                    allowed.insert("_id", doc! {"$in":ids});
                }
                if !admin {
                    allowed.insert("admin_only", doc! {"$ne":true});
                }
                if rows
                    .find_one(allowed)
                    .projection(doc! {"_id":1})
                    .await?
                    .is_some()
                    || (scope.is_none()
                        && rows
                            .find_one(owner_rows)
                            .projection(doc! {"_id":1})
                            .await?
                            .is_none())
                {
                    return Ok(());
                }
            }
        }
        if service.platform_key.is_some() {
            match super::platform_key_service::require(db, service, actor).await {
                Ok(()) => return Ok(()),
                Err(AppError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        if let Some(apps) = &service.developer_app_ids {
            let ids: Vec<_> = apps.iter().map(String::as_str).collect();
            if !super::unified_key_service::load_valid_app_consents(db, actor, &ids)
                .await?
                .is_empty()
            {
                return Ok(());
            }
        }
        Err(missing())
    })
}

pub(crate) async fn require_connection_access(
    db: &mongodb::Database,
    actor: &str,
    service: &DownstreamService,
) -> AppResult<()> {
    require_catalog_use(db, actor, service, CatalogUse::Connection).await
}

/// Pure-function visibility decision for a single catalog entry.
///
/// Extracted so the rule can be unit-tested without spinning up Mongo.
/// Returns `true` when `user_id` is allowed to read the entry. The
/// caller is responsible for the database lookups that produce
/// `is_admin` and `has_active_user_service` before invoking this.
pub(crate) fn caller_may_read_catalog_entry(
    visibility: &str,
    created_by: &str,
    user_id: &str,
    is_admin: bool,
    has_active_user_service: bool,
) -> bool {
    if visibility != "private" {
        return true;
    }
    if created_by == user_id {
        return true;
    }
    if is_admin {
        return true;
    }
    has_active_user_service
}

/// Get single catalog entry by slug, enforcing visibility against the
/// requesting user.
///
/// Private catalog services were previously readable by any authenticated
/// user who could guess or obtain the slug — exposing field values such as
/// `default_request_headers` (which can carry routing / scope hints).
/// This function now restricts access to:
///   1. anyone, when the service is public / has no visibility field
///   2. the creator of a private service
///   3. admins
///   4. users who already have an active `UserService` referencing this
///      catalog entry — needed so the inherited-defaults panel keeps
///      working for auto-provisioned no-auth services without re-leaking
///      the row to unrelated callers.
///
/// All other lookups return `NotFound` (the same shape as a missing slug,
/// so private services don't even leak existence).
pub async fn get_catalog_entry(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    slug: &str,
) -> AppResult<CatalogEntry> {
    let svc = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "slug": slug, "is_active": true })
        .await?
        .ok_or_else(|| AppError::NotFound("Catalog entry not found".to_string()))?;

    if crate::services::retired_service_service::is_retired(&svc) {
        return Err(AppError::NotFound("Catalog entry not found".to_string()));
    }

    enforce_catalog_read_access(db, user_id, &svc).await?;

    let provider = if let Some(ref pid) = svc.provider_config_id {
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .find_one(doc! { "_id": pid })
            .await?
    } else {
        None
    };

    let spr = db
        .collection::<ServiceProviderRequirement>(SERVICE_PROVIDER_REQUIREMENTS)
        .find_one(crate::services::provider_link_service::primary_requirement_filter(&svc))
        .await?;

    let oauth_client_id = match provider.as_ref() {
        Some(provider) if provider.credential_mode != "user" => {
            decrypt_provider_client_id(provider, encryption_keys).await?
        }
        _ => None,
    };
    let platform_secret_present = match provider.as_ref() {
        Some(p) if p.credential_mode != "user" && p.provider_type == "oauth2" => {
            provider_platform_secret_nonempty(p, encryption_keys).await?
        }
        _ => false,
    };

    let available = super::platform_key_service::available(db, &svc, user_id).await?;
    let headers = super::default_header_service::management(
        Some(encryption_keys),
        crate::models::downstream_service::COLLECTION_NAME,
        &svc.id,
        super::ownership_transfer_service::catalog_owner(&svc),
        svc.default_request_headers.as_deref(),
    )
    .await?;
    let mut entry = build_catalog_entry(
        svc,
        provider.as_ref(),
        spr.as_ref(),
        oauth_client_id,
        platform_secret_present,
        available,
    );
    entry.default_request_headers = headers;
    Ok(entry)
}

/// Does `user_id` have an active provisioned `UserService` for catalog
/// `catalog_service_id`? Checks personal rows first (common case), then
/// falls back to org-owned rows reachable through an active membership.
///
/// Org services store `UserService.user_id = org_user_id`, so a plain
/// `{user_id}` lookup would miss them and deny catalog visibility to
/// legitimate org members. Uses `OrgMembership.allows_resource` to
/// respect effective member scopes — a viewer with a scoped membership
/// does NOT inherit visibility to services outside their scope.
async fn has_active_user_service_for_catalog(
    db: &mongodb::Database,
    user_id: &str,
    catalog_service_id: &str,
) -> AppResult<bool> {
    // Fast path: personal row.
    let personal = crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
        .find_one(doc! {
            "user_id": user_id,
            "catalog_service_id": catalog_service_id,
            "is_active": true,
        })
        .await?
        .is_some();
    if personal {
        return Ok(true);
    }

    // Org fallback. If the user has no active memberships the answer is
    // definitively no; skip the second query.
    let memberships = org_service::find_active_memberships_with_timeout(db, user_id).await?;
    if memberships.is_empty() {
        return Ok(false);
    }

    let org_user_ids: Vec<&str> = memberships.iter().map(|m| m.org_user_id.as_str()).collect();
    let candidates: Vec<UserService> =
        crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
            .find(doc! {
                "user_id": { "$in": &org_user_ids },
                "catalog_service_id": catalog_service_id,
                "is_active": true,
            })
            .await?
            .try_collect()
            .await?;

    for us in candidates {
        let Some(membership) = memberships.iter().find(|m| m.org_user_id == us.user_id) else {
            continue;
        };
        let effective_scope =
            crate::services::org_role_scope_service::effective_scope_for_membership(db, membership)
                .await?;
        if crate::services::org_role_scope_service::scope_allows(&effective_scope, &us.id) {
            return Ok(true);
        }
    }

    Ok(false)
}

/// Pure-function matcher: is there a `UserService` in `candidates` whose
/// owning `org_user_id` corresponds to an `OrgMembership` whose
/// `allowed_service_ids` scope covers that `UserService.id`?
///
/// Extracted so the scope-matching logic is unit-testable without Mongo.
///
/// **Caveat:** this compares against `m.allowed_service_ids` directly and
/// does NOT resolve `scope_source = Inherit` via the role-scope collection.
/// Callers constructing test memberships must set `scope_source = Override`
/// with the desired explicit list — otherwise Inherit memberships look
/// like "full access" here even when a stricter role scope exists.
/// Production enforcement always flows through
/// [`has_active_user_service_for_catalog`], which uses
/// `org_role_scope_service::effective_scope_for_membership`.
#[cfg(test)]
pub(crate) fn any_org_service_reachable(
    candidates: &[UserService],
    memberships: &[OrgMembership],
) -> bool {
    candidates.iter().any(|us| {
        memberships.iter().any(|m| {
            m.org_user_id == us.user_id
                && crate::services::org_role_scope_service::scope_allows(
                    &m.allowed_service_ids,
                    &us.id,
                )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::{any_org_service_reachable, caller_may_read_catalog_entry};
    use crate::models::org_membership::OrgMembership;
    use crate::models::user_service::UserService;
    use chrono::Utc;

    // The visibility decision is the load-bearing piece of the
    // information-disclosure fix in NyxID#356: any path that broadens
    // it would re-leak `default_request_headers` (and other catalog
    // metadata) for private services. Pin the rules here so a future
    // refactor can't quietly reopen the hole.

    #[test]
    fn public_entries_are_readable_by_everyone() {
        assert!(caller_may_read_catalog_entry(
            "public", "alice", "bob", false, false,
        ));
        // Legacy rows missing the visibility field surface as something
        // other than "private"; this branch must default to allow.
        assert!(caller_may_read_catalog_entry(
            "", "alice", "bob", false, false,
        ));
    }

    #[test]
    fn private_creator_can_always_read() {
        assert!(caller_may_read_catalog_entry(
            "private", "alice", "alice", false, false,
        ));
    }

    #[test]
    fn private_admin_can_read() {
        assert!(caller_may_read_catalog_entry(
            "private", "alice", "bob", true, false,
        ));
    }

    #[test]
    fn private_user_with_active_service_can_read() {
        // Auto-provisioned no-auth keys backed by a private catalog
        // entry need this exception so the inherited-defaults panel
        // works.
        assert!(caller_may_read_catalog_entry(
            "private", "alice", "bob", false, true,
        ));
    }

    #[test]
    fn private_user_without_relationship_is_denied() {
        // Plain authenticated user with no link to the row: the
        // disclosure path Codex flagged. Must stay denied.
        assert!(!caller_may_read_catalog_entry(
            "private", "alice", "bob", false, false,
        ));
    }

    #[test]
    fn private_user_with_inactive_service_is_denied() {
        // Soft-deleted user-service must NOT keep catalog visibility.
        // The handler caller is responsible for filtering
        // `is_active: true` in its lookup; this assertion just pins
        // the contract — `has_active_user_service: false` blocks.
        assert!(!caller_may_read_catalog_entry(
            "private", "alice", "bob", false, false,
        ));
    }

    // ---- org visibility tests for any_org_service_reachable ----

    #[test]
    fn public_oauth_catalog_requires_nonempty_id_and_valid_pkce_configuration() {
        let svc = make_catalog_service("public", "Public", "admin");
        let mut provider: crate::models::provider_config::ProviderConfig = mongodb::bson::from_document(mongodb::bson::doc! {
            "_id": "public", "slug": "public", "name": "Public", "provider_type": "oauth2",
            "credential_mode": "admin", "token_endpoint_auth_method": "none", "supports_pkce": true,
            "client_id_encrypted": mongodb::bson::Binary { subtype: mongodb::bson::spec::BinarySubtype::Generic, bytes: vec![1] },
            "is_active": true, "created_by": "admin", "created_at": mongodb::bson::DateTime::now(), "updated_at": mongodb::bson::DateTime::now(),
        }).unwrap();
        assert!(
            super::build_catalog_entry(
                svc.clone(),
                Some(&provider),
                None,
                Some("public-id".into()),
                false,
                false
            )
            .has_platform_oauth_credentials
        );
        assert!(
            !super::build_catalog_entry(svc.clone(), Some(&provider), None, None, false, false)
                .has_platform_oauth_credentials
        );
        provider.supports_pkce = false;
        assert!(
            !super::build_catalog_entry(
                svc.clone(),
                Some(&provider),
                None,
                Some("public-id".into()),
                false,
                false
            )
            .has_platform_oauth_credentials
        );
        provider.supports_pkce = true;
        provider.client_secret_encrypted = Some(vec![1]);
        assert!(
            !super::build_catalog_entry(
                svc.clone(),
                Some(&provider),
                None,
                Some("public-id".into()),
                true,
                false
            )
            .has_platform_oauth_credentials
        );
    }

    fn user_service(id: &str, user_id: &str) -> UserService {
        UserService {
            deleted_at: None,
            created_by: None,
            last_change: None,
            id: id.to_string(),
            user_id: user_id.to_string(),
            slug: "test".to_string(),
            endpoint_id: "ep-1".to_string(),
            api_key_id: None,
            credential_binding: None,
            auth_method: "none".to_string(),
            auth_key_name: String::new(),
            catalog_service_id: Some("cat-1".to_string()),
            icon_url: None,
            node_id: None,
            node_priority: 0,
            service_type: "http".to_string(),
            ssh_auth_mode: crate::models::ssh_auth_mode::SshAuthMode::ProxyOnly,
            admin_only: false,
            ssh_node_keys_stale: false,
            identity_propagation_mode: "none".to_string(),
            identity_include_user_id: false,
            identity_include_email: false,
            identity_include_name: false,
            identity_jwt_audience: None,
            forward_access_token: false,
            inject_delegation_token: false,
            delegation_token_scope: "llm:proxy".to_string(),
            custom_user_agent: None,
            default_request_headers: None,
            ws_frame_injections: Vec::new(),
            is_active: true,
            source: None,
            source_id: None,
            source_app_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            state_version: 1,
            rotation_predecessor_id: None,
            credential_verification: None,
        }
    }

    fn membership(org_user_id: &str, allowed: Option<Vec<String>>) -> OrgMembership {
        OrgMembership {
            eligibility_revision: 0,
            id: format!("mem-{org_user_id}"),
            org_user_id: org_user_id.to_string(),
            member_user_id: "bob".to_string(),
            role: crate::models::org_membership::OrgRole::Member,
            scope_source: crate::models::org_membership::MemberScopeSource::Override,
            allowed_service_ids: allowed,
            created_at: Utc::now(),
            revoked_at: None,
        }
    }

    #[test]
    fn org_member_with_unrestricted_membership_can_see_catalog() {
        // The concrete case that regressed: an org user's UserService
        // is stored under the org's synthetic user_id, not the member's.
        // A membership with no `allowed_service_ids` scope (full access)
        // must grant visibility.
        let svc = user_service("us-1", "org-1");
        let memberships = vec![membership("org-1", None)];
        assert!(any_org_service_reachable(&[svc], &memberships));
    }

    #[test]
    fn org_member_with_matching_scope_can_see_catalog() {
        let svc = user_service("us-1", "org-1");
        let memberships = vec![membership("org-1", Some(vec!["us-1".to_string()]))];
        assert!(any_org_service_reachable(&[svc], &memberships));
    }

    #[test]
    fn org_member_scoped_to_other_services_cannot_see_catalog() {
        // A viewer whose membership is restricted to a different
        // UserService MUST NOT inherit catalog visibility through this
        // path. The scope check is the gate.
        let svc = user_service("us-1", "org-1");
        let memberships = vec![membership("org-1", Some(vec!["us-2".to_string()]))];
        assert!(!any_org_service_reachable(&[svc], &memberships));
    }

    #[test]
    fn empty_scope_denies_all_services() {
        // `allowed_service_ids = Some([])` means explicitly allow
        // nothing — the viewer is gated out entirely.
        let svc = user_service("us-1", "org-1");
        let memberships = vec![membership("org-1", Some(vec![]))];
        assert!(!any_org_service_reachable(&[svc], &memberships));
    }

    #[test]
    fn no_matching_membership_denies_access() {
        // UserService owned by org-1 but the caller only holds a
        // membership in org-2.
        let svc = user_service("us-1", "org-1");
        let memberships = vec![membership("org-2", None)];
        assert!(!any_org_service_reachable(&[svc], &memberships));
    }

    #[test]
    fn no_candidates_means_no_access() {
        let memberships = vec![membership("org-1", None)];
        assert!(!any_org_service_reachable(&[], &memberships));
    }

    // ================================================================
    // Integration tests (require running MongoDB)
    // ================================================================

    use crate::models::downstream_service::test_helpers::dummy_service;
    use crate::models::downstream_service::{
        COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
    };
    use crate::test_utils::{connect_test_database, test_encryption_keys};

    /// Insert a DownstreamService with given overrides.
    async fn insert_service(db: &mongodb::Database, svc: &DownstreamService) {
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(svc)
            .await
            .expect("insert downstream service");
    }

    fn make_catalog_service(slug: &str, name: &str, user_id: &str) -> DownstreamService {
        DownstreamService {
            offering_kind: Default::default(),
            topics: Vec::new(),
            supplier: None,
            import_source: None,
            destination_targets: Default::default(),
            owner_user_id: None,
            recommended_skill_refs: None,
            skills_revision: 0,
            id: uuid::Uuid::new_v4().to_string(),
            slug: slug.to_string(),
            name: name.to_string(),
            is_active: true,
            service_type: "http".to_string(),
            service_category: "connection".to_string(),
            requires_user_credential: true,
            visibility: "public".to_string(),
            created_by: user_id.to_string(),
            caller_token_approved_destinations: Default::default(),
            approved_private_base_url: None,
            catalog_manager_created: false,
            tools_manager_created: false,
            icon_url: None,
            tools_credential_frozen: false,
            ..dummy_service()
        }
    }

    #[tokio::test]
    async fn catalog_listing_projects_runtime_fields_and_rechecks_active_rows() {
        use mongodb::event::{EventHandler, command::CommandEvent};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let reads = Arc::new(AtomicUsize::new(0));
        let counter = reads.clone();
        let handler = EventHandler::callback(move |event| {
            if let CommandEvent::Started(ev) = event
                && ev.command.get_str("find") == Ok(DOWNSTREAM_SERVICES)
                && ev
                    .command
                    .get_document("projection")
                    .ok()
                    .is_some_and(|p| p.get_i32("proxy_operation_policy") == Ok(0))
            {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        });
        let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
            "catalog_projection",
            handler,
        )
        .await;
        let actor = uuid::Uuid::new_v4().to_string();
        let mut service = make_catalog_service("llm-openai", "OpenAI", &actor);
        service.inference = crate::services::inference_service::default_inference(&service.slug);
        insert_service(&db, &service).await;
        let keys = test_encryption_keys();
        let entries = super::list_catalog(&db, &keys, &actor).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].inference.as_ref().unwrap().binding, "user");
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .update_one(
                mongodb::bson::doc! {"_id":&service.id},
                mongodb::bson::doc! {"$set":{"is_active":false}},
            )
            .await
            .unwrap();
        assert!(
            super::list_catalog(&db, &keys, &actor)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(reads.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn list_catalog_returns_active_public_connection_services() {
        let Some(db) = connect_test_database("cat_svc_list_active").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let svc1 = make_catalog_service("openai", "OpenAI", &user_id);
        let svc2 = make_catalog_service("anthropic", "Anthropic", &user_id);
        insert_service(&db, &svc1).await;
        insert_service(&db, &svc2).await;

        let entries = super::list_catalog(&db, &encryption_keys, &user_id)
            .await
            .unwrap();
        assert_eq!(entries.len(), 2);
    }

    #[tokio::test]
    async fn list_catalog_excludes_inactive_services() {
        let Some(db) = connect_test_database("cat_svc_list_inactive").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut svc = make_catalog_service("openai", "OpenAI", &user_id);
        svc.is_active = false;
        insert_service(&db, &svc).await;

        let entries = super::list_catalog(&db, &encryption_keys, &user_id)
            .await
            .unwrap();
        assert!(entries.is_empty());
    }

    #[tokio::test]
    async fn list_catalog_excludes_ssh_services() {
        let Some(db) = connect_test_database("cat_svc_list_ssh").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut svc = make_catalog_service("my-ssh", "My SSH", &user_id);
        svc.service_type = "ssh".to_string();
        insert_service(&db, &svc).await;

        let entries = super::list_catalog(&db, &encryption_keys, &user_id)
            .await
            .unwrap();
        assert!(entries.is_empty());
    }

    #[tokio::test]
    async fn list_catalog_excludes_provider_category_services() {
        let Some(db) = connect_test_database("cat_svc_list_provider").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut svc = make_catalog_service("auth-provider", "Auth Provider", &user_id);
        svc.service_category = "provider".to_string();
        insert_service(&db, &svc).await;

        let entries = super::list_catalog(&db, &encryption_keys, &user_id)
            .await
            .unwrap();
        assert!(entries.is_empty());
    }

    #[tokio::test]
    async fn list_catalog_hides_private_from_non_creator() {
        let Some(db) = connect_test_database("cat_svc_list_priv_hide").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let creator_id = uuid::Uuid::new_v4().to_string();
        let viewer_id = uuid::Uuid::new_v4().to_string();

        let mut svc = make_catalog_service("private-svc", "Private", &creator_id);
        svc.visibility = "private".to_string();
        insert_service(&db, &svc).await;

        // Creator can see it
        let creator_entries = super::list_catalog(&db, &encryption_keys, &creator_id)
            .await
            .unwrap();
        assert_eq!(creator_entries.len(), 1);

        // Other user cannot
        let viewer_entries = super::list_catalog(&db, &encryption_keys, &viewer_id)
            .await
            .unwrap();
        assert!(viewer_entries.is_empty());
    }

    #[tokio::test]
    async fn list_catalog_all_includes_no_credential_services() {
        let Some(db) = connect_test_database("cat_svc_list_all_no_cred").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        // Service with no credential needed and auth_method = "none"
        let mut svc = make_catalog_service("system-svc", "System", &user_id);
        svc.requires_user_credential = false;
        svc.auth_method = "none".to_string();
        svc.provider_config_id = None;
        insert_service(&db, &svc).await;

        // list_catalog should exclude it (no credential, no provider)
        let catalog_entries = super::list_catalog(&db, &encryption_keys, &user_id)
            .await
            .unwrap();
        assert!(catalog_entries.is_empty());

        // list_catalog_all should include it
        let all_entries = super::list_catalog_all(&db, &encryption_keys, &user_id)
            .await
            .unwrap();
        assert_eq!(all_entries.len(), 1);
        assert_eq!(all_entries[0].slug, "system-svc");
    }

    #[tokio::test]
    async fn list_catalog_all_also_hides_private_from_non_creator() {
        let Some(db) = connect_test_database("cat_svc_list_all_priv").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let creator_id = uuid::Uuid::new_v4().to_string();
        let viewer_id = uuid::Uuid::new_v4().to_string();

        let mut svc = make_catalog_service("priv-all", "Private All", &creator_id);
        svc.visibility = "private".to_string();
        insert_service(&db, &svc).await;

        let creator_all = super::list_catalog_all(&db, &encryption_keys, &creator_id)
            .await
            .unwrap();
        assert_eq!(creator_all.len(), 1);

        let viewer_all = super::list_catalog_all(&db, &encryption_keys, &viewer_id)
            .await
            .unwrap();
        assert!(viewer_all.is_empty());
    }

    #[tokio::test]
    async fn list_catalog_sorted_by_name() {
        let Some(db) = connect_test_database("cat_svc_list_sorted").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let svc_z = make_catalog_service("zzz-svc", "ZZZ Service", &user_id);
        let svc_a = make_catalog_service("aaa-svc", "AAA Service", &user_id);
        let svc_m = make_catalog_service("mmm-svc", "MMM Service", &user_id);
        insert_service(&db, &svc_z).await;
        insert_service(&db, &svc_a).await;
        insert_service(&db, &svc_m).await;

        let entries = super::list_catalog(&db, &encryption_keys, &user_id)
            .await
            .unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].name, "AAA Service");
        assert_eq!(entries[1].name, "MMM Service");
        assert_eq!(entries[2].name, "ZZZ Service");
    }

    // --- get_catalog_entry ---

    #[tokio::test]
    async fn get_catalog_entry_returns_entry_by_slug() {
        let Some(db) = connect_test_database("cat_svc_get_by_slug").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let svc = make_catalog_service("openai", "OpenAI", &user_id);
        insert_service(&db, &svc).await;

        let entry = super::get_catalog_entry(&db, &encryption_keys, &user_id, "openai")
            .await
            .unwrap();
        assert_eq!(entry.slug, "openai");
        assert_eq!(entry.name, "OpenAI");
    }

    #[tokio::test]
    async fn get_catalog_entry_returns_not_found_for_missing_slug() {
        let Some(db) = connect_test_database("cat_svc_get_missing").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let result = super::get_catalog_entry(&db, &encryption_keys, &user_id, "nonexistent").await;
        assert!(matches!(result, Err(crate::errors::AppError::NotFound(_))));
    }

    #[tokio::test]
    async fn get_catalog_entry_returns_not_found_for_inactive() {
        let Some(db) = connect_test_database("cat_svc_get_inactive").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut svc = make_catalog_service("dead-svc", "Dead", &user_id);
        svc.is_active = false;
        insert_service(&db, &svc).await;

        let result = super::get_catalog_entry(&db, &encryption_keys, &user_id, "dead-svc").await;
        assert!(matches!(result, Err(crate::errors::AppError::NotFound(_))));
    }

    #[tokio::test]
    async fn get_catalog_entry_private_service_hidden_from_non_creator() {
        let Some(db) = connect_test_database("cat_svc_get_priv_hide").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let creator_id = uuid::Uuid::new_v4().to_string();
        let viewer_id = uuid::Uuid::new_v4().to_string();

        let mut svc = make_catalog_service("secret-svc", "Secret", &creator_id);
        svc.visibility = "private".to_string();
        insert_service(&db, &svc).await;

        // Creator can see it
        let entry = super::get_catalog_entry(&db, &encryption_keys, &creator_id, "secret-svc")
            .await
            .unwrap();
        assert_eq!(entry.slug, "secret-svc");

        // Non-creator cannot
        let result =
            super::get_catalog_entry(&db, &encryption_keys, &viewer_id, "secret-svc").await;
        assert!(matches!(result, Err(crate::errors::AppError::NotFound(_))));
    }

    // --- get_downstream_service_by_slug ---

    #[tokio::test]
    async fn get_downstream_service_by_slug_returns_service() {
        let Some(db) = connect_test_database("cat_svc_ds_by_slug").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();

        let svc = make_catalog_service("openai", "OpenAI", &user_id);
        insert_service(&db, &svc).await;

        let result = super::get_downstream_service_by_slug(&db, "openai", &user_id)
            .await
            .unwrap();
        assert_eq!(result.slug, "openai");
        assert_eq!(result.id, svc.id);
    }

    #[tokio::test]
    async fn get_downstream_service_by_slug_not_found() {
        let Some(db) = connect_test_database("cat_svc_ds_not_found").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();

        let result = super::get_downstream_service_by_slug(&db, "nope", &user_id).await;
        assert!(matches!(result, Err(crate::errors::AppError::NotFound(_))));
    }

    // --- get_required_permissions ---

    #[tokio::test]
    async fn get_required_permissions_returns_permissions_when_set() {
        let Some(db) = connect_test_database("cat_svc_req_perms").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut svc = make_catalog_service("permed-svc", "Permed", &user_id);
        svc.required_permissions = Some(vec!["read:data".to_string(), "write:data".to_string()]);
        insert_service(&db, &svc).await;

        let perms = super::get_required_permissions(&db, &svc.id).await;
        assert_eq!(perms.len(), 2);
        assert!(perms.contains(&"read:data".to_string()));
        assert!(perms.contains(&"write:data".to_string()));
    }

    #[tokio::test]
    async fn get_required_permissions_returns_empty_for_missing_service() {
        let Some(db) = connect_test_database("cat_svc_req_perms_missing").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };

        let perms = super::get_required_permissions(&db, "nonexistent-id").await;
        assert!(perms.is_empty());
    }

    #[tokio::test]
    async fn get_required_permissions_returns_empty_when_field_unset() {
        let Some(db) = connect_test_database("cat_svc_req_perms_unset").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();

        let svc = make_catalog_service("noperm-svc", "NoPerm", &user_id);
        insert_service(&db, &svc).await;

        let perms = super::get_required_permissions(&db, &svc.id).await;
        assert!(perms.is_empty());
    }

    // --- catalog entry field mapping ---

    #[tokio::test]
    async fn catalog_entry_maps_rich_metadata_fields() {
        let Some(db) = connect_test_database("cat_svc_metadata").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut svc = make_catalog_service("meta-svc", "Meta Service", &user_id);
        svc.homepage_url = Some("https://example.com".to_string());
        svc.repository_url = Some("https://github.com/test/test".to_string());
        svc.auth_notes = Some("Use your personal API key".to_string());
        svc.known_limitations = Some("Rate limited to 100 req/min".to_string());
        svc.description = Some("A test service".to_string());
        insert_service(&db, &svc).await;

        let entry = super::get_catalog_entry(&db, &encryption_keys, &user_id, "meta-svc")
            .await
            .unwrap();
        assert_eq!(entry.homepage_url.as_deref(), Some("https://example.com"));
        assert_eq!(
            entry.repository_url.as_deref(),
            Some("https://github.com/test/test")
        );
        assert_eq!(
            entry.auth_notes.as_deref(),
            Some("Use your personal API key")
        );
        assert_eq!(
            entry.known_limitations.as_deref(),
            Some("Rate limited to 100 req/min")
        );
        assert_eq!(entry.description.as_deref(), Some("A test service"));
    }

    #[tokio::test]
    async fn list_catalog_internal_category_included() {
        let Some(db) = connect_test_database("cat_svc_internal").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut svc = make_catalog_service("internal-svc", "Internal", &user_id);
        svc.service_category = "internal".to_string();
        insert_service(&db, &svc).await;

        let entries = super::list_catalog(&db, &encryption_keys, &user_id)
            .await
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].slug, "internal-svc");
    }
}

#[cfg(test)]
mod catalog_icon_tests {
    use super::catalog_icon_url;
    use crate::models::downstream_service::OfferingKind;
    use crate::models::downstream_service::test_helpers::dummy_service;
    use crate::models::provider_config::ProviderConfig;
    use mongodb::bson::{self, doc};

    fn provider_with_icon(icon_url: &str) -> ProviderConfig {
        bson::from_document(doc! {
            "_id": "provider-1",
            "slug": "zoho-mail",
            "name": "Zoho Mail",
            "provider_type": "oauth2",
            "is_active": true,
            "credential_mode": "admin",
            "created_by": "system",
            "icon_url": icon_url,
            "created_at": bson::DateTime::now(),
            "updated_at": bson::DateTime::now(),
        })
        .expect("provider document")
    }

    #[test]
    fn services_show_their_provider_icon_and_tools_their_own() {
        let provider = provider_with_icon("https://nyx.example/catalog-icons/zoho");
        let mut service = dummy_service();
        service.icon_url = Some("https://nyx.example/catalog-icons/tool".to_string());

        assert_eq!(
            catalog_icon_url(&service, Some(&provider)).as_deref(),
            Some("https://nyx.example/catalog-icons/zoho"),
            "AI services inherit the provider icon"
        );
        assert_eq!(catalog_icon_url(&service, None), None);

        service.offering_kind = OfferingKind::Tool;
        assert_eq!(
            catalog_icon_url(&service, Some(&provider)).as_deref(),
            Some("https://nyx.example/catalog-icons/tool"),
            "Tool offerings keep their own icon"
        );
    }
}
