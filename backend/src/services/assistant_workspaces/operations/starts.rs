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
        || max_depth.is_some_and(|n| !(1..=schema::MAX_DEPTH).contains(&n))
        || max_children.is_some_and(|n| !(1..=schema::MAX_CHILDREN).contains(&n))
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
    change: Review,
}

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq)]
struct SplitLimits {
    max_depth: u32,
    max_children: u32,
}

impl SplitLimits {
    fn effective(depth: Option<u32>, children: Option<u32>) -> Result<Self> {
        let defaults = WorkspaceLimits::DEFAULTS.ceilings;
        Ok(Self {
            max_depth: depth.or(defaults.max_depth).ok_or(Error::Unavailable)?,
            max_children: children
                .or(defaults.max_children)
                .ok_or(Error::Unavailable)?,
        })
    }
}

pub(super) fn agent_limits() -> Value {
    json!({
        "max_depth": crate::services::guild::MAX_DEPTH,
        "max_children": crate::services::guild::CHILDREN_PER_PARENT,
    })
}

// Nest both older formats so an older server or page cannot apply just
// the starts or spending from a review that also changes a split limit.
#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum Review {
    Split {
        split_before: SplitLimits,
        split_after: SplitLimits,
        usage: Change,
    },
    Usage(Change),
}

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

impl Review {
    fn patch(&self) -> Result<Option<UpdateWorkspaceLimits>> {
        let (usage, depth, children) = match self {
            Self::Split {
                split_before: before,
                split_after: after,
                usage,
            } => (
                usage,
                (before.max_depth != after.max_depth).then_some(after.max_depth),
                (before.max_children != after.max_children).then_some(after.max_children),
            ),
            Self::Usage(usage) => (usage, None, None),
        };
        let (starts, spend) = match usage {
            Change::Starts { previous, starts } => {
                ((previous != starts).then_some(*starts), Spend::default())
            }
            Change::Spending { before, after } => {
                let changed = |a: Credits, b: Credits| if a == b { Credits::default() } else { b };
                (
                    (before.starts != after.starts).then_some(after.starts),
                    Spend {
                        goal: changed(before.spend.goal, after.spend.goal),
                        period: changed(before.spend.period, after.spend.period),
                    },
                )
            }
        };
        update(starts, spend, depth, children)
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
        let usage = match self {
            Self::Split {
                split_before,
                split_after,
                usage,
            } => {
                let expected = if applied { split_after } else { split_before };
                if SplitLimits::effective(limits.max_depth, limits.max_children)? != *expected {
                    return Err(Error::Changed);
                }
                usage
            }
            Self::Usage(usage) => usage,
        };
        let wanted = match usage {
            Change::Starts { previous, starts } => {
                if applied {
                    *starts
                } else {
                    *previous
                }
            }
            Change::Spending { before, after } => {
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
    let number = |field: &str| {
        args.get(field)
            .map(|v| serde_json::from_value::<u32>(v.clone()).map_err(|_| Error::Invalid))
            .transpose()
    };
    let depth = number("max_depth")?;
    let children = number("max_children")?;
    let read =
        requested.is_none() && spend == Spend::default() && depth.is_none() && children.is_none();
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
    let split_before =
        SplitLimits::effective(limits.ceilings.max_depth, limits.ceilings.max_children)?;
    let split_after = SplitLimits {
        max_depth: depth.unwrap_or(split_before.max_depth),
        max_children: children.unwrap_or(split_before.max_children),
    };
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
    if starts == previous && next == old && split_after == split_before {
        let mut current = json!({"status":if read {"current"} else {"unchanged"},
        "max_depth":split_before.max_depth,"max_children":split_before.max_children,"agent_limits":agent_limits(),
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
    let usage = if old == next {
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
    let change = if split_after == split_before {
        Review::Usage(usage)
    } else {
        Review::Split {
            split_before,
            split_after,
            usage,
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
    let Value::Object(fields) = value(&choice.change)? else {
        return Err(Error::Unavailable);
    };
    result
        .as_object_mut()
        .ok_or(Error::Unavailable)?
        .extend(fields);
    if split_after != split_before {
        result["agent_limits"] = agent_limits();
    }
    if old != next {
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
        if matches!(choice.change, Review::Split { .. }) {
            view["agent_limits"] = agent_limits();
        }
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
    fn split_reviews_cannot_be_parsed_as_starts_or_spending_alone() {
        for usage in [
            json!({"previous":30,"starts":30}),
            json!({"before":{"starts":30,"spend":{"goal":"10","period":"20"}},
                "after":{"starts":35,"spend":{"goal":"12","period":"20"}}}),
        ] {
            let choice: Choice = serde_json::from_value(json!({
                "workspace_id":crate::services::assistant_workspaces::tests::WS,
                "member_id":"mem_00000000000000000000000001","revision":7,"seconds":86400,
                "split_before":{"max_depth":11,"max_children":20},
                "split_after":{"max_depth":11,"max_children":40},"usage":usage
            }))
            .unwrap();
            let sealed = json!(choice);
            assert!(serde_json::from_value::<Change>(sealed["usage"].clone()).is_ok());
            assert!(serde_json::from_value::<Change>(sealed).is_err());
            let patch = json!(choice.change.patch().unwrap());
            assert_eq!(patch["max_children"], 40);
            assert!(patch.get("max_depth").is_none());
            assert_eq!(
                patch.get("max_runs_per_period").is_some(),
                usage.get("after").is_some()
            );
        }
    }

    #[test]
    fn spending_only_keeps_existing_starts_and_the_rolling_window() {
        let before = Settings {
            starts: 300_000,
            spend: Spend::effective(None, None),
        };
        let mut after = before;
        after.spend.goal = Credits(Some(1));
        let patch = Review::Usage(Change::Spending { before, after })
            .patch()
            .unwrap();
        assert_eq!(json!(patch), json!({"max_spend_micros_per_root":1}));
        assert_eq!(maximum(10, 3600), 10);
        assert_eq!(maximum(11, 129600), 16);
        let highest = guild_client::contract::common::HIGHEST;
        assert_eq!(maximum(highest, u32::MAX), highest);
    }
}
