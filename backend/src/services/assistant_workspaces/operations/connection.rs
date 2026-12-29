//! Workspace connections for NyxID, CMA and verified private runtimes.
use guild_client::contract::{
    common::Page,
    ids::{RuntimeId, WorkspaceId},
    runtime::{PutConnection, Scope},
};
use serde_json::{Value, json};

use super::{
    AppState, Connection, DeliveryState, Error, Lifecycle, PAGE_SIZE, Person, Resource, Result,
    Workspace, call, parse,
};
use crate::services::{feature_flag_service as flags, guild, security_readiness_service};

#[derive(Clone, Copy)]
pub(super) enum Target<'a> {
    Nyxid,
    Private(&'a RuntimeId),
    Cma(&'a RuntimeId),
}

pub(super) async fn connect(state: &AppState, person: Person, ws: &WorkspaceId) -> Result<Value> {
    connect_inner(state, person, ws, Target::Nyxid, None, true).await
}

pub(super) async fn connect_inner(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    target: Target<'_>,
    ticket: Option<&super::super::setup::apply::Ticket>,
    may_create: bool,
) -> Result<Value> {
    let preserve = !matches!(target, Target::Nyxid);
    let mut scopes = vec![Scope::AgentsManage, Scope::WorkPerform];
    if !matches!(target, Target::Cma(_)) {
        scopes.push(Scope::WorkCreate);
    }
    let runtime = if let Target::Private(id) | Target::Cma(id) = target {
        id.clone()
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
        runtime
    };
    let place: Workspace = parse(
        &call(state, "getWorkspace", Some(ws), None)?
            .send(state, person)
            .await?,
    )?;
    // CMA pays for its own runs, so the workspace does not have to use credits.
    let pays = matches!(target, Target::Cma(_)) || place.spend_unit.as_deref() == Some("credit");
    if place.id != *ws || !matches!(place.state, Lifecycle::Active) || !pays {
        return Err(Error::Conflict);
    }
    if preserve && place.stopped.is_some() {
        return Err(Error::Reason(
            reqwest::StatusCode::CONFLICT,
            "workspace_stopped",
        ));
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
            if !matches!(
                c.delivery_state,
                DeliveryState::Healthy | DeliveryState::Retrying
            ) {
                return Err(if matches!(target, Target::Cma(_)) {
                    Error::Reason(reqwest::StatusCode::CONFLICT, "connection_disabled")
                } else {
                    Error::Conflict
                });
            }
            if preserve {
                if scopes.iter().all(|s| c.scopes.contains(s)) {
                    return Ok(json!({"ok":true}));
                }
                // A PUT replaces the set. Never drop a grant, even a newer
                // one this client cannot represent.
                if c.scopes.contains(&Scope::Unknown) {
                    return Err(Error::Conflict);
                }
                for scope in &c.scopes {
                    if !scopes.contains(scope) {
                        scopes.push(*scope);
                    }
                }
            } else if c.scopes.len() == scopes.len() && scopes.iter().all(|s| c.scopes.contains(s))
            {
                return Ok(json!({"ok":true}));
            } else {
                return Err(Error::Conflict);
            }
        } else if let Some(next) = page.next_cursor {
            if next.is_empty() || next.len() > 512 || Some(&next) == cursor.as_ref() {
                return Err(Error::Unavailable);
            }
            cursor = Some(next);
            continue;
        }
        if preserve && !may_create && ticket.is_none() {
            return Err(Error::Reason(
                reqwest::StatusCode::FORBIDDEN,
                "connection_admin",
            ));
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
            if matches!(target, Target::Private(_)) {
                super::super::setup::Actor::Human(person)
                    .check(state, true)
                    .await?;
            }
            put.send(state, person).await?
        };
        let connected: Connection = parse(&response)?;
        if connected.runtime_id != runtime
            || (ticket.is_some() || preserve)
                && (connected.scopes.len() != scopes.len()
                    || !scopes.iter().all(|s| connected.scopes.contains(s))
                    || !matches!(
                        connected.delivery_state,
                        DeliveryState::Healthy | DeliveryState::Retrying
                    ))
        {
            return Err(Error::Unavailable);
        }
        return Ok(json!({"ok":true}));
    }
    Err(Error::Unavailable)
}
