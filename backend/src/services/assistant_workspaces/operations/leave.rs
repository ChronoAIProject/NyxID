//! A leave has exactly one possible subject, the signed-in person.
//! Never retry a DELETE on an uncertain outcome. Read membership instead.
use super::roles::{Roster, Successor};
use super::*;
use guild_client::contract::org::RemoveMember;

#[derive(Serialize)]
pub(super) struct Preview {
    workspace: WorkspaceId,
    pub(super) name: String,
    pub(super) review: String,
    pub(super) last_owner: bool,
    organization: bool,
    pub(super) owners: Vec<Successor>,
    pub(super) candidates: Vec<Successor>,
    pub(super) alone: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) archive: bool,
}

pub(super) async fn membership(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
) -> Result<Option<Membership>> {
    membership_with(state, person, ws, person.bearer(state).await?).await
}

pub(super) async fn membership_with(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    bearer: header::HeaderValue,
) -> Result<Option<Membership>> {
    let me: Me = parse(&call(state, "getMe", None, None)?.send_with(bearer).await?)?;
    if !me.person_present || me.subject != person.user.to_string() {
        return Err(Error::Refused);
    }
    let member = me.memberships.into_iter().find(|m| &m.workspace_id == ws);
    if member.is_none() && me.partial {
        return Err(Error::Unavailable);
    }
    Ok(member)
}

pub(super) fn preview(roster: &Roster, person: Person, proposal: Option<&str>) -> Result<Preview> {
    let me = roster.member(&roster.me)?;
    let workspace = &roster.workspace;
    let mut owners: Vec<_> = roster
        .entries
        .iter()
        .filter(|m| m.id != me.id && m.role == Role::Owner)
        .map(|m| m.successor())
        .collect();
    let last_owner = me.role == Role::Owner && owners.is_empty();
    if !roster.owns(me) {
        owners.clear()
    } else if me.role != Role::Owner {
        return Err(Error::Changed);
    }
    let candidates = if last_owner {
        roster
            .entries
            .iter()
            .filter(|m| {
                m.id != me.id
                    && m.role >= Role::Member
                    && m.effective_role >= Some(Role::Member)
                    && roster.permits(m, Role::Owner)
            })
            .map(|m| m.successor())
            .collect()
    } else {
        vec![]
    };
    Ok(Preview {
        workspace: workspace.id.clone(),
        name: workspace.name.clone(),
        review: roster.review(person, "leave", proposal),
        last_owner,
        organization: matches!(workspace.owner, Owner::Organization(_)),
        owners,
        candidates,
        alone: roster.entries.len() == 1,
        archive: last_owner
            && workspace.state == Lifecycle::Active
            && workspace.stopped.is_none()
            && me.effective_role == Some(Role::Owner),
    })
}

async fn confirmed_absent(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    owner: &Owner,
) -> Result<bool> {
    if membership(state, person, ws).await?.is_some() {
        return Ok(false);
    }
    // A missing organization role can also hide an active membership.
    if let Owner::Organization(id) = owner {
        use crate::services::organization_directory::{self, Audience};
        let memberships = organization_directory::lookup(
            &state.db,
            bson::doc! {"member_user_id":person.user.to_string()},
            Audience::Userinfo { names: false },
        )
        .await?;
        return Ok(memberships.iter().any(|m| &m.org_user_id == id));
    }
    Ok(true)
}

async fn send(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    successor: Option<MemberId>,
    owner: &Owner,
) -> Result<Value> {
    let mut request = call(
        state,
        "removeMember",
        Some(ws),
        Some(Resource::Subject(person.user)),
    )?;
    if let Some(owner) = successor {
        request.request = request.request.query(&RemoveMember {
            new_owner: Some(owner.to_string()),
        });
    }
    match request.send(state, person).await {
        Ok(_) => (),
        Err(Error::Unavailable) => {
            if !matches!(confirmed_absent(state, person, ws, owner).await, Ok(true)) {
                return Err(Error::Reason(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "leave_unconfirmed",
                ));
            }
        }
        Err(Error::Reason(_, "invalid_state")) => {
            return Err(Error::Reason(StatusCode::CONFLICT, "last_owner"));
        }
        Err(e) => return Err(e),
    }
    crate::services::guild::registration::departed(&state.db, &person.user.to_string(), ws).await?;
    Ok(json!({"ok":true}))
}

pub(super) async fn review(
    state: &AppState,
    person: Person,
    workspace: Option<WorkspaceId>,
    proposal: Option<String>,
    accept: Option<(String, Option<MemberId>, Option<Uuid>)>,
) -> Result<Value> {
    let (ws, intent) = match (workspace, proposal) {
        (Some(ws), None) => (ws, None),
        (None, Some(id)) => {
            let (ws, intent) =
                Box::pin(super::super::setup::leave::load(state, person, &id)).await?;
            (ws, Some(intent))
        }
        _ => return Err(Error::Invalid),
    };
    let execute = async {
        let roster = tokio::time::timeout(
            Duration::from_secs(15),
            Box::pin(Roster::load(state, person, &ws, true)),
        )
        .await
        .map_err(|_| Error::Unavailable)??;
        let mut view = preview(
            &roster,
            person,
            intent.as_ref().map(|i| i.row.digest.as_str()),
        )?;
        view.archive &= erasure::enabled(state);
        let Some((digest, successor, archive)) = &accept else {
            let mut result = value(view)?;
            if let Some(intent) = &intent {
                result["conversation"] = json!(intent.row.conversation_id);
                result["button"] = json!(intent.button);
            }
            return Ok(result);
        };
        if &view.review != digest {
            return Err(Error::Changed);
        }
        if let Some(key) = archive {
            if !view.alone || !view.archive || successor.is_some() {
                return Err(Error::Changed);
            }
            if let Some(intent) = &intent {
                Box::pin(intent.consume(state, person)).await?;
            }
            return Box::pin(actions::lifecycle(
                state,
                person,
                &ws,
                roster.workspace.revision,
                true,
                *key,
            ))
            .await;
        }
        let choices = if view.last_owner {
            &view.candidates
        } else {
            &view.owners
        };
        // A promotion always needs an explicit choice, even with one candidate.
        let successor = match (successor, choices.as_slice()) {
            (None, []) if !view.last_owner => None,
            (None, [one]) if !view.last_owner => Some(one.id.clone()),
            (Some(id), choices) if choices.iter().any(|o| o.id == *id) => Some(id.clone()),
            (_, []) if view.last_owner => {
                return Err(Error::Reason(StatusCode::CONFLICT, "last_owner"));
            }
            _ => return Err(Error::Invalid),
        };
        if let Some(intent) = &intent {
            Box::pin(intent.consume(state, person)).await?
        }
        if view.last_owner {
            let id = successor.as_ref().ok_or(Error::Invalid)?;
            let target = roster.member(id)?;
            Box::pin(roster.put(state, person, target, Role::Owner, None)).await?;
            // Never undo the grant or choose a different heir. An organization
            // keeps ownership and rejects a new_owner parameter.
            let heir = (!view.organization).then(|| id.clone());
            return Box::pin(send(state, person, &ws, heir, &roster.workspace.owner))
                .await
                .map_err(|_| Error::Reason(StatusCode::CONFLICT, "owner_added_leave_unconfirmed"));
        }
        Box::pin(send(state, person, &ws, successor, &roster.workspace.owner)).await
    };
    if accept.is_some() {
        roles::locked(state, &ws, execute).await
    } else {
        execute.await
    }
}
