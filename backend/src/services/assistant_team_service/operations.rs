//! Restricted service grants use the normal team confirmation, with a
//! server-derived binding for each operation and the exact specialist.
use super::*;
use crate::models::assistant_acknowledgement::CardLine;
use crate::services::assistant_card_text as display;
use crate::{
    models::agent_operation_scope::OperationSelection,
    services::agent_operation_scope_service::{self as scopes, published},
};
use serde_json::{Value, json};

#[derive(Clone, Default)]
pub(crate) struct Prepared {
    pub agent: Option<String>,
    pub lines: BTreeMap<String, CardLine>,
    pub selections: BTreeMap<String, OperationSelection>,
    companions: BTreeMap<String, Option<String>>,
}

impl Prepared {
    pub(crate) fn verify(&self, targets: &GrantTargets) -> AppResult<()> {
        for (name, expected) in &self.companions {
            if targets.ids_by_request.get(name) != expected.as_ref() {
                return Err(AppError::Conflict(
                    "Service selection changed. Review access again.".into(),
                ));
            }
        }
        for id in self.selections.keys() {
            if targets.ids_by_request.get(id) != Some(id) {
                return Err(AppError::Conflict(
                    "Restricted connection changed. Review access again.".into(),
                ));
            }
        }
        Ok(())
    }
}

fn invalid() -> AppError {
    AppError::ValidationError("Use a distinct connection ID and 1–256 published operation names or IDs per restricted service.".into())
}

pub(crate) async fn prepare(
    db: &Database,
    nodes: &NodeWsManager,
    actor: &str,
    name: &str,
    args: &mut Value,
) -> AppResult<Prepared> {
    let mut result = Prepared::default();
    if !matches!(name, "grant_subagent" | "spawn_subagent")
        || !args["services"]
            .as_array()
            .is_some_and(|list| list.iter().any(Value::is_object))
    {
        return Ok(result);
    }
    scopes::require_configuration_enabled(db, actor).await?;
    let target = if name == "grant_subagent" {
        let agent =
            live_specialist(db, actor, args["subagent"].as_str().ok_or_else(invalid)?).await?;
        crate::services::org_agent_service::require_maintain(db, actor, &agent).await?;
        args["subagent"] = json!(agent.id);
        result.agent = Some(display::label(&agent.name));
        Some(agent)
    } else {
        None
    };
    let owner = target
        .as_ref()
        .map(|a| a.user_id.as_str())
        .or(args["org"].as_str())
        .unwrap_or(actor);
    let access =
        crate::services::org_agent_service::resolve_key_access(db, actor, Some(owner)).await?;
    let mut entries = args["services"].as_array().ok_or_else(invalid)?.clone();
    let ids: Vec<String> = entries
        .iter()
        .filter(|s| s.is_object())
        .map(|s| s["id"].as_str().map(str::to_owned).ok_or_else(invalid))
        .collect::<AppResult<_>>()?;
    let targets = entries
        .iter()
        .map(|s| {
            s.as_str()
                .or_else(|| s["id"].as_str())
                .unwrap_or_default()
                .trim()
                .to_owned()
        })
        .collect::<Vec<_>>();
    let scope = match access.as_deref() {
        Some(access) => mcp_service::ServiceScope::Organization { access },
        None => mcp_service::ServiceScope::Preferring(&targets),
    };
    let catalog = Box::pin(grant_catalog(db, nodes, actor, scope, &targets)).await?;
    // In a mixed grant, a slug beside a restriction must not silently
    // switch to another connection between review and dispatch.
    for target in entries.iter().filter_map(Value::as_str).map(str::trim) {
        if target.starts_with("nyxid/") || is_engine(target) {
            continue;
        }
        let resolved = catalog
            .iter()
            .find(|s| s.service_slug == target || s.service_id == target)
            .map(|s| s.service_id.clone());
        if let Some(id) = &resolved {
            if ids.contains(id) {
                return Err(invalid());
            }
            if let Some(service) = catalog.iter().find(|s| s.service_id == *id) {
                result.lines.insert(
                    target.to_owned(),
                    display::line("Service · {{name}}", service_label(service, &catalog), ""),
                );
            }
        }
        result.companions.insert(target.to_owned(), resolved);
    }
    let rows = published::stored_operations(
        db,
        catalog
            .iter()
            .filter(|s| ids.contains(&s.service_id))
            .collect(),
    )
    .await?;
    let mut contracts = BTreeMap::new();
    let mut display_bytes = 0;
    for (i, entry) in entries
        .iter_mut()
        .enumerate()
        .filter(|(_, e)| e.is_object())
    {
        let id = entry["id"].as_str().ok_or_else(invalid)?.to_owned();
        let service = catalog
            .iter()
            .find(|s| s.service_id == id)
            .ok_or_else(invalid)?;
        let selectors: Vec<String> =
            serde_json::from_value(entry["endpoint_ids"].clone()).map_err(|_| invalid())?;
        if !(1..=256).contains(&selectors.len()) || result.selections.contains_key(&id) {
            return Err(invalid());
        }
        let field = format!("services[{i}].endpoint_ids");
        let chosen = published::inventory_ids(
            service,
            &published::rows_for(service, &rows),
            &selectors,
            false,
        )
        .map_err(|e| e.invalid(&field))?;
        let preview = Box::pin(published::preview_addition(
            db,
            service,
            &chosen,
            target.as_ref(),
        ))
        .await
        .map_err(|issue| issue.invalid(&field))?;
        let names: Vec<_> = chosen
            .iter()
            .map(|id| {
                let op = service
                    .endpoints
                    .iter()
                    .find(|op| &op.endpoint_id == id)
                    .ok_or_else(invalid)?;
                if !published::safe_label(&op.name) {
                    return Err(invalid());
                }
                let mut label = json!(op.name).to_string();
                if service
                    .endpoints
                    .iter()
                    .filter(|e| e.name == op.name)
                    .nth(1)
                    .is_some()
                {
                    label.push_str(&format!(" (ID {})", json!(op.endpoint_id)));
                }
                Ok(label)
            })
            .collect::<AppResult<_>>()?;
        // The exact quoted labels above stay in the contract, byte for byte.
        let readable = service
            .endpoints
            .iter()
            .map(|e| (&e.endpoint_id, display::operation(&e.name)))
            .collect::<BTreeMap<_, _>>();
        let mut counts = BTreeMap::new();
        for name in readable.values() {
            *counts.entry(name).or_insert(0usize) += 1;
        }
        let mut labels = Vec::new();
        for chosen_id in &chosen {
            let name = readable.get(chosen_id).ok_or_else(invalid)?;
            let mut label = json!(name).to_string();
            if counts.get(name).copied().unwrap_or_default() > 1 {
                label.push_str(&format!(" ({})", display::label(chosen_id)));
            }
            labels.push(label);
        }
        let operations = match labels.split_last() {
            Some((last, others)) if !others.is_empty() => {
                format!("{} and {last}", others.join(", "))
            }
            _ => labels.join(", "),
        };
        let line = display::line(
            "{{name}}: only {{detail}}",
            service_label(service, &catalog),
            operations,
        );
        display_bytes += display::render(&line).len();
        result.lines.insert(id.clone(), line);
        if display_bytes > 3600 {
            return Err(AppError::ValidationError("The operation list is too long for one review. Choose fewer operations per request.".into()));
        }
        let mut selection = preview.selection;
        contracts.insert(
            id.clone(),
            json!([
                selection.expected_revision,
                preview.digest,
                preview.mounted_contracts,
                names
            ]),
        );
        selection.contract_digest = Some(preview.digest);
        entry["endpoint_ids"] = json!(chosen);
        result.selections.insert(id, selection);
    }
    args["services"] = json!(entries);
    // The closed tool schema rejects this field on input. Recompute on retry.
    args["_operation_contracts"] = json!([contracts, result.companions]);
    Ok(result)
}

fn service_label(
    service: &mcp_service::McpToolService,
    catalog: &[mcp_service::McpToolService],
) -> String {
    let mut label = display::service_label(&service.service_name);
    if catalog.iter().any(|s| {
        s.service_id != service.service_id && display::service_label(&s.service_name) == label
    }) {
        label.push_str(&format!(" ({})", display::label(&service.service_id)));
    }
    label
}
