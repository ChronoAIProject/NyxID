//! Owner or admin setup of the configured runtime or a verified private runtime.
use guild_client::contract::{
    common::Page,
    ids::{RuntimeId, WorkspaceId},
    runtime::{PutConnection, Scope},
};
use serde_json::{Value, json};

use super::{
    AppState, Connection, Error, Lifecycle, PAGE_SIZE, Person, Resource, Result, Workspace, call,
    parse,
};
use crate::services::{feature_flag_service as flags, guild, security_readiness_service};

pub(super) async fn connect(state: &AppState, person: Person, ws: &WorkspaceId) -> Result<Value> {
    connect_inner(state, person, ws, None, None, true).await
}

pub(super) async fn connect_inner(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    private: Option<&RuntimeId>,
    ticket: Option<&super::super::setup::apply::Ticket>,
    may_create: bool,
) -> Result<Value> {
    let (runtime, scopes) = if let Some(runtime) = private {
        (
            runtime.clone(),
            vec![Scope::AgentsManage, Scope::WorkPerform],
        )
    } else {
        let runtime = RuntimeId::try_from(
            state
                .guild
                .as_ref()
                .ok_or(Error::Refused)?
                .runtime_id
                .clone(),
        )
        .map_err(|_| Error::Unavailable)?;
        let features =
            flags::personal_feature_snapshot(&state.db, &person.user.to_string()).await?;
        if ![
            flags::NYXAGENT_ENGINE_FLAG_KEY,
            flags::ASSISTANT_GUILD_FLAG_KEY,
        ]
        .iter()
        .all(|key| features.enabled.iter().any(|f| f == key))
        {
            return Err(Error::Reason(
                reqwest::StatusCode::FORBIDDEN,
                "agents_disabled",
            ));
        }
        security_readiness_service::require_serving(&state.db, guild::READINESS).await?;
        (
            runtime,
            vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate],
        )
    };
    let place: Workspace = parse(
        &call(state, "getWorkspace", Some(ws), None)?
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
        let mut list = call(state, "listConnections", Some(ws), None)?;
        list.request = list.request.query(&[("limit", PAGE_SIZE)]);
        if let Some(after) = cursor.as_ref() {
            list.request = list.request.query(&[("cursor", after)]);
        }
        let page: Page<Connection> = parse(&list.send(state, person).await?)?;
        if page.items.len() > PAGE_SIZE {
            return Err(Error::Unavailable);
        }
        if let Some(c) = page.items.iter().find(|item| item.runtime_id == runtime) {
            if ticket.is_some()
                && c.scopes.len() == scopes.len()
                && scopes.iter().all(|s| c.scopes.contains(s))
                && matches!(
                    c.delivery_state,
                    super::DeliveryState::Healthy | super::DeliveryState::Retrying
                )
            {
                return Ok(json!({"ok":true}));
            }
            return Err(Error::Conflict);
        }
        if let Some(next) = page.next_cursor {
            if next.is_empty() || next.len() > 512 || Some(&next) == cursor.as_ref() {
                return Err(Error::Unavailable);
            }
            cursor = Some(next);
            continue;
        }
        if !may_create {
            return Err(Error::Reason(reqwest::StatusCode::CONFLICT, "unknown"));
        }
        let mut put = call(
            state,
            "putConnection",
            Some(ws),
            Some(Resource::Runtime(&runtime)),
        )?;
        put.request = put.request.json(&PutConnection::new(scopes.clone()));
        let response = if let Some(ticket) = ticket {
            put.send_for_setup(state, person, ticket).await?
        } else {
            put.send(state, person).await?
        };
        let connected: Connection = parse(&response)?;
        if connected.runtime_id != runtime
            || ticket.is_some()
                && (connected.scopes.len() != scopes.len()
                    || !scopes.iter().all(|s| connected.scopes.contains(s))
                    || !matches!(
                        connected.delivery_state,
                        super::DeliveryState::Healthy | super::DeliveryState::Retrying
                    ))
        {
            return Err(Error::Unavailable);
        }
        return Ok(json!({"ok":true}));
    }
    Err(Error::Unavailable)
}
