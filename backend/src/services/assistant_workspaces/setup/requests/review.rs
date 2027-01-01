use super::*;
use futures::future::try_join_all;
use guild_client::contract::common::{ExternalIdQuery, HIGHEST};
use operations::Resource;
use std::collections::HashMap;

#[derive(Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Decision {
    Approve { digest: String },
    Decline,
    Preview { agent_id: String },
}

// Session failures must still reject the review. A failed Guild read blocks
// approval of this list but leaves the owner free to reload or decline it.
async fn read<T: serde::de::DeserializeOwned>(
    state: &AppState,
    person: Person,
    call: operations::Call,
) -> Result<Option<T>> {
    let bearer = person.bearer(state).await?;
    Ok(call
        .send_with(bearer)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok()))
}

async fn name(
    state: &AppState,
    person: Person,
    call: operations::Call,
    expected: &str,
) -> Result<Option<String>> {
    #[derive(Deserialize)]
    struct Named {
        id: String,
        name: String,
    }
    Ok(read::<Named>(state, person, call)
        .await?
        .filter(|r| r.id == expected && schema::visible_name(&r.name, 100))
        .map(|r| r.name))
}

fn workspace(entry: &Entry) -> Option<&WorkspaceId> {
    match &entry.target {
        Target::PutConnection { workspace_id, .. }
        | Target::CreateDepartment { workspace_id }
        | Target::UpdateDepartment { workspace_id, .. } => Some(workspace_id),
        _ => None,
    }
}

// A slow workspace service must not hold back Decline once per target. Read
// each workspace once and everything else side by side.
async fn resolve_all(state: &AppState, person: Person, entries: &mut [Entry]) -> Result<()> {
    let ids: HashMap<String, WorkspaceId> = entries
        .iter()
        .filter_map(workspace)
        .map(|id| (id.as_str().to_owned(), id.clone()))
        .collect();
    let names: HashMap<String, Option<String>> =
        try_join_all(ids.into_iter().map(|(key, id)| async move {
            let call = operations::call(state, "getWorkspace", Some(&id), None)?;
            let name = name(state, person, call, &key).await?;
            Ok::<_, Error>((key, name))
        }))
        .await?
        .into_iter()
        .collect();
    try_join_all(
        entries
            .iter_mut()
            .map(|entry| resolve(state, person, entry, &names)),
    )
    .await?;
    Ok(())
}

async fn resolve(
    state: &AppState,
    person: Person,
    entry: &mut Entry,
    names: &HashMap<String, Option<String>>,
) -> Result<()> {
    let mut unreadable = Vec::new();
    if let Some(id) = workspace(entry) {
        match names.get(id.as_str()).cloned().flatten() {
            Some(name) => entry.review["workspace_name"] = json!(name),
            None => unreadable.push("workspace"),
        }
    }
    match &entry.target {
        Target::RotateRuntimeSecret { runtime_id }
        | Target::PutConnection {
            runtime_id: RuntimeRef::Id(runtime_id),
            ..
        } => {
            let call = operations::call(
                state,
                "getRuntime",
                None,
                Some(Resource::Runtime(runtime_id)),
            )?;
            match name(state, person, call, runtime_id.as_str()).await? {
                Some(name) => entry.review["runtime_name"] = json!(name),
                None => unreadable.push("runtime"),
            }
        }
        Target::PutConnection {
            runtime_id: RuntimeRef::External { external_id },
            ..
        } if entry.review["runtime"]["source"] != "new" => {
            let mut call = operations::call(state, "listRuntimes", None, None)?;
            call.request = call.request.query(&ExternalIdQuery {
                external_id: Some(external_id.clone()),
                ..Default::default()
            });
            #[derive(Deserialize)]
            struct Runtime {
                id: RuntimeId,
                name: String,
                external_id: Option<String>,
                owner_subject: Option<String>,
            }
            #[derive(Deserialize)]
            struct Page {
                items: Vec<Runtime>,
            }
            let owner = person.user.to_string();
            let found = read::<Page>(state, person, call).await?.map(|page| {
                page.items.into_iter().find(|r| {
                    r.owner_subject.as_ref() == Some(&owner)
                        && r.external_id.as_ref() == Some(external_id)
                })
            });
            // Only a complete answer without this computer means that it is
            // not registered. All other cases are a failed read.
            match found {
                Some(Some(r)) if schema::visible_name(&r.name, 100) => {
                    entry.review["runtime"] = json!({"source":"owned","name":r.name,"id":r.id});
                }
                Some(None) => {
                    unreadable.push("runtime");
                    entry.review["runtime"] = json!({"source":"missing"});
                }
                _ => unreadable.push("runtime"),
            }
        }
        Target::UpdateDepartment {
            workspace_id,
            department_id,
            ..
        } => {
            let call = operations::call(
                state,
                "getDepartment",
                Some(workspace_id),
                Some(Resource::Department(department_id)),
            )?;
            #[derive(Deserialize)]
            struct Department {
                id: DepartmentId,
                name: String,
                revision: Revision,
            }
            if let Some(current) = read::<Department>(state, person, call).await?
                && &current.id == department_id
                && schema::visible_name(&current.name, 100)
                && (1..=HIGHEST).contains(&current.revision.0)
            {
                entry.review["current_revision"] = json!(current.revision);
                entry.review["department_name"] = json!(current.name);
            } else {
                unreadable.push("department");
            }
        }
        _ => {}
    }
    if !unreadable.is_empty() {
        entry.review["unreadable"] = json!(unreadable);
    }
    Ok(())
}

fn view(row: &Approval, data: &Payload, link: Option<&str>) -> Result<Value> {
    let mut requests = Vec::new();
    for entry in &data.entries {
        let mut item = json!(entry.target);
        item["body"] = serde_json::from_str(&entry.body).map_err(|_| Error::Unavailable)?;
        item["status"] = json!(entry.outcome.status());
        for field in [
            "workspace_name",
            "runtime_name",
            "runtime",
            "current_revision",
            "department_name",
            "unreadable",
        ] {
            if let Some(value) = entry.review.get(field) {
                item[field] = value.clone();
            }
        }
        requests.push(item);
    }
    let mut view = json!({"id":row.id,"status":row.state,"requester":data.requester,
        "requests":requests,"expires_at":row.expires_at});
    if let Some(reason) = &data.reason_code {
        view["reason_code"] = json!(reason);
    }
    if let Some(link) = link {
        view["return_to"] = json!(link);
    }
    if row.state == State::Waiting
        && !data
            .entries
            .iter()
            .any(|e| e.review.get("unreadable").is_some())
    {
        view["digest"] = json!(canonical_digest(&view));
    }
    Ok(view)
}

pub(crate) async fn page(
    state: &AppState,
    person: Person,
    id: &str,
    decision: Option<Decision>,
) -> Result<Value> {
    let (response, approved) = decide(state, person, id, decision).await?;
    if approved {
        send::kick(state, id);
    }
    Ok(response)
}

// Only the transaction that changed waiting to sending schedules delivery.
pub(super) async fn decide(
    state: &AppState,
    person: Person,
    id: &str,
    decision: Option<Decision>,
) -> Result<(Value, bool)> {
    let owner = person.user.to_string();
    active(state, &owner).await?;
    person.admit(state).await?;
    person.revalidate(state).await?;
    let mut row = load(state, &owner, id, None).await?;
    let mut data = open(state, &row).await?;
    if data.sharing.is_some() {
        let view = Box::pin(sharing::decide(state, person, row, data, decision)).await?;
        return Ok((view, false));
    }
    if matches!(decision, Some(Decision::Preview { .. })) {
        return Err(Error::Invalid);
    }
    let link = if let Some(uri) = &data.return_to
        && plans::registered(&state.db, &data.requester.id, uri)
            .await
            .is_ok()
    {
        Some(uri.as_str())
    } else {
        None
    };
    if row.state != State::Waiting {
        return Ok((view(&row, &data, link)?, false));
    }
    let event = if matches!(decision, Some(Decision::Decline)) {
        row.state = State::Declined;
        "workspace_request_declined"
    } else {
        resolve_all(state, person, &mut data.entries).await?;
        let mut changed = false;
        for entry in &data.entries {
            if let Target::UpdateDepartment { revision, .. } = &entry.target
                && let Some(current) = entry.review["current_revision"].as_u64()
                && current != revision.0
            {
                changed = true;
            }
        }
        if changed {
            row.state = State::Failed;
            data.reason_code = Some("revision_changed".into());
            "workspace_request_revision_changed"
        } else {
            let review = view(&row, &data, link)?;
            let Some(Decision::Approve { digest }) = decision else {
                return Ok((review, false));
            };
            if review["digest"].as_str() != Some(digest.as_str()) {
                return Err(Error::Changed);
            }
            row.state = State::Sending;
            "workspace_request_approved"
        }
    };
    active(state, &owner).await?;
    let now = Utc::now();
    if row.state == State::Sending {
        data.start_until = Some((now + RETENTION).timestamp_millis());
        row.due_at = Some(bson::DateTime::from_chrono(now));
        set_deadline(&mut row, now + RETENTION);
    } else {
        let state = row.state;
        finish(&mut row, state, now);
    }
    save(state, &mut row, &data, Some((person, event))).await?;
    Ok((view(&row, &data, link)?, row.state == State::Sending))
}
