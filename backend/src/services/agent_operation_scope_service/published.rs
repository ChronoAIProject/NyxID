//! Turn the operations of one authorized connection into durable restrictions.
use super::*;
use std::collections::{HashMap, HashSet};
mod select;
pub(crate) use select::{inventory_ids, safe_label};

use mcp_service::{McpToolEndpoint, McpToolService, McpToolSource};

pub(crate) enum Binding<'a> {
    Stored(&'a ServiceEndpoint),
    Rule(ProxyOperationRule),
}

impl<'a> Binding<'a> {
    /// Prepared keys and workspace additions must make the same choice.
    /// Even an inactive row precludes falling back to a free rule.
    pub(crate) fn mounted(
        endpoint: &McpToolEndpoint,
        rows: impl ExactSizeIterator<Item = &'a ServiceEndpoint>,
    ) -> Option<Self> {
        if rows.len() == 0 {
            route_rule(endpoint).map(Self::Rule)
        } else {
            mcp_service::stored_operation_for_route(endpoint, rows).map(Self::Stored)
        }
    }
}

pub(crate) fn route_rule(endpoint: &McpToolEndpoint) -> Option<ProxyOperationRule> {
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

pub(crate) enum Issue {
    Unavailable,
    TooMany,
    Unknown(usize),
    NoMatchingRow(usize),
    Unsupported(usize),
}

impl Issue {
    pub(crate) fn invalid(self, field: &str) -> AppError {
        let (index, reason) = match self {
            Self::Unknown(i) => (i, "is unavailable"),
            Self::NoMatchingRow(i) => (i, "has no matching published row"),
            Self::Unsupported(i) => (i, "has an unsupported method or path"),
            Self::TooMany => {
                return AppError::ValidationError("Select up to 256 operations.".into());
            }
            Self::Unavailable => {
                return AppError::Conflict("Cannot verify the operation selection.".into());
            }
        };
        AppError::ValidationError(format!(
            "{field}[{index}] {reason}. Choose another published operation."
        ))
    }
}

pub(crate) struct Preview {
    pub selection: OperationSelection,
    pub digest: String,
    pub mounted_contracts: Vec<String>,
}

/// Review a first grant from the owner's live inventory. Keep the published
/// IDs for editing, but compile and later install only the resolved selection.
pub(crate) async fn preview_addition(
    db: &Database,
    service: &McpToolService,
    ids: &[String],
    current: Option<&AssistantAgent>,
) -> Result<Preview, Issue> {
    if ids.len() > 256 {
        return Err(Issue::TooMany);
    }
    if ids.is_empty() || service.is_generic_proxy {
        return Err(Issue::Unknown(0));
    }
    let platform = matches!(service.source, McpToolSource::Platform { .. });
    let mut session = db
        .client()
        .start_session()
        .await
        .map_err(|_| Issue::Unavailable)?;
    let rows = scope_rows(db, &service.service_id, platform, &mut session)
        .await
        .map_err(|_| Issue::Unavailable)?;
    let (selection, mounted_contracts) = bind_selection(service, ids, current, &rows)?;
    let scope = compile_selection(&selection, EndpointChoice::Explicit, rows)
        .map_err(|_| Issue::Unavailable)?;
    Ok(Preview {
        selection,
        digest: contract_digest(Some(&scope)),
        mounted_contracts,
    })
}

fn bind_selection(
    service: &McpToolService,
    ids: &[String],
    current: Option<&AssistantAgent>,
    rows: &ScopeRows,
) -> Result<(OperationSelection, Vec<String>), Issue> {
    let mut selection = OperationSelection {
        expected_revision: current.map_or(0, |a| revision(a, &service.service_id)),
        all_operations: false,
        endpoint_ids: vec![],
        rules: vec![],
        contract_digest: None,
        inputs: Default::default(),
    };
    let mut mounted_contracts = vec![];
    for (index, id) in ids.iter().enumerate() {
        let mut matches = service.endpoints.iter().filter(|e| &e.endpoint_id == id);
        let endpoint = matches.next().ok_or(Issue::Unknown(index))?;
        if matches.next().is_some() {
            return Err(Issue::Unknown(index));
        }
        let binding = if mcp_service::producer_operation_generation(service, endpoint).is_some() {
            let row = rows
                .endpoints
                .iter()
                .find(|row| {
                    &row.id == id
                        && row.is_active
                        && row.path == endpoint.path
                        && row.method.eq_ignore_ascii_case(&endpoint.method)
                })
                .ok_or(Issue::Unknown(index))?;
            Binding::Stored(row)
        } else {
            mounted_contracts.push(mcp_service::endpoint_contract_digest(endpoint));
            Binding::mounted(endpoint, rows.endpoints.iter()).ok_or(
                if rows.endpoints.is_empty() {
                    Issue::Unsupported(index)
                } else {
                    Issue::NoMatchingRow(index)
                },
            )?
        };
        match binding {
            Binding::Stored(row) => {
                endpoint_rule(row).map_err(|_| Issue::Unsupported(index))?;
                if selection.endpoint_ids.contains(&row.id) {
                    return Err(Issue::Unknown(index));
                }
                if let Some(limit) = current
                    .and_then(|agent| agent.operation_scopes.get(&service.service_id))
                    .and_then(|scope| {
                        scope
                            .operations
                            .iter()
                            .find(|op| op.endpoint_id.as_ref() == Some(&row.id))
                    })
                    .and_then(|op| op.inputs.as_ref())
                {
                    selection.inputs.insert(row.id.clone(), limit.clone());
                }
                selection.endpoint_ids.push(row.id.clone());
            }
            Binding::Rule(rule) => selection.rules.push(rule),
        }
    }
    Ok((selection, mounted_contracts))
}

/// Every stored row of the connections whose operations carry no stored
/// identity, by the service that owns the rows. Inactive rows count as well:
/// the compiler accepts literal rules only where no row exists.
pub(crate) async fn stored_operations(
    db: &Database,
    services: Vec<&McpToolService>,
) -> AppResult<HashMap<String, Vec<ServiceEndpoint>>> {
    let owners = services
        .into_iter()
        .filter(|s| {
            !s.is_generic_proxy
                && s.endpoints
                    .iter()
                    .any(|e| mcp_service::producer_operation_generation(s, e).is_none())
        })
        .flat_map(|s| [Some(s.service_id.as_str()), mcp_catalog_id(s)])
        .flatten()
        .collect::<HashSet<_>>();
    let mut rows = HashMap::<String, Vec<ServiceEndpoint>>::new();
    if owners.is_empty() {
        return Ok(rows);
    }
    let found: Vec<ServiceEndpoint> = db
        .collection::<ServiceEndpoint>(ENDPOINTS)
        .find(doc! {"service_id":{"$in":owners.into_iter().collect::<Vec<_>>()}})
        .await?
        .try_collect()
        .await?;
    for row in found {
        rows.entry(row.service_id.clone()).or_default().push(row);
    }
    Ok(rows)
}

pub(crate) fn rows_for<'a>(
    service: &McpToolService,
    rows: &'a HashMap<String, Vec<ServiceEndpoint>>,
) -> Vec<&'a ServiceEndpoint> {
    [Some(service.service_id.as_str()), mcp_catalog_id(service)]
        .into_iter()
        .flatten()
        .filter_map(|id| rows.get(id))
        .flatten()
        .collect()
}

/// Scope editors already accept durable IDs and rules. Translate a new name or
/// mounted ID once, before constructing a permission request or owner card.
/// Direct stored edits continue to work offline without loading a remote spec.
pub(crate) async fn normalize_edit(
    db: &Database,
    nodes: &crate::services::node_ws_manager::NodeWsManager,
    actor: &str,
    agent: &AssistantAgent,
    id: &str,
    selection: &mut serde_json::Value,
) -> AppResult<()> {
    use serde_json::json;
    let Some(items) = selection["endpoint_ids"]
        .as_array()
        .filter(|items| !items.is_empty())
    else {
        return Ok(());
    };
    let selectors = items
        .iter()
        .filter_map(|s| s.as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    if selectors.len() != items.len()
        || selection.get("contract_digest").is_some()
        || selection.get("read_only").is_some()
        || selection["all_operations"] == true
    {
        return Ok(());
    }
    let Some(options) = Box::pin(options_for(db, actor, &agent.id, false, Some(id), None))
        .await?
        .pop()
    else {
        return Ok(());
    };
    if selectors
        .iter()
        .all(|s| options.operations.iter().any(|o| o.endpoint_id == *s))
    {
        return Ok(());
    }
    let targets = [id.to_owned()];
    let access =
        crate::services::org_agent_service::resolve_key_access(db, actor, Some(&agent.user_id))
            .await?;
    let scope = match access.as_deref() {
        Some(access) => mcp_service::ServiceScope::Organization { access },
        None => mcp_service::ServiceScope::Preferring(&targets),
    };
    let catalog = Box::pin(team::grant_catalog(db, nodes, actor, scope, &targets)).await?;
    let Some(service) = catalog
        .iter()
        .find(|s| s.service_id == id && !s.is_generic_proxy)
    else {
        return Err(
            ScopeReason::EndpointUnavailable.invalid("No published operations on this connection.")
        );
    };
    // Match names and compile from the same stored rows. An ID can
    // survive a route change between discovery and the eventual write.
    let platform = matches!(service.source, McpToolSource::Platform { .. });
    let mut session = db.client().start_session().await?;
    let rows = scope_rows(db, id, platform, &mut session).await?;
    let stored = rows.endpoints.iter().collect::<Vec<_>>();
    let chosen = inventory_ids(service, &stored, &selectors, false)
        .map_err(|e| e.invalid("selection.endpoint_ids"))?;
    let (bound, _) = bind_selection(service, &chosen, None, &rows)
        .map_err(|e| e.invalid("selection.endpoint_ids"))?;
    if options.allows_explicit_rules {
        if bound.rules.len() != chosen.len() {
            return Err(ScopeReason::ContractChanged.conflict(options.revision, options.revision));
        }
        let mut rules = selection["rules"].as_array().cloned().unwrap_or_default();
        for rule in bound.rules {
            rules.push(json!({"method":rule.method,"path_template":rule.path_template}));
        }
        selection["rules"] = json!(rules);
        selection["endpoint_ids"] = json!([]);
    } else {
        let chosen = bound.endpoint_ids;
        if chosen.len() != selectors.len() {
            return Err(ScopeReason::ContractChanged.conflict(options.revision, options.revision));
        }
        if let Some(inputs) = selection
            .get_mut("inputs")
            .and_then(serde_json::Value::as_object_mut)
        {
            for (selector, id) in selectors.iter().zip(&chosen) {
                if selector != id
                    && let Some(limit) = inputs.remove(selector)
                    && inputs.insert(id.clone(), limit).is_some()
                {
                    return Err(ScopeReason::InputsInvalid
                        .invalid("Use one input limit per selected operation."));
                }
            }
        }
        selection["endpoint_ids"] = json!(chosen);
    }
    let input = parse_selection_value(selection.clone())?;
    let scope = compile_selection(&input, EndpointChoice::Explicit, rows)?;
    selection["contract_digest"] = json!(contract_digest(Some(&scope)));
    Ok(())
}
