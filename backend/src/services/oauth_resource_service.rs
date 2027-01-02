use crate::config::AppConfig;
use crate::errors::{AppError, AppResult};
use crate::models::consent::Consent;
use crate::models::downstream_service::COLLECTION_NAME as CATALOG;
use crate::models::org_membership::OrgMembership;
use crate::models::user_service::UserService;
use crate::services::{catalog_service, org_role_scope_service, org_service, user_service_service};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedOAuthResources {
    /// Canonical user-service resource URIs, index-paired with `service_ids`.
    pub resource_uris: Vec<String>,
    pub service_ids: Vec<String>,
    /// Canonical `{BASE_URL}/mcp` when the request included the NyxID MCP
    /// endpoint as an RFC 8707 resource (NyxID#1226). Tracked separately so
    /// the `resource_uris`/`service_ids` pairing invariant holds: the MCP
    /// endpoint identifies NyxID itself, not a user service, and is neutral
    /// for service narrowing (mcp-only behaves like omitting `resource`).
    pub mcp_resource_uri: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthTokenResourceScope {
    pub resource_uris: Vec<String>,
    pub allowed_service_ids: Vec<String>,
    pub allow_all_services: bool,
}

pub fn user_service_resource_uri(config: &AppConfig, slug: &str) -> String {
    format!(
        "{}/api/v1/proxy/s/{}",
        config.base_url.trim_end_matches('/'),
        slug
    )
}

/// Canonical RFC 8707 resource URI for the NyxID MCP endpoint itself —
/// exactly what RFC 9728 protected-resource metadata advertises
/// (`handlers/oidc_discovery.rs`), and therefore what spec-compliant MCP
/// clients send back on `/oauth/authorize` and `/oauth/token` (NyxID#1226).
pub fn mcp_resource_uri(config: &AppConfig) -> String {
    format!("{}/mcp", config.base_url.trim_end_matches('/'))
}

/// True when `resource` identifies the NyxID MCP endpoint (trailing-slash
/// tolerant; comparison is on the canonical form).
pub fn is_mcp_resource(config: &AppConfig, resource: &str) -> bool {
    config.canonical_base_url(resource.trim_end_matches('/')) == mcp_resource_uri(config)
}

/// Canonicalize a requested resource for narrowing comparison: MCP-endpoint
/// variants collapse to the canonical `{BASE_URL}/mcp`; other resources only
/// normalize explicitly configured API aliases (paths remain exact-match).
fn canonicalize_resource(config: &AppConfig, resource: &str) -> String {
    if is_mcp_resource(config, resource) {
        mcp_resource_uri(config)
    } else {
        config.canonical_base_url(resource).into_owned()
    }
}

pub fn validate_resource_uri(resource: &str) -> AppResult<()> {
    let parsed = url::Url::parse(resource)
        .map_err(|_| AppError::InvalidTarget("resource must be an absolute URI".to_string()))?;

    if parsed.fragment().is_some() {
        return Err(AppError::InvalidTarget(
            "resource must not include a fragment".to_string(),
        ));
    }

    Ok(())
}

pub fn filter_resource_narrowing(
    config: &AppConfig,
    requested: &[String],
    granted_resources: &[String],
) -> AppResult<Vec<String>> {
    let mut narrowed = Vec::new();
    for resource in requested {
        validate_resource_uri(resource)?;
        let resource = canonicalize_resource(config, resource);
        if granted_resources
            .iter()
            .any(|granted| config.canonical_base_url(granted) == resource)
            && !narrowed.iter().any(|existing| existing == &resource)
        {
            narrowed.push(resource.clone());
        }
    }

    if narrowed.len() != requested.len() {
        return Err(AppError::InvalidTarget(
            "resource cannot expand beyond the previously granted resources".to_string(),
        ));
    }

    Ok(narrowed)
}

pub async fn resolve_requested_resources(
    db: &mongodb::Database,
    config: &AppConfig,
    actor_user_id: &str,
    resources: Option<&[String]>,
) -> AppResult<Option<ResolvedOAuthResources>> {
    let Some(resources) = resources else {
        return Ok(None);
    };

    let mut resource_uris = Vec::new();
    let mut service_ids = Vec::new();
    let mut mcp_resource = None;

    for resource in resources {
        validate_resource_uri(resource)?;
        if is_mcp_resource(config, resource) {
            // The NyxID MCP endpoint itself (NyxID#1226): a valid audience,
            // not a user service — no service narrowing contribution.
            mcp_resource = Some(mcp_resource_uri(config));
            continue;
        }
        let service = resolve_single_resource(db, config, actor_user_id, resource, None)
            .await?
            .ok_or_else(|| AppError::InvalidTarget("Missing service".into()))?;
        let canonical = user_service_resource_uri(config, &service.slug);
        if !resource_uris.iter().any(|existing| existing == &canonical) {
            resource_uris.push(canonical);
        }
        if !service_ids.iter().any(|existing| existing == &service.id) {
            service_ids.push(service.id);
        }
    }

    Ok(Some(ResolvedOAuthResources {
        resource_uris,
        service_ids,
        mcp_resource_uri: mcp_resource,
    }))
}

pub async fn resolve_resource_service_ids_for_user(
    db: &mongodb::Database,
    config: &AppConfig,
    actor_user_id: &str,
    resources: &[String],
) -> AppResult<Vec<String>> {
    let resolved = resolve_requested_resources(db, config, actor_user_id, Some(resources)).await?;
    Ok(resolved.map(|r| r.service_ids).unwrap_or_default())
}

pub async fn can_grant_user_service(
    db: &mongodb::Database,
    actor_user_id: &str,
    service: &UserService,
) -> AppResult<bool> {
    let access = org_service::resolve_owner_access(db, actor_user_id, &service.user_id).await?;
    Ok(owner_access_can_grant_user_service(&access, service))
}

fn owner_access_can_grant_user_service(
    access: &org_service::OwnerAccess,
    service: &UserService,
) -> bool {
    match access {
        org_service::OwnerAccess::Direct => true,
        org_service::OwnerAccess::AsOrgAdmin { .. } => access.allows_resource(&service.id),
        org_service::OwnerAccess::AsOrgMember { role, .. } => {
            crate::services::user_service_service::role_can_proxy_service(*role, service)
                && access.allows_resource(&service.id)
        }
        org_service::OwnerAccess::Forbidden => false,
    }
}

async fn membership_can_grant_user_service(
    db: &mongodb::Database,
    membership: &OrgMembership,
    service: &UserService,
) -> AppResult<bool> {
    let effective_scope =
        org_role_scope_service::effective_scope_for_membership(db, membership).await?;
    let access = match membership.role {
        crate::models::org_membership::OrgRole::Admin => org_service::OwnerAccess::AsOrgAdmin {
            org_user_id: membership.org_user_id.clone(),
            membership_id: membership.id.clone(),
            eligibility_revision: membership.eligibility_revision,
            allowed_service_ids: effective_scope,
        },
        crate::models::org_membership::OrgRole::Member
        | crate::models::org_membership::OrgRole::Viewer => org_service::OwnerAccess::AsOrgMember {
            org_user_id: membership.org_user_id.clone(),
            membership_id: membership.id.clone(),
            eligibility_revision: membership.eligibility_revision,
            role: membership.role,
            allowed_service_ids: effective_scope,
        },
    };

    Ok(owner_access_can_grant_user_service(&access, service))
}

pub async fn validate_grantable_service_ids(
    db: &mongodb::Database,
    actor_user_id: &str,
    service_ids: &[String],
) -> AppResult<bool> {
    for service_id in service_ids {
        let Some(service) = user_service_service::find_user_service_by_id(db, service_id).await?
        else {
            return Ok(false);
        };
        if !can_grant_user_service(db, actor_user_id, &service).await? {
            return Ok(false);
        }
    }

    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub async fn resolve_token_resource_scope(
    db: &mongodb::Database,
    config: &AppConfig,
    actor_user_id: &str,
    requested_resources: Option<&[String]>,
    grant_resource_uris: &[String],
    grant_allowed_service_ids: &[String],
    grant_allow_all_services: bool,
    refresh_consent: Option<&Consent>,
) -> AppResult<OAuthTokenResourceScope> {
    let Some(resources) = requested_resources.filter(|resources| !resources.is_empty()) else {
        if !grant_allow_all_services && !grant_resource_uris.is_empty() {
            return scope_from_granted_resources(
                db,
                config,
                actor_user_id,
                grant_resource_uris,
                grant_allowed_service_ids,
                refresh_consent,
            )
            .await;
        }

        return Ok(OAuthTokenResourceScope {
            resource_uris: config.canonical_resources(grant_resource_uris),
            allowed_service_ids: grant_allowed_service_ids.to_vec(),
            allow_all_services: grant_allow_all_services,
        });
    };

    if grant_allow_all_services {
        let resolved = resolve_requested_resources(db, config, actor_user_id, Some(resources))
            .await?
            .unwrap_or(ResolvedOAuthResources {
                resource_uris: Vec::new(),
                service_ids: Vec::new(),
                mcp_resource_uri: None,
            });

        // The MCP endpoint is narrowing-neutral (NyxID#1226): requesting only
        // `{BASE_URL}/mcp` keeps the grant's allow-all posture, exactly as if
        // `resource` had been omitted.
        let service_restricting = !resolved.service_ids.is_empty();
        let mut resource_uris = resolved.resource_uris;
        if let Some(mcp) = resolved.mcp_resource_uri {
            resource_uris.push(mcp);
        }

        return Ok(OAuthTokenResourceScope {
            resource_uris,
            allowed_service_ids: resolved.service_ids,
            allow_all_services: !service_restricting,
        });
    }

    if !grant_resource_uris.is_empty() {
        let resource_uris = filter_resource_narrowing(config, resources, grant_resource_uris)?;
        return scope_from_granted_resources(
            db,
            config,
            actor_user_id,
            &resource_uris,
            grant_allowed_service_ids,
            refresh_consent,
        )
        .await;
    }

    let resolved = resolve_requested_resources(db, config, actor_user_id, Some(resources))
        .await?
        .unwrap_or(ResolvedOAuthResources {
            resource_uris: Vec::new(),
            service_ids: Vec::new(),
            mcp_resource_uri: None,
        });
    if !resolved.service_ids.iter().all(|service_id| {
        grant_allowed_service_ids
            .iter()
            .any(|granted| granted == service_id)
    }) {
        return Err(AppError::InvalidTarget(
            "resource cannot expand beyond the previously granted services".to_string(),
        ));
    }

    // Narrowing-neutral MCP endpoint (NyxID#1226): an mcp-only request keeps
    // the grant's service allowlist rather than narrowing to zero services.
    let service_restricting = !resolved.service_ids.is_empty();
    let mut resource_uris = resolved.resource_uris;
    if let Some(mcp) = resolved.mcp_resource_uri {
        resource_uris.push(mcp);
    }

    Ok(OAuthTokenResourceScope {
        resource_uris,
        allowed_service_ids: if service_restricting {
            resolved.service_ids
        } else {
            grant_allowed_service_ids.to_vec()
        },
        allow_all_services: false,
    })
}

/// Resolve resource-bearing restricted grants without granting a recreated slug.
async fn scope_from_granted_resources(
    db: &mongodb::Database,
    config: &AppConfig,
    actor_user_id: &str,
    resources: &[String],
    grant_service_ids: &[String],
    refresh_consent: Option<&Consent>,
) -> AppResult<OAuthTokenResourceScope> {
    let mut resource_uris = Vec::new();
    let mut allowed_service_ids = Vec::new();
    let mut has_mcp = false;
    let mut service_count = 0;
    let mut dropped_count = 0;
    for resource in resources {
        validate_resource_uri(resource)?;
        if is_mcp_resource(config, resource) {
            has_mcp = true;
            continue;
        }
        service_count += 1;
        let Some(service) =
            resolve_single_resource(db, config, actor_user_id, resource, refresh_consent).await?
        else {
            dropped_count += 1;
            continue;
        };
        if !grant_service_ids.contains(&service.id) {
            dropped_count += 1;
            continue;
        }
        if !allowed_service_ids.contains(&service.id) {
            resource_uris.push(user_service_resource_uri(config, &service.slug));
            allowed_service_ids.push(service.id);
        }
    }
    // MCP alone preserves consent, including an explicit empty grant. Service
    // URIs that all lost their original IDs must instead remain zero-service.
    if service_count == 0 {
        allowed_service_ids = grant_service_ids.to_vec();
    }
    if has_mcp {
        resource_uris.push(mcp_resource_uri(config));
    }
    if dropped_count > 0 {
        tracing::warn!(
            dropped_count,
            service_count,
            "OAuth resource IDs no longer match the consented grant"
        );
    }
    Ok(OAuthTokenResourceScope {
        resource_uris,
        allowed_service_ids,
        allow_all_services: false,
    })
}

async fn resolve_single_resource(
    db: &mongodb::Database,
    config: &AppConfig,
    actor_user_id: &str,
    resource: &str,
    refresh_consent: Option<&Consent>,
) -> AppResult<Option<UserService>> {
    let resource = config.canonical_base_url(resource);
    let base = config.base_url.trim_end_matches('/');
    let prefix = format!("{base}/api/v1/proxy/s/");
    let Some(rest) = resource.strip_prefix(&prefix) else {
        return Err(AppError::InvalidTarget(
            "resource does not identify a NyxID user service".to_string(),
        ));
    };

    let slug = rest;
    if slug.is_empty() || slug.contains('/') || slug.contains('?') || slug != slug.trim_matches('/')
    {
        return Err(AppError::InvalidTarget(
            "resource does not identify a NyxID user service".to_string(),
        ));
    }

    if let Some(service) = user_service_service::find_by_slug(db, actor_user_id, slug).await? {
        return Ok(Some(service));
    }

    match resolve_org_service_by_slug(db, actor_user_id, slug).await {
        Ok(service) => Ok(Some(service)),
        Err(AppError::InvalidTarget(_)) => {
            if let Some(consent) = refresh_consent
                && (!consent.service_answers.is_empty()
                    || db
                        .collection::<mongodb::bson::Document>(CATALOG)
                        .find_one(mongodb::bson::doc! {
                            "slug": slug, "is_active": true, "app_access": {"$ne": null}
                        })
                        .projection(mongodb::bson::doc! {"_id": 1})
                        .await?
                        .is_some())
            {
                return Ok(None);
            }
            match catalog_service::get_downstream_service_by_slug(db, slug, actor_user_id).await {
                Ok(catalog_service) => Err(AppError::RequiredServiceNotConnected {
                    service_slug: catalog_service.slug,
                    service_name: catalog_service.name,
                }),
                Err(AppError::NotFound(_)) => Err(AppError::InvalidTarget(
                    "resource is unknown or not owned by the user".to_string(),
                )),
                Err(err) => Err(err),
            }
        }
        Err(err) => Err(err),
    }
}

async fn resolve_org_service_by_slug(
    db: &mongodb::Database,
    actor_user_id: &str,
    slug: &str,
) -> AppResult<UserService> {
    let memberships =
        match org_service::find_active_memberships_with_timeout(db, actor_user_id).await {
            Ok(rows) => rows,
            Err(AppError::NotFound(_)) => Vec::new(),
            Err(err) => return Err(err),
        };

    for membership in &memberships {
        if !membership.role.can_proxy() {
            continue;
        }

        let Some(service) =
            user_service_service::find_by_slug(db, &membership.org_user_id, slug).await?
        else {
            continue;
        };

        if !membership_can_grant_user_service(db, membership, &service).await? {
            continue;
        }

        return Ok(service);
    }

    Err(AppError::InvalidTarget(
        "resource is unknown or not owned by the user".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_alias_resources_narrow_in_both_directions_without_widening() {
        let mut config = crate::test_utils::test_app_config();
        config.base_url = "https://new.example".into();
        config.domain_aliases.base_urls = vec!["https://old.example".into()];
        for path in ["/mcp", "/api/v1/proxy/s/test"] {
            let old = vec![format!("https://old.example{path}")];
            let new = vec![format!("https://new.example{path}")];
            assert_eq!(filter_resource_narrowing(&config, &old, &new).unwrap(), new);
            assert_eq!(filter_resource_narrowing(&config, &new, &old).unwrap(), new);
            let foreign = vec![format!("https://old.example.evil{path}")];
            assert!(filter_resource_narrowing(&config, &foreign, &old).is_err());
        }
        assert!(is_mcp_resource(&config, "https://old.example/mcp/"));
        config.domain_aliases.base_urls.clear();
        assert!(!is_mcp_resource(&config, "https://old.example/mcp"));
    }

    #[tokio::test]
    async fn domain_alias_resources_resolve_mcp_and_mint_current_base() {
        let state = crate::test_utils::test_app_state_no_db().await;
        let mut config = state.config.clone();
        config.base_url = "https://new.example".into();
        config.domain_aliases.base_urls = vec!["https://old.example".into()];
        let actor = uuid::Uuid::new_v4().to_string();
        let old = vec!["https://old.example/mcp".into()];
        let resolved = resolve_requested_resources(&state.db, &config, &actor, Some(&old))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            resolved.mcp_resource_uri.as_deref(),
            Some("https://new.example/mcp")
        );
        let scope =
            resolve_token_resource_scope(&state.db, &config, &actor, None, &old, &[], true, None)
                .await
                .unwrap();
        assert_eq!(scope.resource_uris, ["https://new.example/mcp"]);
        assert!(scope.allow_all_services);
    }

    use mongodb::bson::doc;
    use uuid::Uuid;

    #[test]
    fn validates_absolute_resource_without_fragment() {
        assert!(validate_resource_uri("https://nyx.example/api/v1/proxy/s/openai").is_ok());
        assert!(validate_resource_uri("/api/v1/proxy/s/openai").is_err());
        assert!(validate_resource_uri("urn:example:service").is_ok());
        assert!(validate_resource_uri("https://nyx.example/api/v1/proxy/s/openai#part").is_err());
    }

    #[test]
    fn narrowing_rejects_expansion() {
        let granted = vec![
            "https://nyx.example/api/v1/proxy/s/openai".to_string(),
            "https://nyx.example/api/v1/proxy/s/anthropic".to_string(),
        ];

        let config = crate::test_utils::test_app_config();
        let requested = vec!["https://nyx.example/api/v1/proxy/s/openai".to_string()];
        assert_eq!(
            filter_resource_narrowing(&config, &requested, &granted).unwrap(),
            requested
        );

        let expanded = vec!["https://nyx.example/api/v1/proxy/s/cohere".to_string()];
        assert!(matches!(
            filter_resource_narrowing(&config, &expanded, &granted),
            Err(AppError::InvalidTarget(_))
        ));
    }

    #[test]
    fn narrowing_canonicalizes_mcp_trailing_slash() {
        // NyxID#1226: `{BASE_URL}/mcp/` on refresh must match a granted
        // `{BASE_URL}/mcp` instead of failing invalid_target.
        let config = crate::test_utils::test_app_config();
        let mcp = mcp_resource_uri(&config);
        let granted = vec![mcp.clone()];
        let requested = vec![format!("{mcp}/")];
        assert_eq!(
            filter_resource_narrowing(&config, &requested, &granted).unwrap(),
            vec![mcp]
        );
    }

    #[tokio::test]
    async fn mcp_resource_is_accepted_and_service_neutral() {
        // NyxID#1226 repro: RFC 9728 metadata advertises {BASE_URL}/mcp, so
        // spec-compliant MCP clients send it as the RFC 8707 resource. It must
        // resolve without invalid_target and without service narrowing.
        let Some(db) = crate::test_utils::connect_test_database("oauth_mcp_resource").await else {
            return;
        };
        let config = crate::test_utils::test_app_config();
        let mcp = mcp_resource_uri(&config);

        let resolved = resolve_requested_resources(
            &db,
            &config,
            &Uuid::new_v4().to_string(),
            Some(&[mcp.clone(), format!("{mcp}/")]),
        )
        .await
        .expect("mcp resource must resolve")
        .expect("resources were requested");
        assert_eq!(resolved.mcp_resource_uri, Some(mcp));
        assert!(resolved.service_ids.is_empty());
        assert!(resolved.resource_uris.is_empty());

        // Unknown URIs are still rejected — no regression on validation.
        let unknown = format!(
            "{}/api/v2/not-a-service",
            config.base_url.trim_end_matches('/')
        );
        assert!(matches!(
            resolve_requested_resources(
                &db,
                &config,
                &Uuid::new_v4().to_string(),
                Some(&[unknown]),
            )
            .await,
            Err(AppError::InvalidTarget(_))
        ));
    }

    #[tokio::test]
    async fn token_scope_mcp_only_preserves_allow_all_grant() {
        // NyxID#1226: refreshing with only resource={BASE_URL}/mcp must behave
        // like omitting `resource` — the allow-all grant survives and the MCP
        // audience stays in the token's resource list.
        let Some(db) = crate::test_utils::connect_test_database("oauth_mcp_token_scope").await
        else {
            return;
        };
        let config = crate::test_utils::test_app_config();
        let mcp = mcp_resource_uri(&config);

        let scope = resolve_token_resource_scope(
            &db,
            &config,
            &Uuid::new_v4().to_string(),
            Some(std::slice::from_ref(&mcp)),
            std::slice::from_ref(&mcp),
            &[],
            true,
            None,
        )
        .await
        .expect("mcp-only refresh must succeed");
        assert!(scope.allow_all_services);
        assert!(scope.allowed_service_ids.is_empty());
        assert_eq!(scope.resource_uris, vec![mcp]);
    }

    #[tokio::test]
    async fn restricted_mcp_grant_preserves_consented_services() {
        let db = crate::test_utils::connect_test_database("restricted_mcp_grant")
            .await
            .expect("regression requires MongoDB");
        let config = crate::test_utils::test_app_config();
        let mcp = mcp_resource_uri(&config);
        let services = vec![Uuid::new_v4().to_string(), Uuid::new_v4().to_string()];
        for requested in [None, Some(vec![mcp.clone()]), Some(vec![format!("{mcp}/")])] {
            let scope = resolve_token_resource_scope(
                &db,
                &config,
                &Uuid::new_v4().to_string(),
                requested.as_deref(),
                std::slice::from_ref(&mcp),
                &services,
                false,
                None,
            )
            .await
            .expect("restricted MCP grant resolves");
            assert_eq!(scope.allowed_service_ids, services);
            assert_eq!(scope.resource_uris, vec![mcp.clone()]);
            assert!(!scope.allow_all_services);
        }
    }

    #[tokio::test]
    async fn restricted_resource_grants_intersect_live_ids_and_preserve_mixed_semantics() {
        use crate::models::user_service::COLLECTION_NAME;
        let db = crate::test_utils::connect_test_database("restricted_resource_ids")
            .await
            .expect("MongoDB required");
        let config = crate::test_utils::test_app_config();
        let actor = Uuid::new_v4().to_string();
        let a = Uuid::new_v4().to_string();
        let b = Uuid::new_v4().to_string();
        let collection = db.collection::<UserService>(COLLECTION_NAME);
        collection
            .insert_many([
                crate::test_utils::test_user_service(&a, &actor, "a", "endpoint", None, None),
                crate::test_utils::test_user_service(&b, &actor, "b", "endpoint", None, None),
            ])
            .await
            .unwrap();
        let mcp = mcp_resource_uri(&config);
        let ra = user_service_resource_uri(&config, "a");
        let rb = user_service_resource_uri(&config, "b");
        let grant = vec![ra.clone(), rb.clone(), mcp.clone()];
        let ids = vec![a.clone(), b.clone()];
        for requested in [None, Some(vec![mcp.clone()]), Some(vec![ra.clone()])] {
            let scope = resolve_token_resource_scope(
                &db,
                &config,
                &actor,
                requested.as_deref(),
                &grant,
                &ids,
                false,
                None,
            )
            .await
            .unwrap();
            assert_eq!(
                scope.allowed_service_ids,
                if requested == Some(vec![ra.clone()]) {
                    vec![a.clone()]
                } else {
                    ids.clone()
                }
            );
            assert!(!scope.allow_all_services);
        }
        // A service under a reused slug is a different authority, even when still owned by the actor.
        collection.delete_one(doc! {"_id": &b}).await.unwrap();
        collection
            .insert_one(crate::test_utils::test_user_service(
                "replacement",
                &actor,
                "b",
                "endpoint",
                None,
                None,
            ))
            .await
            .unwrap();
        for requested in [None, Some(grant.clone())] {
            let scope = resolve_token_resource_scope(
                &db,
                &config,
                &actor,
                requested.as_deref(),
                &grant,
                &ids,
                false,
                None,
            )
            .await
            .unwrap();
            assert_eq!(scope.allowed_service_ids, vec![a.clone()]);
            assert_eq!(scope.resource_uris, vec![ra.clone(), mcp.clone()]);
        }
        let replaced_grant = vec![rb.clone(), mcp.clone()];
        for requested in [None, Some(replaced_grant.clone())] {
            let scope = resolve_token_resource_scope(
                &db,
                &config,
                &actor,
                requested.as_deref(),
                &replaced_grant,
                std::slice::from_ref(&b),
                false,
                None,
            )
            .await
            .unwrap();
            assert!(
                scope.allowed_service_ids.is_empty(),
                "no fallback after dropping service pairs"
            );
            assert_eq!(scope.resource_uris, vec![mcp.clone()]);
            assert!(!scope.allow_all_services);
        }
        // MCP neutrality must not bypass URI-subset checks, even for a consented service.
        for requested in [vec![ra], vec![format!("{mcp}?extra=1")]] {
            assert!(matches!(
                resolve_token_resource_scope(
                    &db,
                    &config,
                    &actor,
                    Some(&requested),
                    std::slice::from_ref(&mcp),
                    &ids,
                    false,
                    None
                )
                .await,
                Err(AppError::InvalidTarget(_))
            ));
        }
        for requested in [None, Some(vec![mcp.clone()])] {
            let scope = resolve_token_resource_scope(
                &db,
                &config,
                &actor,
                requested.as_deref(),
                std::slice::from_ref(&mcp),
                &[],
                false,
                None,
            )
            .await
            .unwrap();
            assert!(scope.allowed_service_ids.is_empty());
            assert!(!scope.allow_all_services);
        }
    }

    #[tokio::test]
    async fn known_catalog_resource_without_user_service_is_actionable() {
        let Some(db) = crate::test_utils::connect_test_database("oauth_missing_resource").await
        else {
            return;
        };
        let state = crate::test_utils::test_app_state(db.clone());
        let suffix = Uuid::new_v4().to_string();
        let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
        catalog.id = Uuid::new_v4().to_string();
        catalog.slug = format!("required-{suffix}");
        catalog.name = "Required Test Service".to_string();
        db.collection::<crate::models::downstream_service::DownstreamService>(
            crate::models::downstream_service::COLLECTION_NAME,
        )
        .insert_one(&catalog)
        .await
        .expect("insert catalog service");

        let resource = user_service_resource_uri(&state.config, &catalog.slug);
        let error = resolve_requested_resources(
            &db,
            &state.config,
            &Uuid::new_v4().to_string(),
            Some(&[resource]),
        )
        .await
        .expect_err("missing user service must stop authorization");

        assert!(matches!(
            error,
            AppError::RequiredServiceNotConnected {
                service_slug,
                service_name,
            } if service_slug == catalog.slug && service_name == catalog.name
        ));
    }
}
