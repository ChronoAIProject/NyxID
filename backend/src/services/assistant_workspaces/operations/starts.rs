//! A chat can prepare a change. Only the signed-in member sends the PATCH.
use super::*;
use crate::services::{
    assistant_acknowledgement_service::{self as acks, ChatAuthority},
    assistant_continuation::canonical_digest,
    assistant_workspaces::setup::{
        Actor as SetupActor,
        intent::{self, Kind},
        schema,
    },
};

pub(super) fn deployment(state: &AppState) -> Result<String> {
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    Ok(canonical_digest(&json!([config.base, config.client_id])))
}

pub(super) fn update(
    starts: Option<u32>,
    spend: Spend,
    max_depth: Option<u32>,
    max_children: Option<u32>,
) -> Result<Option<UpdateWorkspaceLimits>> {
    if starts.is_some_and(|n| !schema::valid_starts(n))
        || max_depth.is_some_and(|n| !(1..=10).contains(&n))
        || max_children.is_some_and(|n| !(1..=100).contains(&n))
    {
        return Err(Error::Invalid);
    }
    if starts.is_none()
        && spend == Spend::default()
        && max_depth.is_none()
        && max_children.is_none()
    {
        return Ok(None);
    }
    Ok(Some(UpdateWorkspaceLimits {
        ceilings: UpdateLimits {
            max_depth: max_depth.map(Some),
            max_children: max_children.map(Some),
            max_runs_per_period: starts.map(Some),
            max_spend_micros_per_root: spend.goal.0.map(Some),
            max_spend_micros_per_period: spend.period.0.map(Some),
            ..Default::default()
        },
        period_seconds: None,
    }))
}

#[derive(Deserialize, Serialize)]
struct Choice {
    workspace_id: WorkspaceId,
    member_id: MemberId,
    revision: Revision,
    seconds: u32,
    #[serde(flatten)]
    change: Change,
}

// Keep old start-only intents readable. A mixed review has no top-level
// starts, so neither an old worker nor an old page can apply a partial review.
#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum Change {
    Starts { previous: u32, starts: u32 },
    Spending { before: Settings, after: Settings },
}

#[derive(Deserialize, Serialize, Clone, Copy)]
struct Settings {
    starts: u32,
    spend: Spend,
}

impl Change {
    fn patch(&self) -> Result<Option<UpdateWorkspaceLimits>> {
        match self {
            Self::Starts { starts, .. } => update(Some(*starts), Spend::default(), None, None),
            Self::Spending { before, after } => {
                let changed = |a: Credits, b: Credits| if a == b { Credits::default() } else { b };
                update(
                    (before.starts != after.starts).then_some(after.starts),
                    Spend {
                        goal: changed(before.spend.goal, after.spend.goal),
                        period: changed(before.spend.period, after.spend.period),
                    },
                    None,
                    None,
                )
            }
        }
    }

    fn check(&self, info: &Workspace, seconds: u32, applied: bool) -> Result<()> {
        let limits = info.limits.as_ref().ok_or(Error::Unavailable)?;
        if limits
            .period_seconds
            .or(WorkspaceLimits::DEFAULTS.period_seconds)
            != Some(seconds)
        {
            return Err(Error::Changed);
        }
        let wanted = match self {
            Self::Starts { previous, starts } => {
                if applied {
                    *starts
                } else {
                    *previous
                }
            }
            Self::Spending { before, after } => {
                let settings = if applied { after } else { before };
                if info.spend_unit.as_deref() != Some("credit")
                    || settings.spend != Spend::effective(limits.goal, limits.period)
                {
                    return Err(Error::Changed);
                }
                settings.starts
            }
        };
        if limits
            .max_runs_per_period
            .or(WorkspaceLimits::DEFAULTS.ceilings.max_runs_per_period)
            != Some(wanted)
        {
            return Err(Error::Changed);
        }
        Ok(())
    }
}

fn maximum(daily: u64, seconds: u32) -> u64 {
    let scaled = u128::from(daily) * u128::from(seconds.max(86400)) / 86400;
    scaled.min(u128::from(guild_client::contract::common::HIGHEST)) as u64
}

pub(in crate::services::assistant_workspaces) async fn prepare(
    state: &AppState,
    chat: &ChatAuthority,
    args: &Value,
) -> Result<Value> {
    let ws: WorkspaceId =
        serde_json::from_value(args["workspace_id"].clone()).map_err(|_| Error::Invalid)?;
    let requested = args
        .get("starts")
        .map(|v| schema::starts(v).ok_or(Error::Invalid))
        .transpose()?;
    let spend = Spend::requested(args)?;
    let read = requested.is_none() && spend == Spend::default();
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
    if !read && (!facts.can_manage || info.stopped.is_some() || info.state != Lifecycle::Active) {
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
    let credit = info.spend_unit == "credit";
    if !credit && spend != Spend::default() {
        return Err(Error::Invalid);
    }
    let old = Spend::effective(
        limits.ceilings.max_spend_micros_per_root,
        limits.ceilings.max_spend_micros_per_period,
    );
    let next = spend.or(old);
    let starts = requested.unwrap_or(previous);
    let daily = if read || next.period != old.period {
        facts
            .period(&guild_client::contract::org::PeriodUseQuery {
                department_id: None,
            })
            .await
            .ok()
            .and_then(|p| {
                p.limits.into_iter().find(|m| {
                    m.department_id.is_none()
                        && m.reason == guild_client::contract::ask::StopReason::SpendPerDay
                })
            })
            .map(|m| m.limit)
    } else {
        None
    };
    let cap = daily.map(|n| maximum(n, seconds));
    if starts == previous && next == old {
        let mut current = json!({"status":if read {"current"} else {"unchanged"},
        "starts":previous,"period_seconds":seconds,"spend_unit":info.spend_unit,
        "can_change":facts.can_manage && info.stopped.is_none() && info.state==Lifecycle::Active});
        if credit {
            current["goal_credits"] = json!(old.goal);
            current["period_credits"] = json!(old.period);
            current["deployment_daily_credits"] = json!(daily.map(super::super::spending::credits));
            current["maximum_period_credits"] = json!(cap.map(super::super::spending::credits));
        } else {
            current["spend_micros"] = old.amounts();
        }
        reader.finish().await?;
        SetupActor::Chat(chat).check(state, true).await?;
        return Ok(current);
    }
    let change = if old == next {
        Change::Starts { previous, starts }
    } else {
        Change::Spending {
            before: Settings {
                starts: previous,
                spend: old,
            },
            after: Settings {
                starts,
                spend: next,
            },
        }
    };
    let choice = Choice {
        workspace_id: ws,
        member_id: place.member_id.clone(),
        revision: info.revision,
        seconds,
        change,
    };
    reader.finish().await?;
    SetupActor::Chat(chat).check(state, true).await?;
    if next.period != old.period && next.period.0.zip(cap).is_some_and(|(n, max)| n > max) {
        return Err(Error::SpendCeiling(cap));
    }
    if next != old {
        crate::services::security_readiness_service::require_serving(
            &state.db,
            super::super::setup::SPEND_READY,
        )
        .await?;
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
    if old == next {
        result["previous"] = json!(previous);
        result["starts"] = json!(starts);
    } else {
        let mut review = json!(choice.change);
        result["before"] = review["before"].take();
        result["after"] = review["after"].take();
        result["spend_unit"] = json!("credit");
    }
    result["period_seconds"] = json!(seconds);
    Ok(result)
}

pub(super) async fn current(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    member: Option<&MemberId>,
) -> Result<Workspace> {
    let me = leave::membership(state, person, ws)
        .await?
        .ok_or(Error::Refused)?;
    if member.is_some_and(|id| id != &me.member_id)
        || !matches!(me.role, Some(Role::Admin | Role::Owner))
    {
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
    let info = current(state, person, &choice.workspace_id, Some(&choice.member_id)).await?;
    if info.revision != choice.revision {
        return Err(Error::Changed);
    }
    choice.change.check(&info, choice.seconds, false)?;
    let Some(key) = key else {
        let mut view = json!(choice.change);
        view["workspace"] = json!(info.id);
        view["name"] = json!(info.name);
        view["conversation"] = json!(intent.row.conversation_id);
        view["button"] = json!(intent.button);
        view["seconds"] = json!(choice.seconds);
        return Ok(view);
    };
    let body = UpdateWorkspace {
        limits: choice.change.patch()?,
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
        None => current(state, person, &choice.workspace_id, Some(&choice.member_id)).await?,
    };
    if applied.id != choice.workspace_id || applied.revision <= choice.revision {
        return Err(Error::Changed);
    }
    choice.change.check(&applied, choice.seconds, true)?;
    Ok(json!({"ok":true}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spending_only_keeps_existing_starts_and_the_rolling_window() {
        let before = Settings {
            starts: 300_000,
            spend: Spend::effective(None, None),
        };
        let mut after = before;
        after.spend.goal = Credits(Some(1));
        let patch = Change::Spending { before, after }.patch().unwrap();
        assert_eq!(json!(patch), json!({"max_spend_micros_per_root":1}));
        assert_eq!(maximum(10, 3600), 10);
        assert_eq!(maximum(11, 129600), 16);
        let highest = guild_client::contract::common::HIGHEST;
        assert_eq!(maximum(highest, u32::MAX), highest);
    }
}
