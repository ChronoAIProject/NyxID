//! A chat can prepare a change. Only the signed-in member sends the PATCH.
use super::*;
use crate::services::{
    assistant_acknowledgement_service::{self as acks, ChatAuthority},
    assistant_continuation::canonical_digest,
    assistant_workspaces::setup::{
        Actor as SetupActor,
        intent::{self, Kind},
    },
};

pub(super) fn deployment(state: &AppState) -> Result<String> {
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    Ok(canonical_digest(&json!([config.base, config.client_id])))
}

pub(super) fn update(starts: u32) -> Result<UpdateWorkspaceLimits> {
    if !(1..=100_000).contains(&starts) {
        return Err(Error::Invalid);
    }
    Ok(UpdateWorkspaceLimits {
        ceilings: UpdateLimits {
            max_runs_per_period: Some(Some(starts)),
            ..Default::default()
        },
        // This period is shared with the spending limit.
        period_seconds: None,
    })
}

#[derive(Deserialize, Serialize)]
struct Choice {
    workspace_id: WorkspaceId,
    member_id: MemberId,
    revision: Revision,
    previous: u32,
    starts: u32,
    seconds: u32,
}

pub(in crate::services::assistant_workspaces) async fn prepare(
    state: &AppState,
    chat: &ChatAuthority,
    args: &Value,
) -> Result<Value> {
    let ws: WorkspaceId =
        serde_json::from_value(args["workspace_id"].clone()).map_err(|_| Error::Invalid)?;
    let starts = serde_json::from_value(args["starts"].clone()).map_err(|_| Error::Invalid)?;
    update(starts)?;
    let source = delegated::source(&state.db, chat)
        .await?
        .ok_or(Error::Refused)?;
    let reader = delegated::Facts::open(state, chat, &source).await?;
    let place = reader
        .memberships()
        .iter()
        .find(|m| m.workspace_id == ws)
        .ok_or(Error::Refused)?;
    let facts = reader.select(place).await?;
    let info = facts.info();
    if !facts.can_manage || info.stopped.is_some() || info.state != Lifecycle::Active {
        return Err(Error::Refused);
    }
    let limits = &info.limits;
    let previous = limits
        .ceilings
        .max_runs_per_period
        .or(WorkspaceLimits::DEFAULTS.ceilings.max_runs_per_period)
        .ok_or(Error::Unavailable)?;
    let seconds = limits
        .period_seconds
        .or(WorkspaceLimits::DEFAULTS.period_seconds)
        .ok_or(Error::Unavailable)?;
    let choice = Choice {
        workspace_id: ws,
        member_id: place.member_id.clone(),
        revision: info.revision,
        previous,
        starts,
        seconds,
    };
    reader.finish().await?;
    SetupActor::Chat(chat).check(state, true).await?;
    if starts == previous {
        return Ok(json!({"status":"unchanged","starts":starts,"period_seconds":seconds}));
    }
    let mode = acks::effective_access_mode(&state.db, chat).await?;
    let mut result = intent::prepare(
        state,
        chat,
        &json!(choice),
        &deployment(state)?,
        mode,
        Kind::Settings,
    )
    .await?;
    result["previous"] = json!(previous);
    result["starts"] = json!(starts);
    result["period_seconds"] = json!(seconds);
    Ok(result)
}

async fn current(state: &AppState, person: Person, choice: &Choice) -> Result<Workspace> {
    let ws = &choice.workspace_id;
    let me = leave::membership(state, person, ws)
        .await?
        .ok_or(Error::Refused)?;
    if me.member_id != choice.member_id || !matches!(me.role, Some(Role::Admin | Role::Owner)) {
        return Err(Error::Refused);
    }
    let info: Workspace = parse(
        &call(state, "getWorkspace", Some(ws), None)?
            .send(state, person)
            .await?,
    )?;
    if &info.id != ws || info.state != Lifecycle::Active || info.stopped.is_some() {
        return Err(Error::Changed);
    }
    Ok(info)
}

fn counts(info: &Workspace) -> Result<(u32, u32)> {
    let limits = info.limits.as_ref().ok_or(Error::Unavailable)?;
    Ok((
        limits
            .max_runs_per_period
            .or(WorkspaceLimits::DEFAULTS.ceilings.max_runs_per_period)
            .ok_or(Error::Unavailable)?,
        limits
            .period_seconds
            .or(WorkspaceLimits::DEFAULTS.period_seconds)
            .ok_or(Error::Unavailable)?,
    ))
}

pub(super) async fn review(
    state: &AppState,
    person: Person,
    id: &str,
    key: Option<Uuid>,
) -> Result<Value> {
    let actor = SetupActor::Human(person);
    actor.check(state, true).await?;
    let intent = intent::open_for(state, person, id, Kind::Settings).await?;
    if intent.payload["deployment"] != deployment(state)? {
        return Err(Error::Changed);
    }
    let choice: Choice =
        serde_json::from_value(intent.payload["args"].clone()).map_err(|_| Error::Unavailable)?;
    let info = current(state, person, &choice).await?;
    if info.revision != choice.revision || counts(&info)? != (choice.previous, choice.seconds) {
        return Err(Error::Changed);
    }
    let Some(key) = key else {
        return Ok(
            json!({"workspace":info.id,"name":info.name,"conversation":intent.row.conversation_id,
            "button":intent.button,"previous":choice.previous,"starts":choice.starts,"seconds":choice.seconds}),
        );
    };
    let body = UpdateWorkspace {
        limits: Some(update(choice.starts)?),
        ..Default::default()
    };
    let mut req = call(state, "updateWorkspace", Some(&choice.workspace_id), None)?
        .at_revision(choice.revision)?;
    req.request = req
        .request
        .header("Idempotency-Key", key.to_string())
        .json(&body);
    intent.consume(state, person).await?;
    let applied = match req.send(state, person).await {
        Ok(bytes) => parse::<Workspace>(&bytes).ok(),
        Err(Error::Unavailable) => None,
        Err(e) => return Err(e),
    };
    let applied = match applied {
        Some(v) => v,
        None => current(state, person, &choice).await?,
    };
    if applied.id != choice.workspace_id
        || applied.revision <= choice.revision
        || counts(&applied)? != (choice.starts, choice.seconds)
    {
        return Err(Error::Changed);
    }
    Ok(json!({"ok":true}))
}
