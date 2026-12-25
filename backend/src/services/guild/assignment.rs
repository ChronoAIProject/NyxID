//! One display and preflight rule for work, routing and questions.
//! The service checks both identities again when it accepts a write.
use crate::models::guild_share::Assignment;
use guild_client::{
    Client,
    contract::{
        common::{PageQuery, Party},
        ids::{AgentId, MemberId, WorkspaceId},
        org::{Department, Lifecycle, Member, Role},
        runtime::{Agent, AgentAccess, AgentOwner, AgentState},
    },
};
use std::collections::{HashMap, HashSet};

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
    Giver,
    Requester,
    Unavailable,
}

impl Refusal {
    pub fn message(self) -> &'static str {
        match self {
            Self::Stopped => "This agent is stopped.",
            Self::Giver => "This agent does not accept work from the assigning agent.",
            Self::Requester => "This agent does not accept work for the original requester.",
            Self::Unavailable => "Assignment to this agent is unavailable.",
        }
    }
}

pub(super) struct Eligibility {
    pub departments: Vec<Department>,
    connected: HashSet<AgentId>,
    members: HashMap<MemberId, Role>,
    pub coordinator: Option<AgentId>,
}

fn page() -> PageQuery {
    PageQuery {
        limit: Some(200),
        cursor: None,
    }
}

impl Eligibility {
    pub async fn load<E>(
        client: &Client,
        runtime: &Client,
        workspace: &WorkspaceId,
        error: impl Fn(guild_client::Error) -> E,
        partial: impl Fn() -> E,
    ) -> Result<Self, E> {
        // Never infer that a lead is alone from a partial roster.
        let mut query = page();
        let mut connected = HashSet::new();
        let mut coordinator = None;
        for _ in 0..16 {
            let team = client.get_team(workspace, &query).await.map_err(&error)?;
            coordinator = team.coordinator;
            connected.extend(
                team.agents
                    .into_iter()
                    .filter(|v| v.enabled && v.connected && v.state == AgentState::Active)
                    .map(|v| v.id),
            );
            query.cursor = team.next_cursor;
            if query.cursor.is_none() {
                break;
            }
        }
        if query.cursor.is_some() {
            return Err(partial());
        }
        macro_rules! pages {
            ($client:expr, $list:ident) => {{
                let mut query = page();
                let mut rows = Vec::new();
                for _ in 0..16 {
                    let response = $client.$list(workspace, &query).await.map_err(&error)?;
                    rows.extend(response.items);
                    query.cursor = response.next_cursor;
                    if query.cursor.is_none() {
                        break;
                    }
                }
                if query.cursor.is_some() {
                    return Err(partial());
                }
                rows
            }};
        }
        let mut departments: Vec<Department> = pages!(client, list_departments);
        departments.retain(|d| d.state == Lifecycle::Active);
        let members: Vec<Member> = pages!(runtime, list_members);
        let members = members
            .into_iter()
            .filter(|m| m.active)
            .map(|m| (m.id, m.role))
            .collect();

        Ok(Self {
            departments,
            connected,
            members,
            coordinator,
        })
    }

    pub async fn agents<E>(
        client: &Client,
        workspace: &WorkspaceId,
        error: impl Fn(guild_client::Error) -> E,
        partial: impl Fn() -> E,
    ) -> Result<Vec<Agent>, E> {
        let mut agents = Vec::new();
        let mut query = page();
        for _ in 0..16 {
            let result = client
                .list_agents(workspace, &query)
                .await
                .map_err(&error)?;
            agents.extend(result.items);
            query.cursor = result.next_cursor;
            if query.cursor.is_none() {
                return Ok(agents);
            }
        }
        Err(partial())
    }

    fn permits(&self, agent: &Agent, id: &MemberId) -> bool {
        let Some(role) = self.members.get(id) else {
            return false;
        };
        let owner = match &agent.owner {
            AgentOwner::Member(m) => m == id,
            AgentOwner::Workspace => *role >= Role::Admin,
        };
        match agent.access {
            AgentAccess::Workspace => true,
            AgentAccess::Owner => owner,
            AgentAccess::Department => {
                owner
                    || self.departments.iter().any(|d| {
                        d.members.contains(&Party::Agent(agent.id.clone()))
                            && d.members.contains(&Party::Member(id.clone()))
                    })
            }
            AgentAccess::Unknown => false,
        }
    }

    pub fn connected(&self, id: &AgentId) -> bool {
        self.connected.contains(id)
    }

    pub fn check(
        &self,
        agent: &Agent,
        giver: &AgentOwner,
        originator: &MemberId,
    ) -> Result<(), Refusal> {
        if !agent.enabled || agent.state != AgentState::Active {
            return Err(Refusal::Stopped);
        }
        let allowed = match giver {
            AgentOwner::Member(id) => self.permits(agent, id),
            AgentOwner::Workspace => {
                agent.access != AgentAccess::Unknown
                    && (agent.access == AgentAccess::Workspace
                        || agent.owner == AgentOwner::Workspace)
            }
        };
        if !allowed {
            return Err(Refusal::Giver);
        }
        if !self.permits(agent, originator) {
            return Err(Refusal::Requester);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn both_people_must_qualify_even_for_a_local_worker_or_a_different_runtime() {
        let member = |n: u32| MemberId::try_from(format!("mem_{n:026}")).unwrap();
        let now = chrono::Utc::now();
        let mut agent: Agent = serde_json::from_value(json!({
            "id":format!("agt_{:026}",1),"revision":1,"runtime_id":format!("rtm_{:026}",1),
            "external_id":"agent","owner":{"type":"member","id":member(1)},"access":"owner",
            "name":"Worker","description":"","enabled":true,"state":"active","active_runs":0,
            "max_concurrent_runs":1,"capabilities":[],"skills":[],"created_at":now,"updated_at":now
        }))
        .unwrap();
        let owner = AgentOwner::Member(member(1));
        let other = AgentOwner::Member(member(2));
        let org = AgentOwner::Workspace;
        let mut policy = Eligibility {
            departments: vec![],
            connected: HashSet::from([agent.id.clone()]),
            members: HashMap::from([(member(1), Role::Member), (member(2), Role::Admin)]),
            coordinator: None,
        };
        assert!(policy.check(&agent, &owner, &member(1)).is_ok());
        assert!(policy.check(&agent, &other, &member(1)).is_err());
        assert!(policy.check(&agent, &owner, &member(2)).is_err());
        assert!(policy.check(&agent, &org, &member(1)).is_err());
        agent.owner = org.clone();
        assert!(policy.check(&agent, &other, &member(2)).is_ok());
        assert!(policy.check(&agent, &org, &member(1)).is_err());
        agent.access = AgentAccess::Workspace;
        assert!(policy.check(&agent, &other, &member(1)).is_ok());
        assert!(policy.check(&agent, &other, &member(3)).is_err());
        agent.enabled = false;
        assert!(policy.check(&agent, &other, &member(1)).is_err());
        agent.enabled = true;
        policy.connected.clear();
        assert!(!policy.connected(&agent.id));
        assert!(policy.check(&agent, &other, &member(1)).is_ok());
    }
}
