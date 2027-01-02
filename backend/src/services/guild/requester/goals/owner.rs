//! Personal workspace status. A membership selection cannot start work.
//! Preserve the existing route comparison for a current, shared agent.
use super::*;
use crate::services::{assistant_workspaces::operations, guild::owners::Names};
use guild_client::contract::inbox::Membership;

fn key(c: &ChatAuthority, m: &Membership) -> String {
    digest(
        &json!([
            "workspace_member",
            chat_of(c),
            m.workspace_id,
            m.workspace_name,
            m.member_id,
            m.role
        ])
        .to_string(),
    )
}

pub(super) fn choices(
    c: &ChatAuthority,
    places: delegated::Choices<'_>,
    mut shares: Vec<(&Share, Value)>,
) -> Vec<Value> {
    let places = places.rows;
    let listed: Vec<_> = places.iter().map(|(m, _)| &m.workspace_id).collect();
    let mut rows: Vec<_> = places
        .into_iter()
        .map(|(m, state)| {
            let current = shares.iter().position(|(share, row)| {
                share.workspace_id == m.workspace_id.as_str()
                    && share.member_id == m.member_id.as_str()
                    && row["name"] == facts::text(&m.workspace_name, 64)
                    && m.role != guild_client::contract::org::Role::Viewer
            });
            let mut result = if let Some(i) = current {
                let mut row = shares.swap_remove(i).1;
                row["visibility"] = json!("workspace");
                row
            } else {
                json!({"workspace":key(c,m),"name":facts::text(&m.workspace_name,100),
                "visibility":"workspace","creation_granted":false,"can_start_goal":false})
            };
            result["state"] = json!(state);
            result
        })
        .collect();
    // Where a coordinator only works, it keeps the row of an ordinary agent.
    if !c.is_orchestrator() {
        rows.extend(
            shares
                .into_iter()
                .filter(|(share, _)| listed.iter().all(|w| w.as_str() != share.workspace_id))
                .map(|(_, row)| row),
        );
    }
    rows
}

pub(super) fn failed() -> AppError {
    AppError::ValidationError("I could not verify the workspace report. Tell the person the read failed. Do not infer that nothing is running or try a different workspace.".into())
}

pub(super) async fn read(
    state: &AppState,
    c: &ChatAuthority,
    s: &Scope,
    name: &str,
    args: &Value,
    binding: &str,
) -> AppResult<Value> {
    let reader = match Box::pin(delegated::Facts::report(state, c, binding)).await {
        Ok(reader) => reader,
        // The local hint can be older than the appointment. The agent still
        // has its own list.
        Err(operations::Error::Missing)
            if name == LIST && !c.is_orchestrator() && s.schedule.is_none() =>
        {
            return Box::pin(workspaces(state, c, s, None, args)).await;
        }
        Err(_) => return Err(failed()),
    };
    let data = if name == LIST {
        Box::pin(workspaces(state, c, s, Some(&reader), args)).await?
    } else {
        let selection = args["workspace"].as_str().ok_or_else(unavailable)?;
        let shared = s
            .shares
            .iter()
            .find(|share| selection.starts_with(&selector(chat_of(c), share)));
        let m = reader
            .memberships()
            .iter()
            .find(|m| match shared {
                Some(share) => {
                    m.workspace_id.as_str() == share.workspace_id
                        && m.member_id.as_str() == share.member_id
                }
                None => key(c, m) == selection,
            })
            .ok_or_else(unavailable)?;
        let ws = reader.select(m).await.map_err(|_| failed())?;
        if let Some(share) = shared
            && selection != route(selector(chat_of(c), share), ws.info())
        {
            return Err(unavailable());
        }
        let mut names = Names::default();
        if let Ok(labels) = ws.labels().await {
            for (member, label) in labels {
                names.add(member.as_str(), &label)
            }
        }
        names
            .organization(&state.db, &c.user_id, &ws.info().owner)
            .await;
        Box::pin(facts::read(
            state,
            c,
            &s.thread,
            facts::View::Member(&ws, &names),
            name,
            args,
        ))
        .await
        .map_err(|error| match error {
            AppError::ValidationError(ref reason)
                if reason == facts::DEPARTMENT_CHANGED || reason == facts::OPEN_WORK_CHANGED =>
            {
                error
            }
            _ => failed(),
        })?
    };
    Box::pin(reader.finish()).await.map_err(|_| failed())?;
    Ok(data)
}
