//! Resolve only connections an ordinary proxy key with no nodes can use.
use super::*;
use crate::services::{
    agent_operation_scope_service as scopes,
    mcp_service::{self, McpToolService, McpToolSource},
};
use std::collections::HashSet;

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
    for s in &mut services {
        s.endpoints = std::mem::take(&mut s.endpoints)
            .into_iter()
            .filter(|e| mcp_service::producer_operation_generation(s, e).is_some())
            .collect();
    }
    Ok(services)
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
            let mut scope =
                scopes::compile_addition(db, id, false, &choice.endpoint_ids, choice.read_only)
                    .await?;
            // A mounted instance spec may hide stored catalog operations. A
            // read snapshot can only narrow to the live inventory. Explicit
            // selections must match it in full.
            let published = |op: &crate::models::agent_operation_scope::ScopedOperation| {
                service
                    .endpoints
                    .iter()
                    .find(|e| Some(&e.endpoint_id) == op.endpoint_id.as_ref())
            };
            if choice.read_only {
                scope.operations.retain(|op| published(op).is_some());
            }
            for op in &scope.operations {
                let Some(endpoint) = published(op) else {
                    return Err(AppError::ValidationError(
                        "Choose published operations from list_my_services with for_key:true and service_id.".into(),
                    ));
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
