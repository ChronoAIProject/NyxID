use super::*;

type HttpResolutionRequest<'a> = (
    &'a str,
    &'a str,
    Option<&'a str>,
    &'a [u8],
    &'a axum::http::HeaderMap,
    &'a HttpProjection,
);

/// Implicit provider resolution chooses before credential materialization.
/// Exact UUID/connection-slug routes continue through their exact resolver.
pub async fn resolve_implicit_for_request(
    state: &crate::AppState,
    auth: &crate::mw::auth::AuthUser,
    catalog: &str,
    request: Option<HttpResolutionRequest<'_>>,
) -> AppResult<Option<crate::services::proxy_service::UserServiceResolution>> {
    let Some(chat) = auth.assistant_chat.as_deref() else {
        return crate::services::proxy_service::resolve_proxy_target_from_user_service(
            &state.db,
            &state.encryption_keys,
            &state.node_ws_manager,
            &auth.proxy_resolution_user_id(),
            None,
            Some(catalog),
            crate::services::proxy_service::ProxyExecutionContext::new(
                Some(&state.connection_expiry_notifier),
                state.platform_user_rate_limit,
            )
            .with_assistant_access(auth.org_agent_access.as_deref()),
        )
        .await;
    };
    chat.ensure_live_turn(&state.db, None, None, "assistant.model_resolution")
        .await?;
    let inference_catalog = state
        .db
        .collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .find_one(doc! {"_id": catalog, "is_active": true})
        .await?
        .is_some_and(|row| row.inference.is_some());
    let shared = auth
        .org_agent_access
        .as_ref()
        .and_then(|access| access.shared());
    let selected = selection::selected(&state.db, chat).await?;
    let selected_id = selected
        .as_ref()
        .and_then(|row| row.get_str("connection_id").ok());
    // Exact selections may name an organization and shared callers have
    // a dedicated resolver. Only unpinned calls can defer the second tier.
    let defer_org = shared.is_none() && selected_id.is_none();
    let eligible = |row: &UserService| {
        (chat.turn_live || row.user_id == chat.user_id)
            && (auth.allow_all_services
                || auth.allowed_service_ids.contains(&row.id)
                || inference_catalog)
    };
    let rows = if let Some(shared) = shared {
        shared.catalog_connections(catalog, inference_catalog)
    } else {
        let memberships = if defer_org || !chat.turn_live {
            Vec::new()
        } else {
            crate::services::org_service::list_memberships_for_member(
                &state.db,
                &chat.user_id,
                false,
            )
            .await?
        };
        catalog_candidates(
            &state.db,
            &chat.user_id,
            Some(catalog),
            &memberships,
            eligible,
        )
        .await?
    };
    let resolve =
        |rows| resolve_implicit_tier(state, auth, chat, catalog, request, selected.as_ref(), rows);
    let resolved = Box::pin(resolve(rows)).await?;
    if resolved.is_some() || !defer_org || !chat.turn_live {
        return Ok(resolved);
    }
    let memberships =
        crate::services::org_service::list_memberships_for_member(&state.db, &chat.user_id, false)
            .await?;
    let rows =
        user_service_service::organization_catalog_candidates(&state.db, &memberships, catalog)
            .await?;
    Box::pin(resolve(eligible_services(rows, eligible))).await
}

async fn resolve_implicit_tier(
    state: &crate::AppState,
    auth: &crate::mw::auth::AuthUser,
    chat: &acks::ChatAuthority,
    catalog: &str,
    request: Option<HttpResolutionRequest<'_>>,
    selected: Option<&Document>,
    mut rows: Vec<UserService>,
) -> AppResult<Option<proxy_service::UserServiceResolution>> {
    let shared = auth
        .org_agent_access
        .as_ref()
        .and_then(|access| access.shared());
    let selected_id = selected.and_then(|row| row.get_str("connection_id").ok());
    let selection_applies = selected.is_some_and(|selection| {
        selection.get_str("catalog_service_id") == Ok(catalog)
            || selection
                .get_document("operation")
                .ok()
                .and_then(|op| op.get_str("provider").ok())
                == Some(catalog)
            || selected_id.is_some_and(|id| rows.iter().any(|row| row.id == id))
    });
    let selected_in_group = selected_id.filter(|_| selection_applies);
    order_candidates(&state.db, &chat.user_id, &mut rows, selected_in_group).await?;
    if selected_in_group.is_some() && rows.is_empty() {
        return Err(AppError::Forbidden(
            "Selected connection is unavailable or outside current authority".into(),
        ));
    }
    let legacy_personal = shared.is_none()
        && selected_in_group.is_none()
        && rows.iter().any(|row| row.user_id != chat.user_id)
        && crate::services::proxy_service::user_has_legacy_personal_connection(
            &state.db,
            &chat.user_id,
            None,
            Some(catalog),
        )
        .await?;
    for row in rows {
        // Main's migration contract: migrated personal, legacy personal, org.
        // None hands control to the existing legacy credential resolver.
        if row.user_id != chat.user_id && legacy_personal {
            return Ok(None);
        }
        if let Some((method, path, query, body, headers, _)) = request
            && !permits_request(auth, &row, catalog, method, path, query, body, headers)?
        {
            if selected_in_group.is_some() || shared.is_some() {
                return Err(AppError::Forbidden(
                    "Selected connection does not permit this operation".into(),
                ));
            }
            continue;
        }
        match crate::services::proxy_service::resolve_proxy_target_by_user_service_id(
            &state.db,
            &state.encryption_keys,
            &chat.user_id,
            &row.id,
            None,
            Some(catalog),
            crate::services::proxy_service::ProxyExecutionContext::new(
                Some(&state.connection_expiry_notifier),
                state.platform_user_rate_limit,
            )
            .with_assistant_access(auth.org_agent_access.as_deref()),
        )
        .await
        {
            Ok(Some(mut resolved)) => {
                if shared.is_none()
                    && selected_in_group.is_none()
                    && let Some((method, path, query, body, headers, projection)) = request
                {
                    projection.apply(&mut resolved.target);
                    if chat.turn_live
                        && let Some(operation) = super::request_identity::raw_identity(
                            &resolved.target,
                            method,
                            path,
                            query,
                            body,
                            headers,
                            projection,
                        )
                        && super::availability::unavailable_for_selection(
                            &state.db,
                            &state.node_ws_manager,
                            chat,
                            &row,
                            &operation,
                        )
                        .await?
                    {
                        continue;
                    }
                }
                return Ok(Some(resolved));
            }
            Ok(None) if selected_in_group.is_some() || shared.is_some() => {
                return Err(AppError::Forbidden(
                    "Selected connection is unavailable".into(),
                ));
            }
            Ok(None) => continue,
            Err(AppError::CredentialUnavailable(_))
                if shared.is_none() && selected_id != Some(row.id.as_str()) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

fn eligible_services(
    rows: Vec<user_service_service::UserServiceWithSource>,
    eligible: impl Fn(&UserService) -> bool,
) -> Vec<UserService> {
    rows.into_iter()
        .filter(|row| {
            !matches!(
                row.source,
                user_service_service::CredentialSource::Org { allowed: false, .. }
            )
        })
        .map(|row| row.service)
        .filter(eligible)
        .collect()
}

async fn catalog_candidates(
    db: &Database,
    owner: &str,
    catalog: Option<&str>,
    memberships: &[crate::models::org_membership::OrgMembership],
    eligible: impl Fn(&UserService) -> bool,
) -> AppResult<Vec<UserService>> {
    let rows = user_service_service::list_user_services_with_sources_selected_in_group(
        db,
        owner,
        false,
        false,
        memberships,
        user_service_service::ServiceSelection {
            ids: None,
            catalog_service_id: catalog,
        },
    )
    .await?;
    Ok(eligible_services(rows, |row| {
        row.catalog_service_id.as_deref() == catalog && eligible(row)
    }))
}

/// Exact selections have already been handled. Only candidates preceding
/// the proposed service can affect this decision. Authorization of the
/// operation and the final dispatch are independent of discovery.
pub(super) async fn priority_candidates(
    db: &Database,
    owner: &str,
    target: &UserService,
    eligible: impl Fn(&UserService) -> bool,
) -> AppResult<Vec<UserService>> {
    let load = async |memberships: &[crate::models::org_membership::OrgMembership]| {
        catalog_candidates(
            db,
            owner,
            target.catalog_service_id.as_deref(),
            memberships,
            &eligible,
        )
        .await
    };

    let mut candidates = if target.user_id == owner {
        load(&[]).await?
    } else {
        Vec::new()
    };
    // A stale or filtered personal target proves nothing about the order.
    // Rebuild the full group in that case, as for an organization target.
    if !candidates.iter().any(|row| row.id == target.id) {
        let memberships =
            crate::services::org_service::list_memberships_for_member(db, owner, false).await?;
        candidates = load(&memberships).await?;
    }
    order_candidates(db, owner, &mut candidates, None).await?;
    Ok(candidates)
}

pub(super) async fn order_candidates(
    db: &Database,
    owner: &str,
    rows: &mut Vec<UserService>,
    selected_id: Option<&str>,
) -> AppResult<()> {
    // Both implicit gateways and default model proposals must honor the
    // selected account even when another permitted route has higher priority.
    if let Some(id) = selected_id {
        rows.retain(|row| row.id == id);
        return Ok(());
    }
    if rows.len() < 2 {
        return Ok(());
    }
    // Preferences can never put an organization ahead of a personal
    // connection. If each tier is a singleton, ownership decides the order.
    if rows.len() == 2 && (rows[0].user_id == owner) != (rows[1].user_id == owner) {
        if rows[1].user_id == owner {
            rows.swap(0, 1);
        }
        return Ok(());
    }
    let order = preferences::get(db, owner)
        .await?
        .map(|row| row.ordered)
        .unwrap_or_default();
    let positions: HashMap<_, _> = order
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    rows.sort_by_key(|row| {
        (
            row.user_id != owner,
            positions
                .get(row.id.as_str())
                .copied()
                .unwrap_or(usize::MAX),
        )
    });

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn permits_request(
    auth: &crate::mw::auth::AuthUser,
    row: &UserService,
    catalog: &str,
    method: &str,
    path: &str,
    query: Option<&str>,
    body: &[u8],
    headers: &axum::http::HeaderMap,
) -> AppResult<bool> {
    let canonical = crate::services::proxy_authorization::CanonicalPath::from_mcp_built(path)?;
    Ok(crate::services::agent_operation_scope_service::authorize(
        &auth.assistant_operation_scopes,
        &row.id,
        Some(catalog),
        None,
        method,
        &canonical,
        false,
        false,
    )
    .is_ok()
        && crate::services::agent_operation_scope_service::check_inputs(
            &auth.assistant_operation_scopes,
            &row.id,
            Some(catalog),
            None,
            method,
            &canonical,
            query,
            body,
            headers.get("content-type").and_then(|v| v.to_str().ok()),
        )
        .is_ok())
}

use crate::services::{
    agent_binding_service, platform_key_service, proxy_service, user_service_service,
};

/// A proposal for the ordinary exact resolver, never authority to dispatch.
#[derive(Clone)]
pub(crate) struct ModelChoice {
    pub(crate) id: String,
    pub(crate) slug: String,
    catalog: String,
    revision: String,
    projection: String,
}

impl ModelChoice {
    pub(crate) fn matches(&self, resolved: &proxy_service::UserServiceResolution) -> bool {
        resolved.master_credential
            && resolved.org_routing.is_none()
            && resolved.pool_selection.is_none()
            && resolved.node_id.is_none()
            && resolved.api_key_id.is_none()
            && resolved.user_service_id == self.id
            && resolved.target.service.id == self.catalog
            && resolved.target.service.inference.is_some()
            && resolved.master_credential_revision.as_ref() == Some(&self.revision)
            && execution_projection_digest(&resolved.target, false) == self.projection
    }
}

/// Only the canonical personal platform slug can stand for a model family.
/// Compare read-only resolutions before loading any alternative credential.
/// Unproven equivalence leaves the original proposal to the ordinary gate.
pub(crate) async fn default_model_choice(
    state: &crate::AppState,
    auth: &crate::mw::auth::AuthUser,
    original: &str,
    slug: &str,
    path: &str,
    headers: &axum::http::HeaderMap,
    body: &[u8],
) -> AppResult<Option<ModelChoice>> {
    let Some(chat) = auth.assistant_chat.as_deref() else {
        return Ok(None);
    };
    let db = &state.db;
    let Some(base) = user_service_service::find_user_service_by_id(db, original).await? else {
        return Ok(None);
    };
    let Some(catalog) = base.catalog_service_id.as_deref() else {
        return Ok(None);
    };
    let platform = |row: &UserService| {
        row.user_id == chat.user_id
            && row.is_active
            && row.service_type == "http"
            && row.node_id.is_none()
            && platform_key_service::binding(row) == "platform"
    };
    if !platform(&base) || base.slug != slug {
        return Ok(None);
    }
    let mut rows: Vec<_> = user_service_service::list_user_services_with_sources_selected_in_group(
        db,
        &chat.user_id,
        false,
        false,
        &[],
        user_service_service::ServiceSelection {
            ids: None,
            catalog_service_id: Some(catalog),
        },
    )
    .await?
    .into_iter()
    .map(|r| r.service)
    .collect();
    if rows.len() < 2 || !rows.iter().any(|r| r.id == original) {
        return Ok(None);
    }
    let selected = selection::selected(db, chat).await?;
    let selected_id = selected
        .as_ref()
        .filter(|r| r.get_str("catalog_service_id") == Ok(catalog))
        .and_then(|r| r.get_str("connection_id").ok());
    if let Some(selection) = &selected
        && (selection.get_str("selection_source") != Ok("owner") || selected_id == Some(original))
    {
        return Ok(None);
    }
    order_candidates(db, &chat.user_id, &mut rows, selected_id).await?;
    let mut eligible = rows.iter();
    let candidate = loop {
        let Some(row) = eligible.next() else {
            return Ok(None);
        };
        if permits_request(auth, row, catalog, "POST", path, None, body, headers)? {
            break row;
        }
    };
    if candidate.id == original
        || !platform(candidate)
        || !permits_request(auth, &base, catalog, "POST", path, None, body, headers)?
    {
        return Ok(None);
    }
    for row in [&base, candidate] {
        if agent_binding_service::resolve_credential_override(
            db,
            &chat.api_key_id,
            &row.id,
            &chat.user_id,
        )
        .await?
        .is_some()
        {
            return Ok(None);
        }
    }
    let snapshot = async |row: &UserService| {
        proxy_service::read_proxy_authority_snapshot_by_user_service_id(
            db,
            &state.encryption_keys,
            &chat.user_id,
            &row.id,
            Some(&row.slug),
        )
        .await
    };
    let Some(source) = snapshot(&base).await? else {
        return Ok(None);
    };
    if source.catalog_service_slug.as_deref() != Some(slug)
        || !source.master_credential
        || source.org_routing.is_some()
        || source.target.service.id != catalog
        || !assistant_model_transport(
            auth,
            &source.target.service,
            "POST",
            path,
            None,
            headers,
            body,
            None,
        )
    {
        return Ok(None);
    }
    let Some(revision) = source.master_credential_revision else {
        return Ok(None);
    };
    let choice = ModelChoice {
        id: candidate.id.clone(),
        slug: candidate.slug.clone(),
        catalog: catalog.to_owned(),
        revision,
        projection: execution_projection_digest(&source.target, false),
    };
    let other = match snapshot(candidate).await {
        Ok(Some(row)) => row,
        Err(e @ AppError::DatabaseError(_)) => return Err(e),
        _ => return Ok(None),
    };
    Ok(choice.matches(&other).then_some(choice))
}
