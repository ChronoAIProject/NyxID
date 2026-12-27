//! A switch only releases the hold named by the current agent revision.
//! In particular, the next hold may still keep the agent off.
use super::*;
use guild_client::contract::{common::OffReason, runtime::UpdateAgent};

fn may_switch(agent: &Agent, member: &Membership, pays: bool) -> bool {
    let admin = matches!(member.role, Some(Role::Admin | Role::Owner));
    let own = (member.role == Some(Role::Member) || admin)
        && matches!(&agent.owner, AgentOwner::Member(id) if id == &member.member_id);
    let shared = agent.owner == AgentOwner::Workspace;
    if agent.state == AgentState::Unknown {
        return false;
    }
    match (
        agent.enabled,
        agent.switched_off.as_ref().map(|off| off.reason),
    ) {
        (true, None) => (own || admin) && agent.state != AgentState::Archived,
        (false, Some(OffReason::NewOwner)) => admin && shared && pays,
        (false, Some(OffReason::Admin)) => admin,
        (false, Some(OffReason::Owner)) => own || (shared && admin),
        // Legacy agents have no reason. An unfamiliar reason grants no rights.
        (false, None) => own || admin,
        _ => false,
    }
}

pub(super) async fn change(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    id: AgentId,
    revision: Revision,
    enabled: bool,
    key: Uuid,
) -> Result<Value> {
    let member = leave::membership(state, person, ws)
        .await?
        .ok_or(Error::Refused)?;
    let agent: Agent = parse(
        &call(state, "getAgent", Some(ws), Some(Resource::Agent(&id)))?
            .send(state, person)
            .await?,
    )?;
    if agent.id != id || agent.revision != Some(revision) || agent.enabled == enabled {
        return Err(Error::Changed);
    }
    let pays = if matches!(
        agent.switched_off.as_ref().map(|off| off.reason),
        Some(OffReason::NewOwner)
    ) {
        let workspace: Workspace = parse(
            &call(state, "getWorkspace", Some(ws), None)?
                .send(state, person)
                .await?,
        )?;
        workspace.id == *ws && workspace.owner == Owner::Person(person.user.to_string())
    } else {
        false
    };
    if !may_switch(&agent, &member, pays) {
        return Err(Error::Refused);
    }
    let mut request =
        call(state, "updateAgent", Some(ws), Some(Resource::Agent(&id)))?.at_revision(revision)?;
    request.request = request
        .request
        .header("Idempotency-Key", key.to_string())
        .json(&UpdateAgent { enabled });
    let result: Agent = parse(&request.send(state, person).await?)?;
    if result.id != id {
        return Err(Error::Unavailable);
    }
    value(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_caller_named_by_the_switch_can_release_it() {
        let mut agent: Agent = serde_json::from_value(json!({
            "id":"agt_00000000000000000000000001", "name":"Editor",
            "owner":{"type":"member","id":"mem_00000000000000000000000001"},
            "state":"active","enabled":true,"access":"owner",
            "runtime_id":"rtm_00000000000000000000000001","revision":1
        }))
        .unwrap();
        let mut me: Membership = serde_json::from_value(json!({
            "workspace_id":crate::services::assistant_workspaces::tests::WS,
            "role":"member","member_id":"mem_00000000000000000000000001"
        }))
        .unwrap();
        let mut other = Membership {
            workspace_id: me.workspace_id.clone(),
            member_id: "mem_00000000000000000000000002"
                .to_owned()
                .try_into()
                .unwrap(),
            role: Some(Role::Admin),
        };
        assert!(may_switch(&agent, &me, false));
        assert!(may_switch(&agent, &other, false));
        agent.enabled = false;
        agent.switched_off = Some(Switch {
            reason: OffReason::Owner,
        });
        assert!(may_switch(&agent, &me, false));
        assert!(!may_switch(&agent, &other, true));
        me.role = Some(Role::Viewer);
        assert!(!may_switch(&agent, &me, false));
        me.role = Some(Role::Member);
        agent.switched_off = Some(Switch {
            reason: OffReason::Admin,
        });
        assert!(!may_switch(&agent, &me, false));
        assert!(may_switch(&agent, &other, false));
        agent.owner = AgentOwner::Workspace;
        agent.state = AgentState::Archived;
        agent.switched_off = Some(Switch {
            reason: OffReason::NewOwner,
        });
        other.role = Some(Role::Owner);
        assert!(!may_switch(&agent, &other, false));
        assert!(may_switch(&agent, &other, true));
        for reason in [OffReason::OriginatorGone, OffReason::Unknown] {
            agent.switched_off = Some(Switch { reason });
            assert!(!may_switch(&agent, &other, true));
        }
    }
}
