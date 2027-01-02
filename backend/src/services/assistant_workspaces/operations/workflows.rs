//! Contracts use the same bounded transport and live person as other workspace reads.
//! Only built-in keys can add or publish workflows from this surface.
use super::*;
use crate::services::feature_flag_service as flags;
use guild_client::contract::contracts::{
    ApproveContract, BuiltInContract, ChainEntry, Contract, ContractGraph, ContractRun,
    ContractVersion, CreateContract, StartContract, Verification, WorkItemContract,
};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum View {
    Contracts,
    BuiltInContracts,
    Contract,
    ContractVersions,
    ContractVersion,
    ContractRun,
    ContractGraph,
    ContractHistory,
    ContractVerification,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Command {
    Add {
        built_in: String,
    },
    Publish {
        id: ContractId,
        built_in: String,
    },
    Approve {
        id: ContractId,
        number: u32,
        binding: ApproveContract,
    },
    Revoke {
        id: ContractId,
        number: u32,
    },
    Start {
        id: ContractId,
        number: u32,
        needs: BTreeMap<String, Value>,
        title: Option<String>,
    },
}

pub(super) fn command_name(name: &str) -> bool {
    (1..=56).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

pub(super) fn field(path: &str) -> bool {
    let Some((group, name)) = path.strip_prefix('/').and_then(|s| s.split_once('/')) else {
        return false;
    };
    match group {
        "roles" => {
            (1..=64).contains(&name.len())
                && name
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        }
        "checks" => command_name(name),
        "needs" => {
            (1..=64).contains(&name.len())
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
        }
        _ => false,
    }
}

pub(super) async fn require_access(state: &AppState, person: Person) -> Result<()> {
    let enabled = flags::personal_flags_enabled(
        &state.db,
        &person.user.to_string(),
        &[flags::WORKSPACE_CONTRACTS_FLAG_KEY],
    )
    .await?;
    if enabled.is_empty() {
        return Err(Error::Missing);
    }
    Ok(())
}

async fn send(state: &AppState, person: Person, request: Call) -> Result<Vec<u8>> {
    require_access(state, person).await?;
    request
        .send_checked(
            person.bearer(state).await?,
            None,
            Some(ResponseContext::Workflow),
        )
        .await
}

// The page needs the outline and evidence, never the program files.
fn check_version(
    row: &mut ContractVersion,
    id: Option<&ContractId>,
    number: Option<u32>,
) -> Result<()> {
    if row.number == 0 || row.contract_id.as_ref() != id || number.is_some_and(|n| n != row.number)
    {
        return Err(Error::Unavailable);
    }
    row.source = None;
    Ok(())
}

// The pinned enums deserialize newer tags as Unknown. Preserve just the tag
// for a read-only label, never the payload of an unfamiliar variant.
fn label_unknown(projected: &mut Value, original: &Value) {
    match projected {
        Value::Array(rows) => {
            for (i, row) in rows.iter_mut().enumerate() {
                label_unknown(row, &original[i]);
            }
        }
        Value::Object(fields) => {
            for (key, value) in fields {
                let raw = &original[key.as_str()];
                match key.as_str() {
                    "kind" | "type" | "state" | "waits_for" | "outcome" if value == "unknown" => {
                        if let Some(tag) = raw.as_str()
                            && (1..=64).contains(&tag.len())
                            && tag
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
                        {
                            *value = json!(tag);
                        }
                    }
                    "items" | "version" | "outline" | "steps" | "needs" | "examples" | "graph"
                    | "run" | "nodes" | "evidence" | "edges" => label_unknown(value, raw),
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

pub(super) async fn read(
    state: &AppState,
    person: Person,
    view: View,
    query: Read,
) -> Result<Value> {
    let Read {
        workspace: Some(ws),
        contract,
        number,
        item,
        cursor,
        view: _,
        q: None,
        status: None,
        from_comment_id: None,
        ask: None,
        proposal: None,
        may_start_for: None,
        agent: None,
        root: None,
        kind: None,
        by: None,
        from: None,
        to: None,
        all: None,
        limit: None,
        department: None,
    } = query
    else {
        return Err(Error::Invalid);
    };
    let (name, paged) = match (view, &contract, number, &item) {
        (View::Contracts, None, None, None) => ("listContracts", true),
        (View::BuiltInContracts, None, None, None) => ("listBuiltInContracts", false),
        (View::Contract, Some(_), None, None) => ("getContract", false),
        (View::ContractVersions, Some(_), None, None) => ("listContractVersions", true),
        (View::ContractVersion, Some(_), Some(1..), None) => ("getContractVersion", false),
        (View::ContractRun, None, None, Some(_)) => ("getContractRun", false),
        (View::ContractGraph, None, None, Some(_)) => ("getContractGraph", false),
        (View::ContractHistory, None, None, Some(_)) => ("listContractHistory", true),
        (View::ContractVerification, None, None, Some(_)) => ("verifyContractRun", false),
        _ => return Err(Error::Invalid),
    };
    let resource = contract
        .as_ref()
        .map(|id| Resource::Contract(id, number))
        .or_else(|| item.as_ref().map(Resource::Item));
    let mut req = call(state, name, Some(&ws), resource)?;
    if paged {
        req.request = req.request.query(&[("limit", PAGE_SIZE)]);
        if let Some(cursor) = &cursor {
            req.request = req.request.query(&[("cursor", cursor)]);
        }
    } else if cursor.is_some() {
        return Err(Error::Invalid);
    }
    let bytes = send(state, person, req).await?;
    let mut projected = match view {
        View::Contracts => {
            let result = checked_page::<Contract>(&bytes)?;
            if result.items.iter().any(|c| c.workspace_id != ws) {
                return Err(Error::Unavailable);
            }
            value(result)
        }
        View::BuiltInContracts => {
            let mut result = checked_page::<BuiltInContract>(&bytes)?;
            if result.next_cursor.is_some() {
                return Err(Error::Unavailable);
            }
            for builtin in &mut result.items {
                check_version(&mut builtin.version, None, None)?;
                builtin.version.approval = None;
            }
            value(result)
        }
        View::Contract => {
            let row: Contract = parse(&bytes)?;
            if row.workspace_id != ws || Some(&row.id) != contract.as_ref() {
                return Err(Error::Unavailable);
            }
            value(row)
        }
        View::ContractVersions => {
            let mut result = checked_page::<ContractVersion>(&bytes)?;
            for row in &mut result.items {
                check_version(row, contract.as_ref(), None)?;
            }
            value(result)
        }
        View::ContractVersion => {
            let mut row = parse(&bytes)?;
            check_version(&mut row, contract.as_ref(), number)?;
            value(row)
        }
        View::ContractRun => {
            let row: ContractRun = parse(&bytes)?;
            if Some(&row.work_item_id) != item.as_ref() {
                return Err(Error::Unavailable);
            }
            value(row)
        }
        View::ContractGraph => {
            let row: ContractGraph = parse(&bytes)?;
            if row.run.as_ref().map(|run| &run.work_item_id) != item.as_ref() {
                return Err(Error::Unavailable);
            }
            value(row)
        }
        View::ContractHistory => {
            let rows = checked_page::<ChainEntry>(&bytes)?;
            if rows
                .items
                .iter()
                .any(|entry| entry.erased == entry.body.is_some())
            {
                return Err(Error::Unavailable);
            }
            value(rows)
        }
        View::ContractVerification => value(parse::<Verification>(&bytes)?),
    }?;
    if !matches!(view, View::ContractHistory | View::ContractVerification) {
        let original: Value = parse(&bytes)?;
        label_unknown(&mut projected, &original);
        if matches!(view, View::ContractRun)
            && projected["ended"]["reason"] == "work_limit"
            && let Some(limit @ ("depth" | "children" | "descendants")) =
                original["ended"]["limit"].as_str()
        {
            projected["ended"]["limit"] = json!(limit);
        }
    }
    Ok(projected)
}

pub(super) async fn change(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    key: Uuid,
    command: Command,
) -> Result<Value> {
    let (name, resource, body, keyed) = match &command {
        Command::Add { built_in } | Command::Publish { built_in, .. } => {
            let (name, resource) = match &command {
                Command::Publish { id, .. } => {
                    ("publishContractVersion", Some(Resource::Contract(id, None)))
                }
                _ => ("createContract", None),
            };
            if !(1..=64).contains(&built_in.len())
                || !built_in
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
            {
                return Err(Error::Invalid);
            }
            let built_in = built_in.clone();
            (
                name,
                resource,
                Some(value(CreateContract::BuiltIn { built_in })?),
                true,
            )
        }
        Command::Approve {
            id,
            number,
            binding,
        } => {
            if *number == 0
                || binding.hash.len() != 64
                || !binding
                    .hash
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                || binding
                    .roles
                    .keys()
                    .any(|key| !field(&format!("/roles/{key}")))
                || binding.checks.keys().any(|key| !command_name(key))
            {
                return Err(Error::Invalid);
            }
            (
                "approveContract",
                Some(Resource::Contract(id, Some(*number))),
                Some(value(binding)?),
                false,
            )
        }
        Command::Revoke { id, number } => (
            "revokeContractApproval",
            Some(Resource::Contract(id, Some(*number))),
            None,
            false,
        ),
        Command::Start {
            id,
            number,
            needs,
            title,
        } => {
            if *number == 0
                || needs.iter().any(|(key, v)| {
                    !field(&format!("/needs/{key}"))
                        || !matches!(v, Value::Bool(_) | Value::Number(_) | Value::String(_))
                })
            {
                return Err(Error::Invalid);
            }
            let body = StartContract {
                version: Some(*number),
                needs: needs.clone(),
                title: title
                    .as_deref()
                    .map(|s| name_text(crate::services::guild::one_line(s), 200))
                    .transpose()?,
                department_id: None,
                project_id: None,
                priority: None,
                labels: vec![],
                originator_subject: None,
                creator_ref: None,
                follows_id: None,
            };
            (
                "startContract",
                Some(Resource::Contract(id, None)),
                Some(value(body)?),
                true,
            )
        }
    };
    let mut req = call(state, name, Some(ws), resource)?;
    if keyed {
        req.request = req.request.header("Idempotency-Key", key.to_string());
    }
    if let Some(body) = body {
        req.request = req.request.json(&body);
    }
    let bytes = send(state, person, req).await?;
    match command {
        Command::Add { .. } => {
            let row: Contract = parse(&bytes)?;
            if row.workspace_id != *ws {
                return Err(Error::Unavailable);
            }
            Ok(json!({"id":row.id}))
        }
        Command::Publish { id, .. } => {
            let mut row = parse(&bytes)?;
            check_version(&mut row, Some(&id), None)?;
            Ok(json!({"number":row.number}))
        }
        Command::Approve {
            id,
            number,
            binding,
        } => {
            let mut row = parse(&bytes)?;
            check_version(&mut row, Some(&id), Some(number))?;
            if row.hash != binding.hash || row.approval.as_ref().map(|a| &a.hash) != Some(&row.hash)
            {
                return Err(Error::Unavailable);
            }
            Ok(json!({"ok":true}))
        }
        Command::Revoke { .. } => Ok(json!({"ok":true})),
        Command::Start { id, number, .. } => {
            #[derive(Deserialize)]
            struct Started {
                workspace_id: WorkspaceId,
                id: WorkItemId,
                contract: WorkItemContract,
            }
            let row: Started = parse(&bytes)?;
            if row.workspace_id != *ws
                || row.contract.contract_id != id
                || row.contract.version != number
            {
                return Err(Error::Unavailable);
            }
            Ok(json!({"id":row.id}))
        }
    }
}

pub(super) fn stopped_result(result: &mut Value, output: &Value) {
    for key in ["open_points", "merges"] {
        if let Some(rows) = output[key].as_array() {
            result[key] = Value::Array(
                rows.iter()
                    .map(|row| {
                        let mut point = json!({});
                        for field in ["step", "key", "reason", "findings", "report", "commit"] {
                            if let Some(text) = row[field].as_str() {
                                point[field] = json!(text);
                            }
                        }
                        if let Some(order) = row["order"].as_u64() {
                            point["order"] = json!(order);
                        }
                        if let Some(cut) = row["cut"].as_bool() {
                            point["cut"] = json!(cut);
                        }
                        if let Some(id) = row["work_item_id"]
                            .as_str()
                            .and_then(|id| WorkItemId::try_from(id.to_owned()).ok())
                        {
                            point["work_item_id"] = json!(id);
                        }
                        point
                    })
                    .collect(),
            );
        }
    }
    if let Some(partial) = output["partial"].as_bool() {
        result["partial"] = json!(partial);
    }
    if let Some(omitted) = output["omitted"].as_u64() {
        result["omitted"] = json!(omitted);
    }
}
