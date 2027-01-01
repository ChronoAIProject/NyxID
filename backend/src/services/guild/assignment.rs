//! Only the service decides who may receive work. Read the decision for
//! the exact work item (or a new goal) as the assigning agent.
use crate::models::guild_share::Assignment;
use guild_client::{
    Client,
    contract::{
        ids::{AgentId, WorkspaceId},
        runtime::{Agent, AgentAccess, AgentQuery, AgentState, MayStart, StartFor, StartObstacle},
    },
};

pub(crate) fn remote(access: Assignment) -> AgentAccess {
    match access {
        Assignment::Owner => AgentAccess::Owner,
        Assignment::Department => AgentAccess::Department,
        Assignment::Workspace => AgentAccess::Workspace,
    }
}

#[derive(Clone, Copy)]
pub(super) enum Refusal {
    Stopped,
    Reviewer,
    Owner,
    Values,
    Workspace,
    Giver,
    Requester,
    Unavailable,
}

impl Refusal {
    pub fn message(self) -> &'static str {
        match self {
            Self::Stopped => "This agent is stopped.",
            Self::Owner => "This agent’s owner cannot work in this workspace.",
            Self::Values => "This agent returns text only. The work requires values.",
            Self::Reviewer => "This agent reviews the work and cannot also do it.",
            Self::Workspace => "This workspace is stopped or archived.",
            Self::Giver => "This agent does not accept work from the assigning agent.",
            Self::Requester => "This agent does not accept work for the original requester.",
            Self::Unavailable => "Assignment to this agent is unavailable.",
        }
    }
}

// Only the service knows whether an unfamiliar obstacle makes work wait.
pub(crate) fn allows_start(start: &MayStart) -> bool {
    start.allowed
        && !start
            .obstacles
            .iter()
            .any(|o| *o != StartObstacle::Unknown && o.refuses())
}

pub(crate) fn runs_commands(supports: &[String]) -> bool {
    supports.iter().any(|s| s == "commands")
}

pub(super) fn check(agent: &Agent) -> Result<(), Refusal> {
    if runs_commands(&agent.supports) {
        return Err(Refusal::Unavailable);
    }
    let Some(start) = &agent.may_start else {
        return Err(Refusal::Unavailable);
    };
    match agent.state {
        AgentState::Active | AgentState::Paused => {}
        AgentState::Archived => return Err(Refusal::Stopped),
        _ => return Err(Refusal::Unavailable),
    }
    if allows_start(start) {
        return Ok(());
    }
    Err(start
        .obstacles
        .iter()
        .find_map(|o| {
            Some(match o {
                StartObstacle::Giver => Refusal::Giver,
                StartObstacle::Originator => Refusal::Requester,
                StartObstacle::Archived => Refusal::Stopped,
                StartObstacle::Owner => Refusal::Owner,
                StartObstacle::Values => Refusal::Values,
                StartObstacle::Reviewer => Refusal::Reviewer,
                StartObstacle::Workspace => Refusal::Workspace,
                _ => return None,
            })
        })
        .unwrap_or(Refusal::Unavailable))
}

pub(super) fn paused(agent: &Agent) -> bool {
    !agent.enabled
        || agent.state == AgentState::Paused
        || agent
            .may_start
            .as_ref()
            .is_some_and(|s| s.obstacles.contains(&StartObstacle::Paused))
}

pub(super) fn connected(agent: &Agent) -> bool {
    agent
        .may_start
        .as_ref()
        .is_some_and(|s| !s.obstacles.contains(&StartObstacle::Disconnected))
}

pub(super) const OFFLINE: &str = "The agent's computer is offline. Unclaimed work may be reassigned after about an hour by default. The department lead or coordinator chooses another agent. If neither can, the person who started the work decides.";

pub(super) fn wait(agent: &Agent) -> Option<&'static str> {
    let s = agent.may_start.as_ref()?;
    if check(agent).is_err() {
        return None;
    }
    if s.obstacles.contains(&StartObstacle::Paused) {
        Some("This agent is paused. Unclaimed work may be reassigned or need a person to decide.")
    } else if s.obstacles.contains(&StartObstacle::Offline) {
        Some(OFFLINE)
    } else if !connected(agent) {
        Some(
            "This agent needs a workspace connection. Unclaimed work may be reassigned or need a person to decide.",
        )
    } else if !s.obstacles.is_empty() {
        Some("This agent can take the work, but it may have to wait.")
    } else {
        None
    }
}

// The assignment still decides. Older services can return a normal
// agent without a decision, which is inconclusive even for its owner.
pub(super) async fn target(
    client: &Client,
    workspace: &WorkspaceId,
    work: StartFor,
    id: &AgentId,
) -> Result<Option<Agent>, guild_client::Error> {
    let query = AgentQuery {
        may_start_for: Some(work),
        ..Default::default()
    };
    let agent = client.get_agent(workspace, id, &query).await?;
    Ok((agent.id == *id && agent.may_start.is_some()).then_some(agent))
}

pub(super) async fn agents<E>(
    client: &Client,
    workspace: &WorkspaceId,
    work: StartFor,
    error: impl Fn(guild_client::Error) -> E,
    partial: impl Fn() -> E,
) -> Result<Vec<Agent>, E> {
    // A personal agent acts for its owner on new roots. As on createWorkItem,
    // no originator_subject can be supplied by the model.
    let mut agents = Vec::new();
    let mut query = AgentQuery {
        limit: Some(200),
        may_start_for: Some(work),
        ..Default::default()
    };
    for _ in 0..16 {
        let result = client
            .list_agents(workspace, &query)
            .await
            .map_err(&error)?;
        if result.items.iter().any(|a| a.may_start.is_none()) {
            return Err(partial());
        }
        agents.extend(result.items);
        query.cursor = result.next_cursor;
        if query.cursor.is_none() {
            return Ok(agents);
        }
    }
    Err(partial())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn service_alone_decides_including_department_and_waiting_assignments() {
        let now = chrono::Utc::now();
        let mut agent: Agent = serde_json::from_value(json!({
            "id":format!("agt_{:026}",1),"revision":1,"runtime_id":format!("rtm_{:026}",1),
            "external_id":"agent","owner":{"type":"member","id":format!("mem_{:026}",1)},"access":"department",
            "name":"Worker","description":"","enabled":false,"state":"paused","active_runs":0,
            "max_concurrent_runs":1,"capabilities":[],"skills":[],"created_at":now,"updated_at":now
        })).unwrap();
        assert!(check(&agent).is_err());
        for (allowed, obstacle) in [
            (true, "paused"),
            (true, "disconnected"),
            (true, "offline"),
            (false, "takes_no_work"),
            (false, "not_listening"),
            (false, "owner"),
            (false, "values"),
            (false, "reviewer"),
            (false, "workspace"),
            (false, "originator"),
            (false, "giver"),
            (false, "archived"),
            (true, "future"),
            (false, "future"),
        ] {
            agent.may_start = Some(
                serde_json::from_value(json!({"allowed":allowed,"obstacles":[obstacle]})).unwrap(),
            );
            assert_eq!(check(&agent).is_ok(), allowed);
            assert_eq!(wait(&agent).is_some(), allowed);
            assert_eq!(
                wait(&agent).is_some_and(|s| s.contains("offline")),
                obstacle == "offline"
            );
            assert_eq!(connected(&agent), obstacle != "disconnected");
        }
        agent.may_start.as_mut().unwrap().allowed = true;
        agent.supports.push("commands".into());
        assert!(matches!(check(&agent), Err(Refusal::Unavailable)));
        agent.supports.clear();
        agent.state = AgentState::Unknown;
        assert!(matches!(check(&agent), Err(Refusal::Unavailable)));
        agent.state = AgentState::Archived;
        assert!(matches!(check(&agent), Err(Refusal::Stopped)));
    }
}
