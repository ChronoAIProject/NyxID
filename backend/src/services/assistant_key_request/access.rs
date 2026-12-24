//! Resolve only connections an ordinary proxy key with no nodes can use.
use super::*;
use crate::{
    models::{
        agent_operation_scope::{AgentOperationScope, ScopedOperation},
        downstream_service::{ProxyOperationPolicy, ProxyOperationRule},
        service_endpoint::{self, EndpointRisk, PublicationState, ServiceEndpoint},
    },
    services::{
        agent_operation_scope_service as scopes,
        mcp_service::{self, McpToolEndpoint, McpToolService, McpToolSource},
        proxy_authorization,
    },
};
use std::collections::{HashMap, HashSet};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Choice {
    id: String,
    #[serde(default)]
    all_operations: bool,
    #[serde(default)]
    read_only: bool,
    #[serde(default)]
    endpoint_ids: Vec<String>,
}

const UNPUBLISHED: &str =
    "Choose published operations from list_my_services with for_key:true and service_id.";

const CHOOSE: &str = "Ask which services the owner wants if unclear. Use list_my_services with for_key:true and choose 1–8 distinct personal connections. Specify all_operations:true, read_only:true or nonempty endpoint_ids for each.";

pub(super) fn choices(args: &Value) -> AppResult<Vec<Choice>> {
    let invalid = || AppError::ValidationError(CHOOSE.into());
    let choices: Vec<Choice> = match (args.get("services"), args.get("allowed_service_ids")) {
        (Some(entries), None) => {
            if entries.as_array().is_none_or(|items| {
                items
                    .iter()
                    .any(|item| item.as_object().is_none_or(|o| o.len() != 2))
            }) {
                return Err(invalid());
            }
            serde_json::from_value(entries.clone()).map_err(|_| invalid())?
        }
        (None, Some(ids)) => serde_json::from_value::<Vec<String>>(ids.clone())
            .map_err(|_| invalid())?
            .into_iter()
            .map(|id| Choice {
                id,
                all_operations: true,
                read_only: false,
                endpoint_ids: vec![],
            })
            .collect(),
        _ => return Err(invalid()),
    };
    let mut seen = HashSet::new();
    if !(1..=MAX_SERVICES).contains(&choices.len())
        || choices.iter().any(|c| {
            c.id.contains(['.', '$'])
                || !seen.insert(&c.id)
                || [c.all_operations, c.read_only, !c.endpoint_ids.is_empty()]
                    .into_iter()
                    .filter(|v| *v)
                    .count()
                    != 1
                || c.endpoint_ids.iter().collect::<HashSet<_>>().len() != c.endpoint_ids.len()
        })
    {
        return Err(invalid());
    }
    Ok(choices)
}

async fn catalog(
    db: &Database,
    nodes: &NodeWsManager,
    owner: &str,
) -> AppResult<Vec<McpToolService>> {
    let mut services = Box::pin(team::grant_catalog(
        db,
        nodes,
        owner,
        mcp_service::ServiceScope::Unrestricted,
        &[],
    ))
    .await?;
    services.retain(|s| {
        s.executable
            && matches!(
                &s.source,
                McpToolSource::UserManaged { effective_owner_id, has_server_credential: true, .. }
                    if effective_owner_id == owner
            )
    });
    let rows = stored_operations(db, &services).await?;
    for service in &mut services {
        let endpoints = std::mem::take(&mut service.endpoints);
        if service.is_generic_proxy {
            continue;
        }
        let rows = [Some(service.service_id.as_str()), catalog_id(service)]
            .into_iter()
            .flatten()
            .filter_map(|id| rows.get(id))
            .flatten()
            .collect::<Vec<_>>();
        let mut seen = HashSet::new();
        for endpoint in endpoints {
            let endpoint =
                if mcp_service::producer_operation_generation(service, &endpoint).is_some() {
                    Some(endpoint)
                } else if rows.is_empty() {
                    route_rule(&endpoint).is_some().then_some(endpoint)
                } else {
                    bind_stored(service, endpoint, &rows)
                };
            if let Some(endpoint) = endpoint
                && seen.insert(endpoint.endpoint_id.clone())
            {
                service.endpoints.push(endpoint);
            }
        }
    }
    Ok(services)
}

fn catalog_id(service: &McpToolService) -> Option<&str> {
    scopes::mcp_catalog_id(service)
}

/// Every stored row of the connections whose operations carry no stored
/// identity, by the service that owns the rows. Inactive rows count as well:
/// the compiler accepts literal rules only where no row exists.
async fn stored_operations(
    db: &Database,
    services: &[McpToolService],
) -> AppResult<HashMap<String, Vec<ServiceEndpoint>>> {
    let owners = services
        .iter()
        .filter(|s| {
            !s.is_generic_proxy
                && s.endpoints
                    .iter()
                    .any(|e| mcp_service::producer_operation_generation(s, e).is_none())
        })
        .flat_map(|s| [Some(s.service_id.as_str()), catalog_id(s)])
        .flatten()
        .collect::<HashSet<_>>();
    let mut rows = HashMap::<String, Vec<ServiceEndpoint>>::new();
    if owners.is_empty() {
        return Ok(rows);
    }
    let found: Vec<ServiceEndpoint> = db
        .collection::<ServiceEndpoint>(service_endpoint::COLLECTION_NAME)
        .find(doc! {"service_id":{"$in":owners.into_iter().collect::<Vec<_>>()}})
        .await?
        .try_collect()
        .await?;
    for row in found {
        rows.entry(row.service_id.clone()).or_default().push(row);
    }
    Ok(rows)
}

/// A connection that mounts its service's specification gives operations
/// identities of their own. Limits name stored rows, so use the row of the same
/// route. The mounted specification may narrow what that row says.
fn bind_stored(
    service: &mut McpToolService,
    mut endpoint: McpToolEndpoint,
    rows: &[&ServiceEndpoint],
) -> Option<McpToolEndpoint> {
    let same_route = rows
        .iter()
        .filter(|row| {
            row.is_active
                && row.publication == PublicationState::Published
                && row.operation_generation > 0
                && row.method.eq_ignore_ascii_case(&endpoint.method)
                && row.path == endpoint.path
        })
        .collect::<Vec<_>>();
    let row = match same_route.as_slice() {
        [row] => row,
        several => several.iter().find(|row| row.name == endpoint.name)?,
    };
    let own = service
        .durable_endpoint_metadata
        .get(&endpoint.endpoint_id)
        .copied()
        .unwrap_or_default();
    let mut metadata = mcp_service::stored_endpoint_metadata(row, None);
    metadata.destructive |= own.destructive;
    if own.changes_existing == Some(true) {
        metadata.changes_existing = Some(true);
    }
    if own.risk == Some(EndpointRisk::Write) {
        metadata.risk = own.risk;
    }
    service
        .durable_endpoint_metadata
        .insert(row.id.clone(), metadata);
    endpoint.endpoint_id = row.id.clone();
    // The review must not change when the specification cannot be read and the
    // stored rows are used instead.
    endpoint.name = row.name.clone();
    Some(endpoint)
}

/// The literal limit for an operation of a service without stored rows.
fn route_rule(endpoint: &McpToolEndpoint) -> Option<ProxyOperationRule> {
    let rule = ProxyOperationRule {
        method: endpoint.method.clone(),
        path_template: endpoint.path.clone(),
        ..Default::default()
    };
    proxy_authorization::normalize_policy(ProxyOperationPolicy { rules: vec![rule] })
        .ok()?
        .rules
        .pop()
}

fn reads(service: &McpToolService, endpoint: &McpToolEndpoint) -> bool {
    let metadata = service
        .durable_endpoint_metadata
        .get(&endpoint.endpoint_id)
        .copied()
        .unwrap_or_default();
    reqwest::Method::from_bytes(endpoint.method.as_bytes())
        .is_ok_and(|method| mcp_service::operation_effects(&method, metadata).reads)
}

/// Compile the limits of one connection. Without stored rows, they are literal
/// rules for the operations that the connection's own specification publishes.
async fn compile(
    db: &Database,
    service: &McpToolService,
    choice: &Choice,
) -> AppResult<AgentOperationScope> {
    let by_route = service
        .endpoints
        .iter()
        .any(|e| mcp_service::producer_operation_generation(service, e).is_none());
    if !by_route {
        return scopes::compile_addition(
            db,
            &choice.id,
            false,
            &choice.endpoint_ids,
            vec![],
            choice.read_only,
        )
        .await;
    }
    let chosen = service.endpoints.iter().filter(|e| {
        if choice.read_only {
            reads(service, e)
        } else {
            choice.endpoint_ids.contains(&e.endpoint_id)
        }
    });
    let rules = chosen.filter_map(route_rule).collect::<Vec<_>>();
    if !choice.read_only && rules.len() != choice.endpoint_ids.len() {
        return Err(AppError::ValidationError(UNPUBLISHED.into()));
    }
    scopes::compile_addition(db, &choice.id, false, &[], rules, false).await
}

pub(crate) async fn inventory(
    db: &Database,
    nodes: &NodeWsManager,
    owner: &str,
    id: Option<&str>,
) -> AppResult<Vec<Value>> {
    let services = catalog(db, nodes, owner).await?;
    if let Some(id) = id {
        let service = services
            .iter()
            .find(|s| s.service_id == id)
            .ok_or_else(unavailable)?;
        return Ok(service
            .endpoints
            .iter()
            .map(|e| json!({"id":e.endpoint_id,"name":e.name,"method":e.method,"path":e.path}))
            .collect());
    }
    Ok(services
        .iter()
        .map(|s| {
            json!({
                "id":s.service_id, "name":s.service_name, "slug":s.service_slug,
                "known_operations":s.endpoints.len()
            })
        })
        .collect())
}

pub(super) struct Resolved {
    pub ids: Vec<String>,
    pub labels: Vec<KeyServiceReview>,
    pub scopes: OperationScopes,
    pub digest: String,
}

pub(super) async fn resolve(
    db: &Database,
    nodes: &NodeWsManager,
    owner: &str,
    choices: &[Choice],
) -> AppResult<Resolved> {
    if choices.iter().any(|c| !c.all_operations) {
        scopes::require_configuration_enabled(db, owner).await?;
    }
    let services = catalog(db, nodes, owner).await?;
    let mut limits = OperationScopes::new();
    let mut labels = Vec::new();
    let mut ids = Vec::new();
    let mut generations = Vec::new();
    for choice in choices {
        let id = &choice.id;
        let Some(service) = services.iter().find(|s| &s.service_id == id) else {
            return Err(AppError::ValidationError(
                "Use active personal connections from list_my_services with for_key:true. This key cannot use nodes.".into(),
            ));
        };
        let mut operations = Vec::new();
        if !choice.all_operations {
            let mut scope = compile(db, service, choice).await?;
            // A mounted instance spec may hide stored catalog operations or say
            // that one changes something. A read snapshot can only narrow to the
            // live inventory. Explicit selections must match it in full.
            let published = |op: &ScopedOperation| {
                service.endpoints.iter().find(|e| match &op.endpoint_id {
                    Some(id) => id == &e.endpoint_id,
                    None => {
                        e.path == op.rule.path_template
                            && e.method.eq_ignore_ascii_case(&op.rule.method)
                    }
                })
            };
            if choice.read_only {
                scope
                    .operations
                    .retain(|op| published(op).is_some_and(|e| reads(service, e)));
            }
            for op in &scope.operations {
                let Some(endpoint) = published(op) else {
                    return Err(AppError::ValidationError(UNPUBLISHED.into()));
                };
                generations.push(mcp_service::producer_operation_generation(
                    service, endpoint,
                ));
                operations.push(format!(
                    "{} ({} {})",
                    endpoint.name, op.rule.method, op.rule.path_template
                ));
            }
            if !operations.is_empty() {
                limits.insert(id.clone(), scope);
            }
        }
        // Omission from the scope map means unrestricted access. An unavailable
        // read-only connection must also be absent from the service allowlist.
        if choice.all_operations || !operations.is_empty() {
            ids.push(id.clone());
        }
        labels.push(KeyServiceReview {
            name: service.service_name.clone(),
            slug: service.service_slug.clone(),
            all_operations: choice.all_operations,
            read_only: choice.read_only,
            operations,
            has_known_operations: !service.endpoints.is_empty(),
        });
    }
    if ids.is_empty() {
        return Err(AppError::ValidationError(
            "No known read operations on these services. Explain that read-only is unavailable and ask which other services to include. Never switch to all operations without the owner's explicit choice.".into(),
        ));
    }
    let digest = receipts::fingerprint_canonical(&(&ids, &limits, &labels, generations))?;
    Ok(Resolved {
        ids,
        labels,
        scopes: limits,
        digest,
    })
}
