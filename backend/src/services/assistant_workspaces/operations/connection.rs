//! Admin-initiated setup of the one configured runtime, separate from personal sharing.
use guild_client::contract::{
    common::Page,
    ids::{RuntimeId, WorkspaceId},
    operation::{Method, OPERATIONS, Repeat},
    runtime::{PutConnection, Scope},
};
use serde_json::{Value, json};

use super::{
    AppState, Call, Connection, Error, Lifecycle, PAGE_SIZE, Person, Result, Workspace, call, parse,
};
use crate::services::{feature_flag_service as flags, guild, security_readiness_service};

pub(super) async fn connect(state: &AppState, person: Person, ws: &WorkspaceId) -> Result<Value> {
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    let runtime = RuntimeId::try_from(
        state
            .guild
            .as_ref()
            .ok_or(Error::Refused)?
            .runtime_id
            .clone(),
    )
    .map_err(|_| Error::Unavailable)?;
    let features = flags::personal_feature_snapshot(&state.db, &person.user.to_string()).await?;
    if ![
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        flags::ASSISTANT_GUILD_FLAG_KEY,
    ]
    .iter()
    .all(|key| features.enabled.iter().any(|f| f == key))
    {
        return Err(Error::Refused);
    }
    security_readiness_service::require_serving(&state.db, guild::READINESS).await?;
    let place: Workspace = parse(
        &call(state, "getWorkspace", Some(ws), None, None)?
            .send(state, person)
            .await?,
    )?;
    if place.id != *ws
        || !matches!(place.state, Lifecycle::Active)
        || place.spend_unit.as_deref() != Some("credit")
    {
        return Err(Error::Conflict);
    }
    // The receiver's PUT is an upsert. Check even sparse pages immediately
    // before writing. A truncated or looping listing cannot prove absence.
    let mut cursor: Option<String> = None;
    for _ in 0..100 {
        let mut list = call(state, "listConnections", Some(ws), None, None)?;
        list.request = list.request.query(&[("limit", PAGE_SIZE)]);
        if let Some(after) = cursor.as_ref() {
            list.request = list.request.query(&[("cursor", after)]);
        }
        let page: Page<Connection> = parse(&list.send(state, person).await?)?;
        if page.items.len() > PAGE_SIZE {
            return Err(Error::Unavailable);
        }
        if page.items.iter().any(|item| item.runtime_id == runtime) {
            return Err(Error::Conflict);
        }
        if let Some(next) = page.next_cursor {
            if next.is_empty() || next.len() > 512 || Some(&next) == cursor.as_ref() {
                return Err(Error::Unavailable);
            }
            cursor = Some(next);
            continue;
        }
        let op = OPERATIONS
            .iter()
            .find(|op| {
                op.id == "putConnection"
                    && matches!((op.method, op.repeat), (Method::Put, Repeat::Natural))
            })
            .ok_or(Error::Unavailable)?;
        let path = op
            .path
            .replace("{workspace_id}", ws.as_str())
            .replace("{runtime_id}", runtime.as_str());
        let request = config
            .http
            .put(format!("{}{path}", config.base))
            .json(&PutConnection {
                scopes: vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate],
            });
        let response = Call {
            request,
            success: op.success(),
        }
        .send(state, person)
        .await?;
        let connected: Connection = parse(&response)?;
        if connected.runtime_id != runtime {
            return Err(Error::Unavailable);
        }
        return Ok(json!({"ok":true}));
    }
    Err(Error::Unavailable)
}
