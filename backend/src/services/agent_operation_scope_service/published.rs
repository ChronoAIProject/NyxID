//! Turn the operations of one authorized connection into durable restrictions.
use super::*;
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
    let mut selection = OperationSelection {
        expected_revision: 0,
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
            Binding::mounted(endpoint, rows.endpoints.iter()).ok_or_else(|| {
                if rows.endpoints.is_empty() {
                    Issue::Unsupported(index)
                } else {
                    Issue::NoMatchingRow(index)
                }
            })?
        };
        match binding {
            Binding::Stored(row) => {
                endpoint_rule(row).map_err(|_| Issue::Unsupported(index))?;
                if selection.endpoint_ids.contains(&row.id) {
                    return Err(Issue::Unknown(index));
                }
                selection.endpoint_ids.push(row.id.clone());
            }
            Binding::Rule(rule) => selection.rules.push(rule),
        }
    }
    let scope = compile_selection(&selection, EndpointChoice::Explicit, rows)
        .map_err(|_| Issue::Unavailable)?;
    Ok(Preview {
        selection,
        digest: contract_digest(Some(&scope)),
        mounted_contracts,
    })
}
