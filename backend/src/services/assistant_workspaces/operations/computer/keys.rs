//! The signed-in person links a key by ID. No runner file or setup grant is involved.
use super::*;
use crate::models::api_key;
use crate::services::agent_key_introspection::KeyAudience;
use futures::{StreamExt, TryStreamExt, stream};
use mongodb::bson::{Document, doc};

pub(super) fn private(runtime: &Value, owner: &str) -> bool {
    runtime["owner_subject"] == owner
        && runtime["visibility"] == "private"
        && runtime["state"] == "active"
}

async fn owned(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    id: &AgentId,
    write: bool,
) -> Result<Registration> {
    SetupActor::Human(person).check(state, write).await?;
    let me = leave::membership(state, person, ws)
        .await?
        .ok_or(Error::Refused)?;
    if !matches!(me.role, Some(Role::Member | Role::Admin | Role::Owner)) {
        return Err(Error::Refused);
    }
    let place: Workspace = parse(
        &call(state, "getWorkspace", Some(ws), None)?
            .send(state, person)
            .await?,
    )?;
    if &place.id != ws || place.state != Lifecycle::Active || place.stopped.is_some() {
        return Err(Error::Changed);
    }
    let row: Registration = parse(
        &call(state, "getAgent", Some(ws), Some(Resource::Agent(id)))?
            .send(state, person)
            .await?,
    )?;
    if row.agent.id != *id
        || row.agent.owner != AgentOwner::Member(me.member_id)
        || !matches!(row.agent.state, AgentState::Active | AgentState::Paused)
    {
        return Err(Error::Refused);
    }
    let runtime: Value = parse(
        &call(
            state,
            "getRuntime",
            None,
            Some(Resource::Runtime(&row.agent.runtime_id)),
        )?
        .send(state, person)
        .await?,
    )?;
    if runtime["id"] != row.agent.runtime_id.as_str()
        || !private(&runtime, &person.user.to_string())
    {
        return Err(Error::Refused);
    }
    Ok(row)
}

async fn audience(state: &AppState) -> Result<Option<KeyAudience>> {
    let receiver = &state
        .workspaces
        .as_ref()
        .ok_or(Error::Refused)?
        .introspector;
    match KeyAudience::for_receiver(&state.db, receiver).await {
        Ok(a) => Ok(Some(a)),
        Err(AppError::Unauthorized(_)) => Ok(None),
        Err(_) => Err(Error::Unavailable),
    }
}

// Inactive keys are absent from the picker, but the owner can still unlink them.
async fn bound(state: &AppState, owner: &str, keys: &[String]) -> Result<Vec<Value>> {
    let ids: Vec<_> = keys
        .iter()
        .filter(|id| Uuid::parse_str(id).is_ok())
        .cloned()
        .collect();
    let mut rows = state
        .db
        .collection::<Document>(api_key::COLLECTION_NAME)
        .find(doc! {"user_id":owner,"_id":{"$in":ids}})
        .projection(doc! {"name":1})
        .await?;
    let mut linked = vec![];
    while let Some(row) = rows.try_next().await? {
        let name = row.get_str("name").map_err(|_| Error::Unavailable)?;
        let id = row.get_str("_id").map_err(|_| Error::Unavailable)?;
        linked.push(json!({"id":id,"name":name}));
    }
    Ok(linked)
}

pub(super) async fn read(
    state: &AppState,
    person: Person,
    ws: WorkspaceId,
    id: AgentId,
) -> Result<Value> {
    let row = owned(state, person, &ws, &id, false).await?;
    let owner = person.user.to_string();
    let linked = bound(state, &owner, &row.key_ids).await?;
    let audience = audience(state).await?;
    let active = setup::inventory::connected(&state.db, &owner).await?;
    let available: Vec<_> = stream::iter(
        active
            .into_values()
            .filter(|k| !row.key_ids.contains(&k.id)),
    )
    .map(|key| {
        let audience = &audience;
        let owner = &owner;
        async move {
            let allowed = match audience {
                Some(service) => service.allows(&state.db, owner, &key.id).await?,
                None => false,
            };
            Ok::<_, Error>(json!({"id":key.id,"name":key.name,"allowed":allowed}))
        }
    })
    .buffered(4)
    .try_collect()
    .await?;
    SetupActor::Human(person).check(state, false).await?;
    Ok(json!({"agent":id,"linked":linked,"available":available,"configured":audience.is_some()}))
}

fn conflict(code: &'static str) -> Error {
    Error::Reason(StatusCode::CONFLICT, code)
}

pub(in crate::services::assistant_workspaces::operations) async fn change(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    id: AgentId,
    key: Uuid,
    link: bool,
) -> Result<Value> {
    let row = owned(state, person, ws, &id, true).await?;
    let owner = person.user.to_string();
    let key_id = key.to_string();
    if link {
        if !setup::inventory::connected(&state.db, &owner)
            .await?
            .contains_key(&key_id)
        {
            return Err(conflict("key_inactive"));
        }
        let service = audience(state)
            .await?
            .ok_or_else(|| conflict("key_service_unavailable"))?;
        if !service.allows(&state.db, &owner, &key_id).await? {
            return Err(conflict("key_service_denied"));
        }
    } else if !row.key_ids.contains(&key_id)
        || bound(state, &owner, std::slice::from_ref(&key_id))
            .await?
            .is_empty()
    {
        return Err(Error::Changed);
    }
    SetupActor::Human(person).check(state, true).await?;
    let operation = if link {
        "putAgentKey"
    } else {
        "removeAgentKey"
    };
    let response = call(state, operation, Some(ws), Some(Resource::Key(&id, &key)))?
        .send(state, person)
        .await;
    match response {
        Err(Error::Reason(_, "already_exists")) if link => return Err(conflict("key_taken")),
        Err(Error::Unavailable) => {
            let current = owned(state, person, ws, &id, false).await?;
            if current.agent.runtime_id != row.agent.runtime_id
                || current.key_ids.contains(&key_id) != link
            {
                return Err(Error::Unavailable);
            }
        }
        Err(e) => return Err(e),
        Ok(bytes) if link => {
            let updated: Registration = parse(&bytes)?;
            if updated.agent.id != id
                || updated.agent.runtime_id != row.agent.runtime_id
                || updated.agent.owner != row.agent.owner
                || !updated.key_ids.contains(&key_id)
            {
                return Err(Error::Changed);
            }
        }
        Ok(_) => {}
    }
    Ok(json!({"ok":true}))
}
