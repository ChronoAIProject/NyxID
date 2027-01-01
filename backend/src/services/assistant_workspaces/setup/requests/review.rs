use super::*;
use futures::future::try_join_all;
use guild_client::contract::{
    common::{Assignee, ExternalIdQuery, HIGHEST, Page, PageQuery, WorkspaceLimits},
    ids::MemberId,
    trigger::{TriggerSource, WorkTemplate},
};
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
        Target::UpdateWorkspace { workspace_id, .. }
        | Target::CreateTrigger { workspace_id }
        | Target::UpdateTrigger { workspace_id, .. }
        | Target::CreateAgent { workspace_id }
        | Target::PutConnection { workspace_id, .. }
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
    let names: HashMap<String, Option<Value>> =
        try_join_all(ids.into_iter().map(|(key, id)| async move {
            let call = operations::call(state, "getWorkspace", Some(&id), None)?;
            let workspace = read::<Value>(state, person, call).await?.filter(|w| {
                w["id"] == key
                    && w["name"]
                        .as_str()
                        .is_some_and(|n| schema::visible_name(n, 100))
            });
            Ok::<_, Error>((key, workspace))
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

async fn agent_name(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    id: &AgentId,
) -> Result<Option<String>> {
    let call = operations::call(state, "getAgent", Some(ws), Some(Resource::Agent(id)))?;
    name(state, person, call, id.as_str()).await
}

async fn member_name(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    id: &MemberId,
) -> Result<Option<String>> {
    #[derive(Deserialize)]
    struct Member {
        id: MemberId,
        display_name: String,
    }
    let mut query = PageQuery {
        limit: Some(200),
        cursor: None,
    };
    for _ in 0..32 {
        let mut call = operations::call(state, "listMembers", Some(ws), None)?;
        call.request = call.request.query(&query);
        let Some(page) = read::<Page<Member>>(state, person, call).await? else {
            break;
        };
        if let Some(m) = page.items.into_iter().find(|m| m.id == *id) {
            return Ok(schema::visible_name(&m.display_name, 100).then_some(m.display_name));
        }
        if page
            .next_cursor
            .as_ref()
            .is_none_or(|c| c.is_empty() || c.len() > 512 || Some(c) == query.cursor.as_ref())
        {
            break;
        }
        query.cursor = page.next_cursor;
    }
    Ok(None)
}

async fn template_names(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    template: &WorkTemplate,
    review: &mut Value,
    unreadable: &mut Vec<&'static str>,
) -> Result<()> {
    let department = template.department_id.clone().map(Assignee::from);
    for (field, target) in [
        ("assignee_name", template.assignee.as_ref()),
        ("department_name", department.as_ref()),
    ] {
        let (kind, found) = match target {
            None => continue,
            Some(Assignee::Agent(id)) => ("agent", agent_name(state, person, ws, id).await?),
            Some(Assignee::Department { id, .. }) => (
                "department",
                name(
                    state,
                    person,
                    operations::call(
                        state,
                        "getDepartment",
                        Some(ws),
                        Some(Resource::Department(id)),
                    )?,
                    id.as_str(),
                )
                .await?,
            ),
            Some(Assignee::Member(id)) => ("member", member_name(state, person, ws, id).await?),
        };
        if let Some(n) = found {
            review[field] = json!(n);
        } else {
            unreadable.push(kind);
        }
    }
    Ok(())
}

pub(super) fn next_start(
    source: &Value,
    now: chrono::DateTime<Utc>,
) -> Option<chrono::DateTime<Utc>> {
    use crate::models::trigger_schedule::{ScheduleKind, ScheduleSpec};
    let spec = ScheduleSpec {
        timing: ScheduleKind::Cron {
            expression: source["cron"].as_str()?.to_owned(),
            timezone: source["time_zone"].as_str()?.to_owned(),
        },
        start: None,
        end: None,
        max_runs: None,
        grace_seconds: None,
    };
    crate::services::trigger_schedule::compute::next(&spec, now)
        .ok()
        .flatten()
}

async fn resolve(
    state: &AppState,
    person: Person,
    entry: &mut Entry,
    names: &HashMap<String, Option<Value>>,
) -> Result<()> {
    let mut unreadable = Vec::new();
    let current = workspace(entry).and_then(|id| names.get(id.as_str())?.as_ref());
    if let Some(w) = current {
        entry.review["workspace_name"] = w["name"].clone();
    } else if workspace(entry).is_some() {
        unreadable.push("workspace");
    }
    match &entry.target {
        Target::UpdateWorkspace { workspace_id, .. } => {
            let body: Value = serde_json::from_str(&entry.body).map_err(|_| Error::Unavailable)?;
            if let Some(w) = current {
                if let Some(revision) = w["revision"].as_u64().filter(|n| (1..=HIGHEST).contains(n))
                {
                    entry.review["current_revision"] = json!(revision);
                } else {
                    unreadable.push("workspace");
                }
                if let Some(changes) = body["limits"].as_object() {
                    if let Ok(stored) =
                        serde_json::from_value::<WorkspaceLimits>(w["limits"].clone())
                    {
                        let limits = json!(stored);
                        let defaults = json!(WorkspaceLimits::DEFAULTS);
                        let mut used = Vec::new();
                        for key in changes.keys() {
                            let value = limits.get(key).unwrap_or_else(|| {
                                used.push(key);
                                &defaults[key]
                            });
                            if value.as_u64().is_none_or(|n| n > HIGHEST) {
                                unreadable.push("workspace");
                                break;
                            }
                            entry.review["current_limits"][key] = value.clone();
                        }
                        entry.review["default_limits"] = json!(used);
                    } else {
                        unreadable.push("workspace");
                    }
                }
            }
            for (field, value) in [
                ("coordinator_name", &body["coordinator"]),
                (
                    "current_coordinator_name",
                    &current.unwrap_or(&Value::Null)["coordinator"],
                ),
            ] {
                if value.is_null() {
                    continue;
                }
                let Ok(id) = serde_json::from_value::<AgentId>(value.clone()) else {
                    unreadable.push("agent");
                    continue;
                };
                if field == "current_coordinator_name" {
                    entry.review["current_coordinator"] = json!(id);
                }
                if let Some(n) = agent_name(state, person, workspace_id, &id).await? {
                    entry.review[field] = json!(n);
                } else {
                    unreadable.push("agent");
                }
            }
        }
        Target::CreateAgent { .. } => {
            let body: Value = serde_json::from_str(&entry.body).map_err(|_| Error::Unavailable)?;
            let id = body["key_id"].as_str().ok_or(Error::Unavailable)?;
            if let Some(key) = inventory::connected(&state.db, &person.user.to_string())
                .await
                .ok()
                .and_then(|mut keys| keys.remove(id))
                && key.agent_key()
                && schema::visible_name(&key.name, 100)
            {
                entry.review["key_name"] = json!(key.name);
            } else {
                unreadable.push("key");
            }
        }
        Target::CreateTrigger { workspace_id } | Target::UpdateTrigger { workspace_id, .. } => {
            let body: Value = serde_json::from_str(&entry.body).map_err(|_| Error::Unavailable)?;
            if let Target::UpdateTrigger { trigger_id, .. } = &entry.target {
                let call = operations::call(
                    state,
                    "getTrigger",
                    Some(workspace_id),
                    Some(Resource::Trigger(trigger_id)),
                )?;
                #[derive(Deserialize)]
                struct Schedule {
                    id: TriggerId,
                    revision: Revision,
                    name: String,
                    enabled: bool,
                    source: TriggerSource,
                    template: WorkTemplate,
                }
                if let Some(old) = read::<Schedule>(state, person, call).await?
                    && old.id == *trigger_id
                    && schema::visible_name(&old.name, 100)
                    && (1..=HIGHEST).contains(&old.revision.0)
                {
                    entry.review["trigger_name"] = json!(old.name);
                    entry.review["current_revision"] = json!(old.revision);
                    let mut previous =
                        json!({"enabled":old.enabled,"source":old.source,"template":old.template});
                    if input::validate_schedule(&previous["source"]).is_err()
                        || !input::reviewable(&previous)
                        || previous.to_string().contains("whsec_")
                        || !schema::visible_name(&old.template.title, 200)
                    {
                        unreadable.push("trigger");
                    } else {
                        template_names(
                            state,
                            person,
                            workspace_id,
                            &old.template,
                            &mut previous,
                            &mut unreadable,
                        )
                        .await?;
                        entry.review["current"] = previous;
                    }
                } else {
                    unreadable.push("trigger");
                }
            }
            if let Some(template) = body.get("template") {
                let template: WorkTemplate =
                    serde_json::from_value(template.clone()).map_err(|_| Error::Unavailable)?;
                template_names(
                    state,
                    person,
                    workspace_id,
                    &template,
                    &mut entry.review,
                    &mut unreadable,
                )
                .await?;
            }
        }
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
        let mut seen = std::collections::HashSet::new();
        unreadable.retain(|kind| seen.insert(*kind));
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
            "coordinator_name",
            "current_coordinator",
            "current_coordinator_name",
            "current_limits",
            "default_limits",
            "trigger_name",
            "current",
            "assignee_name",
            "key_name",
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
    for item in view["requests"].as_array_mut().unwrap() {
        if matches!(
            item["operation"].as_str(),
            Some("createTrigger" | "updateTrigger")
        ) && item["body"]
            .get("enabled")
            .or_else(|| item["current"].get("enabled"))
            .and_then(Value::as_bool)
            != Some(false)
            && let Some(source) = item["body"]
                .get("source")
                .or_else(|| item["current"].get("source"))
            && let Some(next) = next_start(source, Utc::now())
        {
            item["next_start"] = json!(next);
        }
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
            if let Some(revision) = entry.target.revision()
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
