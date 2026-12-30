//! Startup sync of hosted catalog overlay specs into `ServiceEndpoint` rows.
//!
//! `/api/v1/mcp/config` publishes operations for catalog-backed user
//! services exclusively from pre-parsed `ServiceEndpoint` rows, and
//! consumers like Aevatar workflow admission fail closed on services with
//! an empty operation set (issue #1290). Historically those rows only
//! existed after an admin manually called
//! `POST /services/{id}/discover-endpoints`, so seeded services published
//! nothing. This sync parses every embedded overlay from
//! `catalog_spec_registry` at startup and additively upserts the resulting
//! endpoints, making the in-tree overlay the source of truth for
//! seeded-endpoint definitions:
//!
//! - endpoints named by the overlay are created or updated to match it;
//! - endpoints an admin added under other names are never touched or
//!   soft-deleted (unlike the admin discover-endpoints route, which
//!   reconciles the full set).

use futures::TryStreamExt;
use mongodb::bson::doc;

use crate::errors::AppResult;
use crate::models::downstream_service::{
    COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
};
use crate::services::service_endpoint_service::{
    EndpointInput, Mutation, commit_mutation, validate_request_content_type,
    validate_response_contract,
};
use crate::services::{catalog_spec_registry, openapi_parser};

pub(crate) const GITHUB_FILE_WRITE: &str = "catalog:github-file-write-v1";
pub(crate) const GITHUB_PR_WRITE: &str = "catalog:github-pr-write-v1";
pub(crate) const GITHUB_ACTIONS_WRITE: &str = "catalog:github-actions-write-v1";

pub(crate) const GITHUB_GIT_WRITE: &str = "catalog:github-git-write-v1";

pub(super) fn github_git_write(method: &str, path: &str) -> bool {
    matches!(
        (method, path),
        (
            "POST",
            "/repos/{owner}/{repo}/git/blobs"
                | "/repos/{owner}/{repo}/git/trees"
                | "/repos/{owner}/{repo}/git/commits"
        ) | ("PATCH", catalog_spec_registry::GITHUB_REFS)
    )
}

// Old readers have the stored risk and HTTP method but look up destructive
// and changes-existing marks in their own compiled overlay. They also lack
// the required branch and checked-head guards for the two PUTs.
fn github_capability(slug: &str, op: &EndpointInput) -> Option<&'static str> {
    if github_git_write(&op.method, &op.path) {
        return Some(GITHUB_GIT_WRITE);
    }
    match (op.method.as_str(), op.path.as_str()) {
        ("PUT", catalog_spec_registry::GITHUB_CONTENTS) => Some(GITHUB_FILE_WRITE),
        ("PUT", catalog_spec_registry::GITHUB_MERGE) => Some(GITHUB_PR_WRITE),
        ("GET", catalog_spec_registry::GITHUB_JOB_LOG) => Some(GITHUB_ACTIONS_WRITE),
        // DELETE is already destructive. PATCH and enabling a workflow
        // already require guest all. Creating a new variable is a create.
        ("PUT", "/repos/{owner}/{repo}/actions/workflows/{workflow_id}/disable") => {
            Some(GITHUB_ACTIONS_WRITE)
        }
        ("POST", _) => {
            let marks =
                catalog_spec_registry::operation_marks(slug, &op.method, &op.path, &op.name);
            (marks.changes_existing == Some(true)).then_some(
                if op.path.starts_with("/repos/{owner}/{repo}/actions/")
                    && op.name != "rerun_failed_jobs"
                {
                    GITHUB_ACTIONS_WRITE
                } else {
                    GITHUB_PR_WRITE
                },
            )
        }
        _ => None,
    }
}

// ServiceEndpoint has no field-level edit history. Match the complete
// stock summary and description from #4038, including the parser's separator.
// An administrator's different text (including a cleared field) wins.
pub(super) fn github_stock_description(name: &str, description: Option<&str>) -> bool {
    let stock = match name {
        "list_issue_comments" => {
            "List conversation comments on an issue or pull request\n\nRead the discussion before replying. For comments on diff lines use list_pull_request_review_comments."
        }
        "create_ref" => {
            "Create a Git branch or tag from a SHA\n\nCreate a new reference without changing existing refs. For a branch use refs/heads/feature/x and the base branch commit SHA from get_ref. If the ref already exists, check it before continuing."
        }
        "create_or_update_file" => {
            "Commit a file to a named branch\n\nCreate or replace one file in a GitHub repository. Only write to the default branch if the owner explicitly names it. To replace a file, first call get_file_contents with ref set to the target branch for its blob SHA."
        }
        "list_labels" => {
            "List repository labels\n\nFind the label names available for issues and pull requests before using add_labels."
        }
        "list_pull_request_files" => {
            "List changed files in a pull request\n\nInspect file changes and available diff patches before reviewing. Page through large changes and check the head SHA again before submitting."
        }
        "list_pull_request_reviews" => {
            "List submitted and pending pull request reviews\n\nCheck reviewer decisions and their commit IDs against the current head. Read inline feedback separately with list_pull_request_review_comments."
        }
        "get_combined_status" => {
            "Get combined commit status for a ref\n\nCheck the combined state of commit status contexts for the reviewed head. Also inspect check runs with list_check_runs_for_ref."
        }
        "get_workflow_run" => {
            "Get a GitHub Actions workflow run\n\nCheck the status, conclusion, head SHA and attempt of one workflow run before acting on it."
        }
        "compare_commits" => {
            "Compare two commits or branches\n\nInspect the commits and changed files between a base and a head before opening or reviewing a pull request."
        }
        "update_pull_request_branch" => {
            "Update a pull request branch from its base\n\nMerge the latest base into the pull request branch. Pass its current head SHA and recheck the resulting head, reviews and CI before merging."
        }
        "rerun_failed_jobs" => {
            "Rerun failed GitHub Actions jobs\n\nRetry failed jobs and their dependent jobs in the selected run after inspecting failures. This can repeat workflow side effects."
        }
        "merge_pull_request" => {
            "Merge a pull request at the checked head SHA\n\nMerge only after verifying reviews and checks for head.sha. GitHub refuses a changed head. A draft must be marked ready on GitHub first."
        }
        "delete_ref" => {
            "Delete a Git branch reference\n\nDelete only a branch whose work is merged or that the owner explicitly names for deletion. Verify the repository and exact ref with get_ref first."
        }
        _ => return false,
    };
    description == Some(stock)
}

type DeferredCatalogs = std::collections::BTreeMap<&'static str, Vec<&'static str>>;

/// Materialize `ServiceEndpoint` rows for every seeded catalog service
/// that has a hosted overlay spec. Idempotent; called at startup after
/// `seed_default_services`.
pub async fn sync_seeded_service_endpoints(db: &mongodb::Database) -> AppResult<()> {
    let deferred = sync_seeded_slugs(db, catalog_spec_registry::hydrated_slugs(), None).await?;
    for (capability, pending) in deferred {
        // Startup sync precedes the first fleet heartbeat. Retry only the
        // deferred catalogs once the old readers have drained.
        let db = db.clone();
        super::shutdown::process().spawn_recurring(
            super::job_health::mongo::DbJob::Catalog,
            async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                    let Some(_work) = super::shutdown::process().background() else {
                        return;
                    };
                    if super::security_readiness_service::require_serving(&db, capability)
                        .await
                        .is_err()
                    {
                        continue;
                    }
                    match sync_seeded_slugs(&db, pending.iter().copied(), Some(capability)).await {
                        Ok(_) => return,
                        Err(error) => tracing::warn!(
                            capability,
                            code = error.error_code(),
                            "Deferred GitHub catalog sync failed"
                        ),
                    }
                }
            },
        );
    }
    Ok(())
}

async fn sync_seeded_slugs(
    db: &mongodb::Database,
    slugs: impl Iterator<Item = &'static str>,
    retry: Option<&'static str>,
) -> AppResult<DeferredCatalogs> {
    let mut pending = DeferredCatalogs::new();
    let service_col = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);

    for slug in slugs {
        // A hosted async overlay is also explicitly registered for administrator-
        // created catalog rows. Remote specs never supply these contracts.
        let owns_async_contract = catalog_spec_registry::spec_for_slug(slug).is_some_and(|spec| {
            spec["paths"].as_object().is_some_and(|paths| {
                paths.values().any(|item| {
                    item.as_object().is_some_and(|ops| {
                        ops.values()
                            .any(|op| op.get("x-nyxid-async-operation").is_some())
                    })
                })
            })
        });
        let mut filter = doc! {"slug": slug};
        if !owns_async_contract {
            filter.insert("created_by", "system");
        }
        let Some(service) = service_col.find_one(filter).await? else {
            continue; // Service not seeded on this deployment
        };
        if service.tools_manager_created
            || crate::services::retired_service_service::is_retired(&service)
        {
            continue;
        }

        let mut inputs = match hosted_endpoint_inputs(&service) {
            Ok(inputs) => inputs,
            Err(error) => {
                // Embedded specs are validated by unit tests; reaching this
                // arm means a broken overlay shipped. Keep the deployment
                // booting and surface the defect loudly.
                tracing::error!(slug, %error, "Embedded catalog spec failed to parse; skipping endpoint sync");
                continue;
            }
        };

        if let Some(capability) = retry {
            inputs.retain(|op| github_capability(slug, op) == Some(capability));
        } else if catalog_spec_registry::spec_key_for_slug(slug) == Some("github") {
            for capability in [
                GITHUB_FILE_WRITE,
                GITHUB_PR_WRITE,
                GITHUB_ACTIONS_WRITE,
                GITHUB_GIT_WRITE,
            ] {
                if super::security_readiness_service::require_serving(db, capability)
                    .await
                    .is_err()
                {
                    inputs.retain(|op| github_capability(slug, op) != Some(capability));
                    pending.entry(capability).or_default().push(slug);
                }
            }
        }

        #[cfg(test)]
        if let Ok((arrived, resume)) = tests::OVERLAY_GATE.try_with(Clone::clone) {
            arrived.wait().await;
            resume.notified().await;
        }
        let count = inputs.len();
        commit_mutation(
            db,
            &service,
            None,
            Mutation::Reconcile {
                inputs,
                authoritative: false,
            },
            require_audit_key(super::audit_service::audit_chain_hmac_key())?,
        )
        .await?;
        if retry.is_none() {
            super::credential_verification::seed_declaration(db, &service).await?;
        }
        tracing::debug!(
            slug,
            service_id = %service.id,
            endpoint_count = count,
            "Synced seeded catalog spec endpoints"
        );
    }

    Ok(pending)
}

/// Auto-run endpoint discovery for catalog services that have an
/// `openapi_spec_url` but never had `discover-endpoints` run.
///
/// Historically an admin could set a spec URL on a service and still get no
/// `ServiceEndpoint` rows (and therefore no MCP tools and no workflow
/// operations) until someone manually called
/// `POST /services/{id}/discover-endpoints`. This sweep closes that gap for
/// every active HTTP catalog service with a spec URL and **zero** endpoint
/// rows. Non-tool services with existing rows are left alone. Tools also
/// receive additive spec updates: existing publication is preserved, new
/// operations start as drafts, and rows absent from the spec are retained.
///
/// Spec fetches go through the hardened `fetch_spec_json` path (SSRF
/// checks, size limit, cache), so spec URLs on private/internal hosts are
/// not fetched automatically -- the manual admin discover-endpoints route
/// remains the path for those. Failures are logged per service and never
/// abort the sweep.
pub async fn sync_spec_backed_service_endpoints(db: &mongodb::Database) -> AppResult<()> {
    let service_col = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
    let services: Vec<DownstreamService> = service_col
        .find(doc! {
            "is_active": true,
            "service_type": "http",
            "$or": [{"service_category": {"$ne": "internal"}}, {"offering_kind": "tool"}],
            "openapi_spec_url": { "$type": "string", "$ne": "" },
        })
        .await?
        .try_collect()
        .await?;

    for service in services {
        let Some(_work) = super::shutdown::process().background() else {
            break;
        };
        sync_service_endpoints_from_spec_url(db, &service).await;
    }
    Ok(())
}

/// Fire-and-forget wrapper for the admin create/update handlers: re-reads
/// the service and syncs Tool specs or discovers empty legacy services so
/// a slow or unreachable spec URL never delays the HTTP response.
pub fn spawn_spec_endpoint_sync(db: mongodb::Database, service_id: String) {
    crate::services::shutdown::process().spawn(async move {
        let service = match db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "_id": &service_id, "is_active": true, "service_type": "http" })
            .await
        {
            Ok(Some(service)) => service,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(service_id = %service_id, %error, "Spec endpoint sync: failed to load service");
                return;
            }
        };
        if !should_auto_sync_service_endpoints(&service) {
            return;
        }
        sync_service_endpoints_from_spec_url(&db, &service).await;
    });
}

/// Additive Tool sync or zero-row-guarded legacy discovery. Logs and returns on any
/// failure instead of erroring so callers (startup sweep, admin handlers)
/// are never blocked by a broken spec URL.
enum SpecSyncAttempt {
    Complete,
    ParentChanged,
}

async fn sync_service_endpoints_from_spec_url(db: &mongodb::Database, service: &DownstreamService) {
    let mut observed = service.clone();
    for attempt in 0..=2 {
        if matches!(
            sync_spec_attempt(db, &observed).await,
            SpecSyncAttempt::Complete
        ) {
            return;
        }
        if attempt == 2 {
            tracing::warn!(service_id = %observed.id, "Spec endpoint sync: parent changed on all three attempts");
            return;
        }
        observed = match db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! {"_id": &observed.id, "is_active": true})
            .await
        {
            Ok(Some(current)) => current,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(service_id = %observed.id, %error, "Spec endpoint sync: failed to reload changed parent");
                return;
            }
        };
    }
}

async fn sync_spec_attempt(db: &mongodb::Database, service: &DownstreamService) -> SpecSyncAttempt {
    if !should_auto_sync_service_endpoints(service) {
        return SpecSyncAttempt::Complete;
    }
    let Some(spec_url) = service.openapi_spec_url.as_deref() else {
        return SpecSyncAttempt::Complete;
    };

    let existing_rows = match db
        .collection::<crate::models::service_endpoint::ServiceEndpoint>(
            crate::models::service_endpoint::COLLECTION_NAME,
        )
        .count_documents(doc! { "service_id": &service.id })
        .await
    {
        Ok(count) => count,
        Err(error) => {
            tracing::warn!(slug = %service.slug, %error, "Spec endpoint sync: failed to count endpoints");
            return SpecSyncAttempt::Complete;
        }
    };
    let is_tool = service.offering_kind == crate::models::downstream_service::OfferingKind::Tool;
    if existing_rows > 0 && !is_tool {
        return SpecSyncAttempt::Complete; // Legacy discovery leaves existing curated services alone.
    }

    let spec = match crate::services::api_docs_service::fetch_spec_json(spec_url).await {
        Ok(spec) => spec,
        Err(error) => {
            tracing::warn!(
                slug = %service.slug,
                spec_url = %crate::services::url_validation::url_host_for_logs(spec_url),
                %error,
                "Spec endpoint sync: failed to fetch OpenAPI spec; run discover-endpoints manually"
            );
            return SpecSyncAttempt::Complete;
        }
    };

    let inputs = match if is_tool {
        destination_endpoint_inputs(service, &spec).and_then(|mut inputs| {
            if !super::api_docs_service::hosted_catalog_spec_for_url(spec_url)?
                .is_some_and(|hosted| hosted.as_ref() == spec.as_ref())
            {
                for input in &mut inputs {
                    input.async_operation = None;
                }
            }
            Ok(inputs)
        })
    } else {
        endpoint_inputs_from_spec_url(&spec, spec_url)
    } {
        Ok(inputs) if !inputs.is_empty() => inputs,
        Ok(_) => {
            tracing::warn!(slug = %service.slug, "Spec endpoint sync: spec contained no operations");
            return SpecSyncAttempt::Complete;
        }
        Err(error) => {
            tracing::warn!(slug = %service.slug, %error, "Spec endpoint sync: spec failed validation");
            return SpecSyncAttempt::Complete;
        }
    };

    #[cfg(test)]
    if let Ok((arrived, resume, first)) = tests::FETCH_GATE.try_with(Clone::clone)
        && first.swap(false, std::sync::atomic::Ordering::SeqCst)
    {
        arrived.wait().await;
        resume.notified().await;
    }
    #[cfg(test)]
    tests::change_parent_after_fetch(db, service).await;
    let count = inputs.len();
    match commit_spec_inputs(
        db,
        service,
        inputs,
        !is_tool,
        super::audit_service::audit_chain_hmac_key(),
    )
    .await
    {
        Ok(false) => return SpecSyncAttempt::ParentChanged,
        Ok(true) => {
            tracing::info!(
                slug = %service.slug,
                service_id = %service.id,
                endpoint_count = count,
                "Auto-discovered service endpoints from openapi_spec_url"
            );
        }
        Err(error) => {
            tracing::warn!(slug = %service.slug, %error, "Spec endpoint sync: failed to upsert endpoints");
        }
    }
    SpecSyncAttempt::Complete
}

pub fn should_auto_sync_service_endpoints(service: &DownstreamService) -> bool {
    !service.tools_manager_created
        && !crate::services::retired_service_service::is_retired(service)
        && service.is_active
        && service.service_type == "http"
        && (service.service_category != "internal"
            || service.offering_kind == crate::models::downstream_service::OfferingKind::Tool)
        && service
            .openapi_spec_url
            .as_deref()
            .is_some_and(|url| !url.is_empty())
}

/// Background mutations require the same initialized audit key as user writes.
async fn commit_spec_inputs(
    db: &mongodb::Database,
    observed: &DownstreamService,
    inputs: Vec<EndpointInput>,
    require_empty: bool,
    audit_key: Option<&[u8]>,
) -> AppResult<bool> {
    super::service_endpoint_service::commit_spec_sync(
        db,
        observed,
        inputs,
        require_empty,
        require_audit_key(audit_key)?,
    )
    .await
}

fn require_audit_key(audit_key: Option<&[u8]>) -> AppResult<&[u8]> {
    audit_key.filter(|key| key.len() == 32).ok_or_else(|| {
        crate::errors::AppError::Internal(
            "Catalog spec sync requires the initialized audit-chain key".into(),
        )
    })
}

#[cfg(test)]
fn seeded_endpoint_inputs(slug: &str) -> AppResult<Vec<EndpointInput>> {
    let spec = catalog_spec_registry::spec_for_slug(slug).ok_or_else(|| {
        crate::errors::AppError::Internal(format!("no hosted catalog spec registered for '{slug}'"))
    })?;
    let mut service = crate::models::downstream_service::test_helpers::dummy_service();
    service.slug = slug.into();
    service.base_url = spec["servers"][0]["url"]
        .as_str()
        .unwrap_or("https://example.com")
        .into();
    if super::google_workspace::GoogleProduct::from_slug(slug)
        .is_some_and(|product| product.has_editor_destinations())
    {
        service.destination_targets = super::destination_routing::workspace_targets();
    }
    hosted_endpoint_inputs(&service)
}

fn hosted_endpoint_inputs(service: &DownstreamService) -> AppResult<Vec<EndpointInput>> {
    let spec = catalog_spec_registry::spec_for_slug(&service.slug)
        .ok_or_else(|| crate::errors::AppError::Internal("Missing hosted catalog spec".into()))?;
    destination_endpoint_inputs(service, &spec)
}

#[cfg(test)]
thread_local! {
    pub(super) static HOSTED_COMPILATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn destination_endpoint_inputs(
    service: &DownstreamService,
    spec: &serde_json::Value,
) -> AppResult<Vec<EndpointInput>> {
    #[cfg(test)]
    HOSTED_COMPILATIONS.set(HOSTED_COMPILATIONS.get() + 1);
    // Embedded nested servers select an exact origin. Reject invalid selectors
    // before parsing can discard a path, credentials, or an alternative host.
    if let Some(paths) = spec["paths"].as_object() {
        for item in paths.values() {
            for scope in std::iter::once(item).chain(
                [
                    "get", "post", "put", "patch", "delete", "head", "options", "trace",
                ]
                .iter()
                .filter_map(|method| item.get(*method)),
            ) {
                if let Some(servers) = scope.get("servers") {
                    let servers = servers
                        .as_array()
                        .filter(|values| values.len() == 1)
                        .ok_or_else(|| {
                            crate::errors::AppError::ValidationError(
                                "Hosted nested servers must select one exact origin".into(),
                            )
                        })?;
                    let value = servers[0]["url"].as_str().ok_or_else(|| {
                        crate::errors::AppError::ValidationError(
                            "Hosted server URL is required".into(),
                        )
                    })?;
                    super::destination_routing::normalize_origin(value)?;
                }
            }
        }
    }
    let mut parsed = openapi_parser::parse_hosted_openapi_spec_value(spec)?;
    let origins: Vec<_> = parsed.iter_mut().map(|ep| ep.origin.take()).collect();
    let mut inputs = Vec::new();
    let root_origin = spec["servers"][0]["url"]
        .as_str()
        .and_then(|url| url::Url::parse(url).ok())
        .map(|url| url.origin().ascii_serialization());
    let product = super::google_workspace::GoogleProduct::from_slug(&service.slug)
        .filter(|product| product.has_editor_destinations());
    let recognized = super::destination_routing::workspace_targets();
    let mut missing_target_ids = std::collections::BTreeSet::new();
    let mut skipped_operation_count = 0;
    for (mut input, origin) in endpoint_inputs_from_parsed(parsed)?
        .into_iter()
        .zip(origins)
    {
        if origin != root_origin {
            let origin = origin.ok_or_else(|| {
                crate::errors::AppError::ValidationError(
                    "Hosted operation has no exact origin".into(),
                )
            })?;
            input.target_id = service
                .destination_targets
                .iter()
                .find(|(_, allowed)| **allowed == origin)
                .map(|(id, _)| id.clone());
            if input.target_id.is_none() {
                if let Some((id, _)) = recognized.iter().find(|(_, allowed)| **allowed == origin)
                    && product.is_some()
                {
                    missing_target_ids.insert(id);
                    skipped_operation_count += 1;
                    continue;
                }
                return Err(crate::errors::AppError::ValidationError(
                    "Hosted operation origin is outside the service destination map".into(),
                ));
            }
        }
        input.async_operation = spec["paths"][&input.path][input.method.to_ascii_lowercase()]
            .get("x-nyxid-async-operation")
            .map(|value| {
                serde_json::from_value(value.clone()).map_err(|_| {
                    crate::errors::AppError::ValidationError(
                        "Invalid async operation contract".into(),
                    )
                })
            })
            .transpose()?;
        if let Some(contract) = &input.async_operation {
            super::async_service_operation::validate_contract(contract, spec)?;
        }
        inputs.push(input);
    }
    if skipped_operation_count > 0 {
        let product = product.expect("only recognized Google editors can be skipped");
        let policy_state = if service.proxy_operation_policy.as_ref()
            == Some(&product.legacy_operation_policy()?)
        {
            "legacy_default"
        } else if service.proxy_operation_policy.as_ref() == Some(&product.operation_policy()?) {
            "activated"
        } else {
            "custom"
        };
        tracing::warn!(slug = %service.slug, service_id = %service.id, skipped_operation_count,
            ?missing_target_ids, policy_state, reason = "editor_destinations_not_activated",
            "Google editor destinations were not activated; syncing available operations");
    }
    Ok(inputs)
}

/// Parse and validate an OpenAPI document into endpoint inputs, applying
/// the same per-endpoint validation as the admin discover-endpoints route.
fn endpoint_inputs_from_parsed(
    parsed: Vec<openapi_parser::ParsedEndpoint>,
) -> AppResult<Vec<EndpointInput>> {
    let mut inputs = Vec::new();
    for endpoint in parsed {
        if let Some(content_type) = endpoint.request_content_type.as_deref() {
            validate_request_content_type(content_type)?;
        }
        validate_response_contract(&endpoint.response)?;

        inputs.push(EndpointInput {
            data_scope: None,
            cost_class: None,
            execution: Default::default(),
            async_operation: None,
            target_id: None,
            name: endpoint.name,
            description: endpoint.description,
            method: endpoint.method,
            path: endpoint.path,
            parameters: endpoint.parameters,
            request_body_schema: endpoint.request_body_schema,
            request_content_type: endpoint.request_content_type,
            request_body_required: endpoint.request_body_required,
            response_description: None,
            response: endpoint.response,
            risk: endpoint.risk,
            supports_idempotency_key: endpoint.supports_idempotency_key,
        });
    }
    Ok(inputs)
}

/// Remote discovery discards async annotations. Only the compiled URL resolver
/// may restore them, matching the operation's exact method and path.
pub(crate) fn annotate_hosted_async_inputs(
    spec_url: &str,
    inputs: &mut [EndpointInput],
) -> AppResult<()> {
    let Some(spec) = super::api_docs_service::hosted_catalog_spec_for_url(spec_url)? else {
        return Ok(());
    };
    for input in inputs {
        if let Some(value) = spec["paths"][&input.path][input.method.to_ascii_lowercase()]
            .get("x-nyxid-async-operation")
        {
            let contract = serde_json::from_value(value.clone()).map_err(|_| {
                crate::errors::AppError::ValidationError("Invalid async operation contract".into())
            })?;
            super::async_service_operation::validate_contract(&contract, &spec)?;
            input.async_operation = Some(contract);
        }
    }
    Ok(())
}
fn endpoint_inputs_from_spec_url(
    spec: &serde_json::Value,
    spec_url: &str,
) -> AppResult<Vec<EndpointInput>> {
    // URL-aware parsing: compiled overlays honour NyxID extensions (path
    // segments); remote documents never do. Async contracts are then restored
    // only from the compiled overlay for this URL.
    let mut inputs =
        endpoint_inputs_from_parsed(openapi_parser::parse_openapi_spec_for_url(spec, spec_url)?)?;
    // Only the exact compiled overlay may carry async contracts.
    if super::api_docs_service::hosted_catalog_spec_for_url(spec_url)?
        .is_some_and(|hosted| hosted.as_ref() == spec)
    {
        annotate_hosted_async_inputs(spec_url, &mut inputs)?;
    }
    Ok(inputs)
}

#[cfg(test)]
mod tests {
    tokio::task_local! {
        pub(super) static OVERLAY_GATE: (std::sync::Arc<tokio::sync::Barrier>, std::sync::Arc<tokio::sync::Notify>);
        pub(super) static PARENT_EDITS: (String, std::sync::Arc<std::sync::atomic::AtomicUsize>);
    }

    pub(super) async fn change_parent_after_fetch(
        db: &mongodb::Database,
        service: &DownstreamService,
    ) {
        let Ok((mode, attempts)) = PARENT_EDITS.try_with(Clone::clone) else {
            return;
        };
        let attempt = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if attempt > 0 && mode != "churn" {
            return;
        }
        let mut fields = doc! {"updated_at": mongodb::bson::DateTime::from_chrono(service.updated_at + chrono::Duration::seconds(1))};
        if mode == "url" {
            fields.insert(
                "openapi_spec_url",
                format!("https://example.com/{}/new.json", service.id),
            );
        }
        if mode == "inactive" {
            fields.insert("is_active", false);
        }
        if mode == "no_url" {
            fields.insert("openapi_spec_url", mongodb::bson::Bson::Null);
        }
        if mode == "rows" {
            let input = endpoint_inputs_from_spec_url(&serde_json::json!({"openapi":"3.1.0","info":{"title":"Curated","version":"1"},"paths":{
                "/curated":{"get":{"operationId":"curated","responses":{"200":{"description":"ok"}}}}
            }}),service.openapi_spec_url.as_deref().unwrap()).unwrap().remove(0);
            commit_mutation(db, service, None, Mutation::Create(input), &[2; 32])
                .await
                .unwrap();
        }
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .update_one(doc! {"_id":&service.id}, doc! {"$set":fields})
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn round2_overlay_sync_survives_unrelated_parent_update() {
        Box::pin(async {
            let db = crate::test_utils::connect_transaction_test_database("overlay_parent_edit").await;
            super::super::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new([2;32]));
            let mut service = crate::models::downstream_service::test_helpers::dummy_service();
            service.id = uuid::Uuid::new_v4().to_string(); service.slug = "api-lark-bot".into(); service.created_by = "system".into();
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES).insert_one(&service).await.unwrap();
            let expected = hosted_endpoint_inputs(&service).unwrap().len();
            let gate = (std::sync::Arc::new(tokio::sync::Barrier::new(2)), std::sync::Arc::new(tokio::sync::Notify::new()));
            let (result, ()) = tokio::join!(OVERLAY_GATE.scope(gate.clone(), sync_seeded_service_endpoints(&db)), async {
                gate.0.wait().await;
                db.collection::<DownstreamService>(DOWNSTREAM_SERVICES).update_one(doc!{"_id":&service.id},
                    doc!{"$set":{"updated_at":mongodb::bson::DateTime::from_chrono(service.updated_at+chrono::Duration::seconds(1))}}).await.unwrap();
                gate.1.notify_one();
            });
            result.unwrap();
            let rows = super::super::service_endpoint_service::list_all_endpoints(&db,&service.id).await.unwrap();
            assert_eq!(rows.len(),expected,"an embedded overlay remains valid after an unrelated parent write");
            db.drop().await.unwrap();
        }).await;
    }

    async fn spec_retry_case(mode: &str) {
        let db = crate::test_utils::connect_transaction_test_database("spec_retry").await;
        let _cache = super::super::api_docs_service::SpecCacheTestGuard::acquire();
        super::super::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new([2; 32]));
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.slug = "retry-spec".into();
        service.openapi_spec_url = Some(format!("https://example.com/{}/old.json", service.id));
        let spec = |path: &str| {
            serde_json::json!({"openapi":"3.1.0","info":{"title":"Retry","version":"1"},
            "paths":{path:{"get":{"operationId":"read_item","responses":{"200":{"description":"ok"}}}}}})
        };
        super::super::api_docs_service::cache_test_spec(
            service.openapi_spec_url.as_ref().unwrap(),
            None,
            spec("/old"),
        );
        super::super::api_docs_service::cache_test_spec(
            &format!("https://example.com/{}/new.json", service.id),
            None,
            spec("/new"),
        );
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        PARENT_EDITS
            .scope(
                (mode.into(), attempts.clone()),
                sync_service_endpoints_from_spec_url(&db, &service),
            )
            .await;
        let rows = super::super::service_endpoint_service::list_all_endpoints(&db, &service.id)
            .await
            .unwrap();
        if matches!(mode, "inactive" | "no_url" | "rows") {
            assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
            if mode == "rows" {
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].path, "/curated");
            } else {
                assert!(rows.is_empty());
            }
        } else if mode == "churn" {
            assert!(rows.is_empty(), "no stale rows may be written");
            assert_eq!(
                attempts.load(std::sync::atomic::Ordering::SeqCst),
                3,
                "one attempt and two bounded retries"
            );
        } else {
            assert_eq!(
                rows.len(),
                1,
                "the same sync call must retry the changed parent"
            );
            assert_eq!(rows[0].path, if mode == "url" { "/new" } else { "/old" });
            assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn round2_spec_sync_retries_unrelated_parent_edit() {
        Box::pin(spec_retry_case("unrelated")).await;
    }
    #[tokio::test]
    async fn round2_spec_sync_retries_new_url_in_same_call() {
        Box::pin(spec_retry_case("url")).await;
    }
    #[tokio::test]
    async fn round2_spec_sync_stops_after_two_retries() {
        Box::pin(spec_retry_case("churn")).await;
    }
    #[tokio::test]
    async fn spec_retry_stops_when_parent_is_inactive_url_is_gone_or_rows_exist() {
        for mode in ["inactive", "no_url", "rows"] {
            Box::pin(spec_retry_case(mode)).await;
        }
    }

    tokio::task_local! {
        pub(super) static FETCH_GATE: (std::sync::Arc<tokio::sync::Barrier>, std::sync::Arc<tokio::sync::Notify>, std::sync::Arc<std::sync::atomic::AtomicBool>);
    }

    async fn spec_sync_race(mode: &str) {
        let curated = mode == "curated";
        use crate::models::downstream_service::OfferingKind;
        use std::sync::Arc;
        use tokio::sync::{Barrier, Notify};
        let db = crate::test_utils::connect_transaction_test_database("spec_fetch_race").await;
        let _cache = super::super::api_docs_service::SpecCacheTestGuard::acquire();
        super::super::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new([2; 32]));
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.slug = "race-spec".into();
        service.offering_kind = if curated {
            OfferingKind::AiService
        } else {
            OfferingKind::Tool
        };
        let old_url = format!("https://example.com/{}/old.json", service.id);
        let new_url = if mode == "same_url" {
            old_url.clone()
        } else {
            format!("https://example.com/{}/new.json", service.id)
        };
        service.openapi_spec_url = Some(old_url.clone());
        let spec = |path: &str| {
            serde_json::json!({"openapi":"3.1.0","info":{"title":"Race","version":"1"},
            "paths":{path:{"get":{"operationId":"read_item","responses":{"200":{"description":"ok"}}}}}})
        };
        super::super::api_docs_service::cache_test_spec(&old_url, None, spec("/old"));
        if mode != "same_url" {
            super::super::api_docs_service::cache_test_spec(&new_url, None, spec("/new"));
        }
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
        let service = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! {"_id":&service.id})
            .await
            .unwrap()
            .unwrap();
        let arrived = Arc::new(Barrier::new(2));
        let resume = Arc::new(Notify::new());
        tokio::join!(
            FETCH_GATE.scope(
                (
                    arrived.clone(),
                    resume.clone(),
                    std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true))
                ),
                sync_service_endpoints_from_spec_url(&db, &service)
            ),
            async {
                arrived.wait().await;
                if curated {
                    let input = endpoint_inputs_from_spec_url(&spec("/curated"), &old_url)
                        .unwrap()
                        .remove(0);
                    commit_mutation(&db, &service, None, Mutation::Create(input), &[2; 32])
                        .await
                        .unwrap();
                } else {
                    super::super::api_docs_service::cache_test_spec(&new_url, None, spec("/new"));
                    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES).update_one(doc!{"_id":&service.id},
                    doc!{"$set":{"openapi_spec_url":&new_url,"updated_at":mongodb::bson::DateTime::from_chrono(service.updated_at+chrono::Duration::seconds(1))}}).await.unwrap();
                    let newer = db
                        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                        .find_one(doc! {"_id":&service.id})
                        .await
                        .unwrap()
                        .unwrap();
                    sync_service_endpoints_from_spec_url(&db, &newer).await;
                }
                resume.notify_one();
            }
        );
        let rows = super::super::service_endpoint_service::list_all_endpoints(&db, &service.id)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].path,
            if curated { "/curated" } else { "/new" },
            "late discovery must preserve the newer commit"
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn spec_sync_rejects_changed_parent_with_same_url() {
        Box::pin(spec_sync_race("same_url")).await;
    }

    #[tokio::test]
    async fn superseded_spec_fetch_cannot_overwrite_newer_endpoints() {
        Box::pin(spec_sync_race("url")).await;
    }

    #[tokio::test]
    async fn initial_spec_discovery_cannot_overwrite_concurrent_curated_endpoint() {
        Box::pin(spec_sync_race("curated")).await;
    }

    use super::*;

    #[test]
    fn tools_manager_spec_discovery_requires_an_explicit_authorized_write() {
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.service_category = "internal".into();
        service.offering_kind = crate::models::downstream_service::OfferingKind::Tool;
        service.openapi_spec_url = Some("https://vendor.example/openapi.json".into());
        assert!(should_auto_sync_service_endpoints(&service));
        service.tools_manager_created = true;
        assert!(!should_auto_sync_service_endpoints(&service));
    }

    #[test]
    fn internal_services_are_never_auto_materialized_as_tools() {
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.slug = "platform-elevenlabs".to_string();
        service.service_category = "internal".to_string();
        service.openapi_spec_url = Some("https://api.elevenlabs.io/openapi.json".to_string());

        assert!(!should_auto_sync_service_endpoints(&service));
        assert!(crate::services::retired_service_service::is_retired(
            &service
        ));
    }

    #[test]
    fn catalog_spec_github_contents_retains_multisegment_parameter() {
        for slug in ["api-github", "api-github-pat"] {
            let inputs = seeded_endpoint_inputs(slug).unwrap();
            let operation = inputs
                .iter()
                .find(|op| op.name == "get_file_contents")
                .unwrap();
            let parameters = operation.parameters.as_ref().unwrap().as_array().unwrap();
            let path = parameters.iter().find(|p| p["name"] == "path").unwrap();
            assert_eq!(path["x-nyxid-path-segments"], true);
            for parameter in parameters.iter().filter(|p| p["name"] != "path") {
                assert!(parameter.get("x-nyxid-path-segments").is_none());
            }
        }
    }

    /// The `google` overlay gained Drive authoring by addition only. These
    /// operations existed before and are what deployed callers, stored
    /// bindings, and durable approvals are bound to: a changed method or path
    /// breaks them, and any contract edit bumps `operation_generation`, which
    /// invalidates durable exact-service approvals. Adding operations does
    /// neither.
    #[test]
    fn google_overlay_keeps_its_preexisting_operations_unchanged() {
        const PREEXISTING: &[(&str, &str, &str)] = &[
            ("get_userinfo", "GET", "/oauth2/v2/userinfo"),
            ("gmail_list_messages", "GET", "/gmail/v1/users/me/messages"),
            (
                "gmail_get_message",
                "GET",
                "/gmail/v1/users/me/messages/{id}",
            ),
            (
                "gmail_send_message",
                "POST",
                "/gmail/v1/users/me/messages/send",
            ),
            ("drive_list_files", "GET", "/drive/v3/files"),
            ("drive_get_file", "GET", "/drive/v3/files/{fileId}"),
            // Deliberately calendar-`primary`, not `{calendarId}`: switching to
            // the templated form would add a required path parameter.
            (
                "calendar_list_events",
                "GET",
                "/calendar/v3/calendars/primary/events",
            ),
            (
                "calendar_create_event",
                "POST",
                "/calendar/v3/calendars/primary/events",
            ),
        ];

        let inputs = seeded_endpoint_inputs("api-google").expect("google overlay parses");
        for (name, method, path) in PREEXISTING {
            let endpoint = inputs
                .iter()
                .find(|input| input.name == *name)
                .unwrap_or_else(|| panic!("api-google no longer publishes '{name}'"));
            assert_eq!(&endpoint.method, method, "'{name}' changed method");
            assert_eq!(&endpoint.path, path, "'{name}' changed path");
        }
    }

    /// Google Docs/Sheets/Slides bodies are written by uploading Markdown and
    /// letting Drive convert. That only works if the published operation asks
    /// for a text body: an `application/octet-stream` contract makes the MCP
    /// tool demand base64 bytes and send a binary Content-Type, which Drive
    /// will not convert into a native document.
    #[test]
    fn google_overlay_publishes_a_markdown_drive_content_write() {
        let inputs = seeded_endpoint_inputs("api-google").expect("google overlay parses");
        let write = inputs
            .iter()
            .find(|input| input.name == "drive_upload_file_content")
            .expect("api-google publishes drive_upload_file_content");
        assert_eq!(write.method, "PATCH");
        assert_eq!(write.path, "/upload/drive/v3/files/{fileId}");
        assert_eq!(
            write.request_content_type.as_deref(),
            Some("text/markdown"),
            "must request a Markdown body so Drive converts it"
        );
        for required in ["drive_create_file", "drive_export_file"] {
            assert!(
                inputs.iter().any(|input| input.name == required),
                "api-google must publish '{required}' to complete the authoring round trip"
            );
        }
    }

    #[test]
    fn async_contract_survives_hosted_discovery_but_never_remote_discovery() {
        let spec = catalog_spec_registry::spec_for_key("chrono-sandbox").unwrap();
        let remote =
            endpoint_inputs_from_spec_url(&spec, "https://sandbox.chrono-ai.fun/openapi.json")
                .unwrap();
        assert!(remote.iter().all(|e| e.async_operation.is_none()));
        let hosted = endpoint_inputs_from_spec_url(
            &spec,
            "https://nyx.example/api/v1/catalog-specs/chrono-sandbox/openapi.json",
        )
        .unwrap();
        let contract = hosted
            .iter()
            .find_map(|e| e.async_operation.as_ref())
            .unwrap();
        let mut bad = contract.clone();
        bad.result_operation = "execute_handler".into();
        assert!(super::super::async_service_operation::validate_contract(&bad, &spec).is_err());
        bad = contract.clone();
        bad.success_states = bad.failure_states.clone();
        assert!(super::super::async_service_operation::validate_contract(&bad, &spec).is_err());
    }

    #[test]
    fn every_hydrated_slug_produces_valid_endpoint_inputs() {
        for slug in catalog_spec_registry::hydrated_slugs() {
            let inputs = seeded_endpoint_inputs(slug)
                .unwrap_or_else(|error| panic!("slug '{slug}' failed: {error:?}"));
            assert!(!inputs.is_empty(), "slug '{slug}' produced no endpoints");
            for input in &inputs {
                assert!(
                    input.path.starts_with('/'),
                    "slug '{slug}' endpoint '{}' path must start with '/'",
                    input.name
                );
                assert!(
                    matches!(
                        input.method.as_str(),
                        "GET" | "POST" | "PUT" | "PATCH" | "DELETE"
                    ),
                    "slug '{slug}' endpoint '{}' has unsupported method {}",
                    input.name,
                    input.method
                );
            }
        }
    }

    #[test]
    fn workspace_overlay_cannot_expand_destination_map() {
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.slug = "api-google-workspace".into();
        service.destination_targets = super::super::destination_routing::workspace_targets();
        let mut spec = (*catalog_spec_registry::spec_for_slug(&service.slug).unwrap()).clone();
        assert_eq!(
            destination_endpoint_inputs(&service, &spec).unwrap().len(),
            38
        );
        for origin in [
            "https://outside.test",
            "https://docs.googleapis.com/path",
            "https://user:secret@docs.googleapis.com",
            "http://docs.googleapis.com",
        ] {
            spec["paths"]["/v1/documents/{documentId}:batchUpdate"]["servers"] =
                serde_json::json!([{"url":origin}]);
            assert!(
                destination_endpoint_inputs(&service, &spec).is_err(),
                "{origin}"
            );
        }
    }

    #[test]
    fn google_origin_filtering_rejects_missing_malformed_unknown_and_non_google_origins() {
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.slug = "api-google-drive".into();
        service.destination_targets.clear();
        let spec = catalog_spec_registry::spec_for_slug(&service.slug).unwrap();
        assert_eq!(
            destination_endpoint_inputs(&service, &spec).unwrap().len(),
            9
        );
        for servers in [
            serde_json::json!(null),
            serde_json::json!([]),
            serde_json::json!([{}]),
            serde_json::json!([{"url":"https://docs.googleapis.com"},{"url":"https://sheets.googleapis.com"}]),
            serde_json::json!([{"url":"https://unknown.googleapis.com"}]),
        ] {
            let mut bad = (*spec).clone();
            bad["paths"]["/v1/documents"]["servers"] = servers;
            assert!(destination_endpoint_inputs(&service, &bad).is_err());
        }
        service.slug = "custom".into();
        assert!(destination_endpoint_inputs(&service, &spec).is_err());
    }

    #[tokio::test]
    async fn lark_wiki_sync_four_slugs_adds_lookup_without_changing_existing_contracts_or_generations()
     {
        use super::super::service_endpoint_service::endpoint_from_input;
        use crate::models::service_endpoint::{COLLECTION_NAME, PublicationState, ServiceEndpoint};
        let db =
            crate::test_utils::connect_transaction_test_database("lark_wiki_catalog_sync").await;
        super::super::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new([2; 32]));
        let mut snapshots = Vec::new();
        for slug in ["api-lark", "api-lark-bot", "api-feishu", "api-feishu-bot"] {
            let mut service = crate::models::downstream_service::test_helpers::dummy_service();
            service.id = uuid::Uuid::new_v4().to_string();
            service.slug = slug.into();
            service.created_by = "system".into();
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&service)
                .await
                .unwrap();
            for input in hosted_endpoint_inputs(&service)
                .unwrap()
                .into_iter()
                .filter(|input| input.name != super::super::lark_wiki::OPERATION)
            {
                let row = endpoint_from_input(&service.id, input, PublicationState::Published);
                db.collection::<ServiceEndpoint>(COLLECTION_NAME)
                    .insert_one(&row)
                    .await
                    .unwrap();
                snapshots.push(row);
            }
        }
        sync_seeded_service_endpoints(&db).await.unwrap();
        for before in &snapshots {
            let after = db
                .collection::<ServiceEndpoint>(COLLECTION_NAME)
                .find_one(doc! {"_id":&before.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(after.operation_generation, before.operation_generation);
            assert_eq!(after.name, before.name);
            // Timestamps can advance during sync; all execution and publication fields must match.
            let mut before = mongodb::bson::to_document(before).unwrap();
            let mut after = mongodb::bson::to_document(&after).unwrap();
            before.remove("updated_at");
            after.remove("updated_at");
            assert_eq!(after, before);
        }
        let uploads: Vec<ServiceEndpoint> = db
            .collection::<ServiceEndpoint>(COLLECTION_NAME)
            .find(doc! {"name":super::super::lark_wiki::OPERATION})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(uploads.len(), 4);
        assert!(
            uploads
                .iter()
                .all(|row| row.publication == PublicationState::Published
                    && row.operation_generation == 1
                    && matches!(
                        row.path.as_str(),
                        "/wiki/v2/spaces/get_node" | "/open-apis/wiki/v2/spaces/get_node"
                    ))
        );
        sync_seeded_service_endpoints(&db).await.unwrap();
        assert_eq!(
            db.collection::<ServiceEndpoint>(COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            snapshots.len() as u64 + 4
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn lark_attachment_sync_four_slugs_adds_upload_without_changing_existing_contracts_or_generations()
     {
        use super::super::service_endpoint_service::endpoint_from_input;
        use crate::models::service_endpoint::{COLLECTION_NAME, PublicationState, ServiceEndpoint};
        let db =
            crate::test_utils::connect_transaction_test_database("lark_attachment_catalog_sync")
                .await;
        super::super::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new([2; 32]));
        let mut snapshots = Vec::new();
        for slug in ["api-lark", "api-lark-bot", "api-feishu", "api-feishu-bot"] {
            let mut service = crate::models::downstream_service::test_helpers::dummy_service();
            service.id = uuid::Uuid::new_v4().to_string();
            service.slug = slug.into();
            service.created_by = "system".into();
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&service)
                .await
                .unwrap();
            for input in hosted_endpoint_inputs(&service)
                .unwrap()
                .into_iter()
                .filter(|input| input.name != super::super::lark_attachment_tool::UPLOAD_OPERATION)
            {
                let row = endpoint_from_input(&service.id, input, PublicationState::Published);
                db.collection::<ServiceEndpoint>(COLLECTION_NAME)
                    .insert_one(&row)
                    .await
                    .unwrap();
                snapshots.push(row);
            }
        }
        sync_seeded_service_endpoints(&db).await.unwrap();
        for before in &snapshots {
            let after = db
                .collection::<ServiceEndpoint>(COLLECTION_NAME)
                .find_one(doc! {"_id":&before.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(after.operation_generation, before.operation_generation);
            assert_eq!(after.name, before.name);
            // Timestamps can advance during sync; all execution and publication fields must match.
            let mut before = mongodb::bson::to_document(before).unwrap();
            let mut after = mongodb::bson::to_document(&after).unwrap();
            before.remove("updated_at");
            after.remove("updated_at");
            assert_eq!(after, before);
        }
        let uploads: Vec<ServiceEndpoint> = db
            .collection::<ServiceEndpoint>(COLLECTION_NAME)
            .find(doc! {"name":super::super::lark_attachment_tool::UPLOAD_OPERATION})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(uploads.len(), 4);
        assert!(
            uploads
                .iter()
                .all(|row| row.publication == PublicationState::Published
                    && row.operation_generation == 1
                    && row.path == "/drive/v1/medias/upload_all")
        );
        sync_seeded_service_endpoints(&db).await.unwrap();
        assert_eq!(
            db.collection::<ServiceEndpoint>(COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            snapshots.len() as u64 + 4
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn lark_base_write_sync_four_slugs_adds_fields_and_composite_without_changing_existing_contracts_or_generations()
     {
        use super::super::service_endpoint_service::endpoint_from_input;
        use crate::models::service_endpoint::{COLLECTION_NAME, PublicationState, ServiceEndpoint};
        let db =
            crate::test_utils::connect_transaction_test_database("lark_base_write_catalog_sync")
                .await;
        super::super::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new([2; 32]));
        let mut snapshots = Vec::new();
        for slug in ["api-lark", "api-lark-bot", "api-feishu", "api-feishu-bot"] {
            let mut service = crate::models::downstream_service::test_helpers::dummy_service();
            service.id = uuid::Uuid::new_v4().to_string();
            service.slug = slug.into();
            service.created_by = "system".into();
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&service)
                .await
                .unwrap();
            for input in hosted_endpoint_inputs(&service)
                .unwrap()
                .into_iter()
                .filter(|input| {
                    !matches!(
                        input.name.as_str(),
                        "bitable_fields_list" | "bitable_record_create_with_attachments"
                    )
                })
            {
                let row = endpoint_from_input(&service.id, input, PublicationState::Published);
                db.collection::<ServiceEndpoint>(COLLECTION_NAME)
                    .insert_one(&row)
                    .await
                    .unwrap();
                snapshots.push(row);
            }
        }
        sync_seeded_service_endpoints(&db).await.unwrap();
        for before in &snapshots {
            let after = db
                .collection::<ServiceEndpoint>(COLLECTION_NAME)
                .find_one(doc! {"_id":&before.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(after.operation_generation, before.operation_generation);
            assert_eq!(after.name, before.name);
            // Timestamps can advance during sync; all execution and publication fields must match.
            let mut before = mongodb::bson::to_document(before).unwrap();
            let mut after = mongodb::bson::to_document(&after).unwrap();
            before.remove("updated_at");
            after.remove("updated_at");
            assert_eq!(after, before);
        }
        let uploads: Vec<ServiceEndpoint> = db
            .collection::<ServiceEndpoint>(COLLECTION_NAME)
            .find(doc! {"name":{"$in":["bitable_fields_list","bitable_record_create_with_attachments"]}})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(uploads.len(), 8);
        assert!(
            uploads
                .iter()
                .all(|row| row.publication == PublicationState::Published
                    && row.operation_generation == 1
                    && matches!(
                        row.name.as_str(),
                        "bitable_fields_list" | "bitable_record_create_with_attachments"
                    ))
        );
        sync_seeded_service_endpoints(&db).await.unwrap();
        assert_eq!(
            db.collection::<ServiceEndpoint>(COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            snapshots.len() as u64 + 8
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn spec_sync_missing_audit_key_preserves_tool_and_appends_no_entry() {
        let db = crate::test_utils::connect_test_database("spec_sync_key_missing")
            .await
            .unwrap();
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.slug = "api-lark-bot".into();
        service.offering_kind = crate::models::downstream_service::OfferingKind::Tool;
        service.service_category = "internal".into();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
        let mut inputs = hosted_endpoint_inputs(&service).unwrap();
        let before = super::super::service_endpoint_service::endpoint_from_input(
            &service.id,
            inputs[0].clone(),
            crate::models::service_endpoint::PublicationState::Published,
        );
        db.collection::<crate::models::service_endpoint::ServiceEndpoint>(
            crate::models::service_endpoint::COLLECTION_NAME,
        )
        .insert_one(&before)
        .await
        .unwrap();
        inputs[0].description = Some("changed contract".into());
        assert!(matches!(
            commit_spec_inputs(&db, &service, inputs, false, None).await,
            Err(crate::errors::AppError::Internal(_))
        ));
        assert_eq!(
            db.collection::<mongodb::bson::Document>(
                crate::models::service_endpoint::COLLECTION_NAME
            )
            .count_documents(doc! {})
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            db.collection::<mongodb::bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        assert!(
            db.collection::<mongodb::bson::Document>(DOWNSTREAM_SERVICES)
                .find_one(doc! {"_id":service.id})
                .await
                .unwrap()
                .unwrap()
                .get("authority_fence")
                .is_none()
        );
        let after = db
            .collection::<crate::models::service_endpoint::ServiceEndpoint>(
                crate::models::service_endpoint::COLLECTION_NAME,
            )
            .find_one(doc! {"_id":&before.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.publication, before.publication);
        assert_eq!(after.operation_generation, before.operation_generation);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn spec_backed_sweep_preserves_legacy_rows_and_additively_syncs_tools() {
        let Some(db) = crate::test_utils::connect_test_database("catalog_spec_url_sweep").await
        else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let _cache_guard = crate::services::api_docs_service::SpecCacheTestGuard::acquire();

        crate::services::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new([2; 32]));

        const SPEC_URL: &str = "https://example.com/admin-service-openapi.json";
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.slug = "admin-custom-api".to_string();
        service.created_by = uuid::Uuid::new_v4().to_string();
        service.openapi_spec_url = Some(SPEC_URL.to_string());
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .expect("insert admin service");

        crate::services::api_docs_service::cache_test_spec(
            SPEC_URL,
            None,
            serde_json::json!({
                "openapi": "3.1.0",
                "info": { "title": "Admin API", "version": "1.0.0" },
                "paths": {
                    "/widgets": {
                        "get": {
                            "operationId": "list_widgets",
                            "responses": {
                                "200": {
                                    "description": "ok",
                                    "content": {
                                        "application/json": {
                                            "schema": { "type": "object" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }),
        );

        sync_spec_backed_service_endpoints(&db)
            .await
            .expect("spec-backed sweep");

        let endpoints = crate::services::service_endpoint_service::list_endpoints(&db, &service.id)
            .await
            .expect("list endpoints");
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0].name, "list_widgets");
        assert_eq!(endpoints[0].method, "GET");
        assert_eq!(endpoints[0].path, "/widgets");

        // A service that already has rows must be left alone: replace the
        // cached spec with a different document and re-run the sweep.
        crate::services::api_docs_service::cache_test_spec(
            SPEC_URL,
            None,
            serde_json::json!({
                "openapi": "3.1.0",
                "info": { "title": "Admin API", "version": "2.0.0" },
                "paths": {
                    "/gadgets": {
                        "get": {
                            "operationId": "list_gadgets",
                            "responses": {
                                "200": { "description": "ok" }
                            }
                        }
                    }
                }
            }),
        );
        sync_spec_backed_service_endpoints(&db)
            .await
            .expect("second sweep");
        let after = crate::services::service_endpoint_service::list_endpoints(&db, &service.id)
            .await
            .expect("list endpoints again");
        assert_eq!(after.len(), 1);
        assert_eq!(
            after[0].name, "list_widgets",
            "existing rows must not be replaced"
        );

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .update_one(
                doc! {"_id": &service.id},
                doc! {"$set": {
                    "offering_kind": "tool", "service_category": "internal"
                }},
            )
            .await
            .unwrap();
        sync_spec_backed_service_endpoints(&db).await.unwrap();
        let tool_rows =
            crate::services::service_endpoint_service::list_all_endpoints(&db, &service.id)
                .await
                .unwrap();
        assert_eq!(tool_rows.len(), 2);
        let added = tool_rows
            .iter()
            .find(|row| row.name == "list_gadgets")
            .unwrap();
        assert_eq!(
            added.publication,
            crate::models::service_endpoint::PublicationState::Draft
        );
        assert!(!added.is_active);
        assert_eq!(added.operation_generation, 1);
        let retained = tool_rows
            .iter()
            .find(|row| row.name == "list_widgets")
            .unwrap();
        assert_eq!(retained.id, after[0].id);
        assert_eq!(retained.publication, after[0].publication);
        assert_eq!(retained.operation_generation, after[0].operation_generation);
        sync_spec_backed_service_endpoints(&db).await.unwrap();
        let repeated =
            crate::services::service_endpoint_service::list_all_endpoints(&db, &service.id)
                .await
                .unwrap();
        assert_eq!(repeated.len(), 2);
        assert!(repeated.iter().all(|row| row.operation_generation == 1));
    }

    #[tokio::test]
    async fn sync_populates_endpoints_for_seeded_services() {
        let Some(db) = crate::test_utils::connect_test_database("catalog_spec_sync").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = crate::test_utils::test_encryption_keys();
        crate::services::provider_service::seed_default_providers(&db, &enc)
            .await
            .expect("seed providers");
        crate::services::provider_service::seed_default_services(&db, &enc)
            .await
            .expect("seed services");

        super::super::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new([2; 32]));
        sync_seeded_service_endpoints(&db)
            .await
            .expect("sync endpoints");

        let service = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "slug": "api-lark-bot" })
            .await
            .expect("query service")
            .expect("api-lark-bot seeded");

        let endpoints = crate::services::service_endpoint_service::list_endpoints(&db, &service.id)
            .await
            .expect("list endpoints");
        assert!(
            endpoints
                .iter()
                .any(|ep| ep.name == "bitable_records_search" && ep.method == "POST"),
            "api-lark-bot should publish bitable_records_search"
        );
        assert!(
            endpoints
                .iter()
                .any(|ep| ep.name == "im_message_create" && ep.path == "/open-apis/im/v1/messages"),
            "api-lark-bot should publish im_message_create"
        );

        let elevenlabs = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "slug": "api-elevenlabs" })
            .await
            .expect("query ElevenLabs service")
            .expect("api-elevenlabs seeded");
        let elevenlabs_endpoints =
            crate::services::service_endpoint_service::list_endpoints(&db, &elevenlabs.id)
                .await
                .expect("list ElevenLabs endpoints");
        assert!(
            elevenlabs_endpoints.iter().any(|endpoint| {
                endpoint.name == "text_to_speech_stream"
                    && endpoint.path == "/v1/text-to-speech/{voice_id}/stream"
                    && endpoint
                        .response
                        .content_types
                        .iter()
                        .any(|content_type| content_type == "audio/mpeg")
                    && endpoint.response.binary_artifact == Some(true)
            }),
            "api-elevenlabs should publish binary streaming TTS"
        );

        let twilio = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "slug": "api-twilio" })
            .await
            .expect("query Twilio service")
            .expect("api-twilio seeded");
        let twilio_endpoints =
            crate::services::service_endpoint_service::list_endpoints(&db, &twilio.id)
                .await
                .expect("list Twilio endpoints");
        assert!(
            twilio_endpoints.iter().any(|endpoint| {
                endpoint.name == "create_call"
                    && endpoint.path == "/2010-04-01/Accounts/{AccountSid}/Calls.json"
                    && endpoint.request_content_type.as_deref()
                        == Some("application/x-www-form-urlencoded")
            }),
            "api-twilio should publish form-encoded call creation"
        );

        let twitter = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "slug": "api-twitter" })
            .await
            .unwrap()
            .unwrap();
        let twitter_endpoints =
            crate::services::service_endpoint_service::list_endpoints(&db, &twitter.id)
                .await
                .unwrap();
        assert_eq!(twitter_endpoints.len(), 11);
        for (name, method, path) in [
            (
                "send_dm",
                "POST",
                "/dm_conversations/with/{participant_id}/messages",
            ),
            ("get_tweet", "GET", "/tweets/{id}"),
            ("get_user_mentions", "GET", "/users/{id}/mentions"),
            ("delete_tweet", "DELETE", "/tweets/{id}"),
            ("list_dm_events", "GET", "/dm_events"),
            (
                "get_dm_conversation_with_user",
                "GET",
                "/dm_conversations/with/{participant_id}/dm_events",
            ),
        ] {
            let endpoint = twitter_endpoints
                .iter()
                .find(|e| e.name == name)
                .expect("X operation synced");
            assert_eq!(endpoint.method, method);
            assert_eq!(endpoint.path, path);
            assert!(endpoint.is_active);
        }
        // A reader sees only what its tool declares: the interval it can ask for,
        // and that a remaining page means an incomplete check.
        for (name, declared) in [
            (
                "get_tweet",
                &[
                    "tweet.fields",
                    "post.fields",
                    "expansions",
                    "user.fields",
                    "media.fields",
                ][..],
            ),
            (
                "search_recent_tweets",
                &[
                    "start_time",
                    "end_time",
                    "since_id",
                    "until_id",
                    "sort_order",
                    "expansions",
                    "user.fields",
                ][..],
            ),
            (
                "get_user_mentions",
                &["since_id", "start_time", "pagination_token"][..],
            ),
        ] {
            let endpoint = twitter_endpoints.iter().find(|e| e.name == name).unwrap();
            let parameters = endpoint.parameters.as_ref().unwrap().as_array().unwrap();
            for field in declared {
                assert!(
                    parameters.iter().any(|p| p["name"] == *field),
                    "{name} {field}"
                );
            }
        }
        // What a reader may conclude: nothing before every page came without an
        // error, and the old position stays until then.
        for (name, sentences) in [
            (
                "search_recent_tweets",
                &[
                    "An error on any page or a remaining next_token means that the interval is not covered completely.",
                    "Only when every page came without an error and result_count is 0",
                ][..],
            ),
            (
                "get_user_mentions",
                &[
                    "An error on any page or a remaining next_token means that the check is incomplete.",
                    "Keep the old since_id then",
                    "only after every page came without an error",
                    "reaching 800 may also hide older ones",
                ][..],
            ),
        ] {
            let endpoint = twitter_endpoints.iter().find(|e| e.name == name).unwrap();
            for sentence in sentences {
                assert!(
                    endpoint.description.as_deref().unwrap().contains(sentence),
                    "{name}: {sentence}"
                );
            }
        }

        // Re-running must stay idempotent (same rows, no duplicates).
        super::super::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new([2; 32]));
        sync_seeded_service_endpoints(&db)
            .await
            .expect("second sync");
        let after = crate::services::service_endpoint_service::list_endpoints(&db, &service.id)
            .await
            .expect("list endpoints again");
        assert_eq!(endpoints.len(), after.len());
    }

    // A server that has run before holds the shorter search and may hold a
    // mentions operation that an administrator wrote by hand.
    #[tokio::test]
    async fn x_read_operations_are_upgraded_in_place_once() {
        use super::super::service_endpoint_service::endpoint_from_input;
        use crate::models::service_endpoint::{COLLECTION_NAME, PublicationState, ServiceEndpoint};
        let db = crate::test_utils::connect_transaction_test_database("x_read_upgrade").await;
        super::super::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new([2; 32]));
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.slug = "api-twitter".into();
        service.created_by = "system".into();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
        let rows = db.collection::<ServiceEndpoint>(COLLECTION_NAME);
        let names = ["search_recent_tweets", "get_user_mentions"];
        let mut before = Vec::new();
        for mut input in hosted_endpoint_inputs(&service).unwrap() {
            let changed = names.contains(&input.name.as_str()) || input.name == "get_tweet";
            if input.name == "get_tweet" {
                input
                    .parameters
                    .as_mut()
                    .and_then(serde_json::Value::as_array_mut)
                    .unwrap()
                    .retain(|p| p["name"] != "post.fields" && p["name"] != "media.fields");
            } else if changed {
                input.description = Some("Written by hand.".into());
                input
                    .parameters
                    .as_mut()
                    .and_then(serde_json::Value::as_array_mut)
                    .unwrap()
                    .retain(|p| {
                        ["id", "query", "max_results"]
                            .iter()
                            .any(|n| p["name"] == *n)
                    });
            }
            let mut row = endpoint_from_input(&service.id, input, PublicationState::Published);
            row.operation_generation = 3;
            // An operation that an operator has switched off stays off.
            row.is_active = !matches!(row.name.as_str(), "get_user_mentions" | "get_tweet");
            rows.insert_one(&row).await.unwrap();
            before.push((row, changed));
        }
        for _ in 0..2 {
            sync_seeded_service_endpoints(&db).await.unwrap();
            let count = rows.count_documents(doc! {}).await.unwrap();
            assert_eq!(count, before.len() as u64);
            for (old, changed) in &before {
                let new = rows.find_one(doc! {"_id":&old.id}).await.unwrap().unwrap();
                assert_eq!(new.name, old.name);
                assert_eq!(new.is_active, old.is_active, "{}", old.name);
                assert_eq!(new.publication, old.publication);
                assert_eq!(
                    new.operation_generation,
                    old.operation_generation + i64::from(*changed),
                    "{}",
                    old.name
                );
                assert_eq!(new.parameters != old.parameters, *changed, "{}", old.name);
            }
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn additive_sync_preserves_operator_deactivation() {
        let Some(db) =
            crate::test_utils::connect_test_database("catalog_spec_sync_deactivation").await
        else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = crate::test_utils::test_encryption_keys();
        crate::services::provider_service::seed_default_providers(&db, &enc)
            .await
            .expect("seed providers");
        crate::services::provider_service::seed_default_services(&db, &enc)
            .await
            .expect("seed services");

        super::super::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new([2; 32]));
        sync_seeded_service_endpoints(&db)
            .await
            .expect("initial endpoint sync");
        let service = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "slug": "api-twitter" })
            .await
            .expect("query service")
            .expect("api-twitter seeded");
        let endpoint = db
            .collection::<crate::models::service_endpoint::ServiceEndpoint>(
                crate::models::service_endpoint::COLLECTION_NAME,
            )
            .find_one(doc! {
                "service_id": &service.id,
                "name": "search_recent_tweets",
            })
            .await
            .expect("query endpoint")
            .expect("search endpoint seeded");

        let old_updated_at = chrono::Utc::now() - chrono::Duration::days(1);
        db.collection::<crate::models::service_endpoint::ServiceEndpoint>(
            crate::models::service_endpoint::COLLECTION_NAME,
        )
        .update_one(
            doc! { "_id": &endpoint.id },
            doc! {
                "$set": {
                    "is_active": false,
                    "path": "/operator-stale-definition",
                    "updated_at": mongodb::bson::DateTime::from_chrono(old_updated_at),
                }
            },
        )
        .await
        .expect("deactivate endpoint");

        super::super::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new([2; 32]));
        sync_seeded_service_endpoints(&db)
            .await
            .expect("second endpoint sync");
        let refreshed = db
            .collection::<crate::models::service_endpoint::ServiceEndpoint>(
                crate::models::service_endpoint::COLLECTION_NAME,
            )
            .find_one(doc! { "_id": &endpoint.id })
            .await
            .expect("query refreshed endpoint")
            .expect("refreshed endpoint");
        assert!(!refreshed.is_active);
        assert_eq!(refreshed.path, "/tweets/search/recent");
        assert!(refreshed.updated_at > old_updated_at);
    }
}

#[cfg(test)]
mod legacy_publication_tests {
    use super::*;
    use crate::models::service_endpoint::{COLLECTION_NAME, PublicationState, ServiceEndpoint};
    use crate::services::{
        lark_attachment_tool as attachment, service_endpoint_service::endpoint_from_input,
    };

    #[tokio::test]
    async fn lark_legacy_missing_publication_and_admin_withdrawals_survive_repeated_startup_sync() {
        let db = crate::test_utils::connect_transaction_test_database("lark_2327_sync").await;
        super::super::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new([2; 32]));
        let mut snapshots = Vec::new();
        for slug in ["api-lark", "api-lark-bot", "api-feishu", "api-feishu-bot"] {
            let mut service = crate::models::downstream_service::test_helpers::dummy_service();
            service.id = uuid::Uuid::new_v4().to_string();
            service.slug = slug.into();
            service.created_by = "system".into();
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&service)
                .await
                .unwrap();
            for input in hosted_endpoint_inputs(&service).unwrap() {
                let publication = match input.name.as_str() {
                    attachment::COMPOSITE_OPERATION => PublicationState::Published,
                    attachment::FIELDS_OPERATION => PublicationState::Draft,
                    attachment::UPLOAD_OPERATION => PublicationState::Paused,
                    attachment::CREATE_OPERATION => PublicationState::Validated,
                    _ => continue,
                };
                let row = endpoint_from_input(&service.id, input, publication);
                let mut document = mongodb::bson::to_document(&row).unwrap();
                if row.name == attachment::COMPOSITE_OPERATION {
                    document.remove("publication");
                }
                db.collection::<mongodb::bson::Document>(COLLECTION_NAME)
                    .insert_one(&document)
                    .await
                    .unwrap();
                snapshots.push((row, document));
            }
        }
        for _ in 0..2 {
            sync_seeded_service_endpoints(&db).await.unwrap();
            for (row, original) in &snapshots {
                let raw = db
                    .collection::<mongodb::bson::Document>(COLLECTION_NAME)
                    .find_one(doc! {"_id":&row.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(raw.get("publication"), original.get("publication"));
                let after: ServiceEndpoint = mongodb::bson::from_document(raw).unwrap();
                assert_eq!(after.publication, row.publication);
                assert_eq!(after.is_active, row.is_active);
                assert_eq!(after.operation_generation, row.operation_generation);
            }
        }
        db.drop().await.unwrap();
    }
}

#[cfg(test)]
mod lark_bot_path_repair_tests {
    use super::*;
    use crate::models::service_endpoint::{PublicationState, ServiceEndpoint};
    use crate::services::lark_attachment_tool as attachment;

    #[tokio::test]
    async fn lark_bot_wire_repair_preserves_stored_contracts_generations_and_admin_publication() {
        for publication in [
            PublicationState::Published,
            PublicationState::Draft,
            PublicationState::Paused,
        ] {
            // Production has one catalog row per slug. Isolate each admin state.
            let db =
                crate::test_utils::connect_transaction_test_database("lark_bot_path_repair").await;
            super::super::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new(
                [2; 32],
            ));
            let mut originals = Vec::new();
            for slug in ["api-lark-bot", "api-feishu-bot"] {
                let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
                catalog.id = uuid::Uuid::new_v4().to_string();
                catalog.slug = slug.into();
                catalog.created_by = "system".into();
                db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                    .insert_one(&catalog)
                    .await
                    .unwrap();
                for input in hosted_endpoint_inputs(&catalog).unwrap() {
                    if ![attachment::FIELDS_OPERATION, attachment::UPLOAD_OPERATION]
                        .contains(&input.name.as_str())
                    {
                        continue;
                    }
                    assert!(!input.path.starts_with("/open-apis/"));
                    let row = super::super::service_endpoint_service::endpoint_from_input(
                        &catalog.id,
                        input,
                        publication,
                    );
                    db.collection::<ServiceEndpoint>(
                        crate::models::service_endpoint::COLLECTION_NAME,
                    )
                    .insert_one(&row)
                    .await
                    .unwrap();
                    originals.push(row);
                }
            }
            for _ in 0..2 {
                sync_seeded_service_endpoints(&db).await.unwrap();
                for original in &originals {
                    let row = db
                        .collection::<ServiceEndpoint>(
                            crate::models::service_endpoint::COLLECTION_NAME,
                        )
                        .find_one(mongodb::bson::doc! {"_id":&original.id})
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(row.path, original.path);
                    assert_eq!(row.operation_generation, original.operation_generation);
                    let before =
                        crate::services::mcp_service::service_endpoints_to_mcp(&[original]);
                    let after = crate::services::mcp_service::service_endpoints_to_mcp(&[&row]);
                    assert_eq!(
                        crate::services::mcp_service::endpoint_contract_digest(&before[0]),
                        crate::services::mcp_service::endpoint_contract_digest(&after[0])
                    );
                    assert_eq!(row.publication, original.publication);
                    assert_eq!(row.is_active, original.is_active);
                }
            }
            db.drop().await.unwrap();
        }
    }
}
