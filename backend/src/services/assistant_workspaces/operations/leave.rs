//! A leave has exactly one possible subject, the signed-in person.
//! Never retry a DELETE on an uncertain outcome. Read membership instead.
use super::*;
use crate::services::assistant_continuation::canonical_digest;
use guild_client::contract::org::RemoveMember;

#[derive(Deserialize)]
struct Entry {
    id: MemberId,
    role: Role,
    active: bool,
    display_name: String,
    revision: Revision,
}

#[derive(Serialize)]
struct Successor {
    id: MemberId,
    name: String,
}

#[derive(Serialize)]
struct Preview {
    workspace: WorkspaceId,
    name: String,
    review: String,
    last_owner: bool,
    organization: bool,
    owners: Vec<Successor>,
    #[serde(skip)]
    owner: Owner,
}

pub(super) async fn membership(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
) -> Result<Option<Membership>> {
    let me: Me = parse(
        &call(state, "getMe", None, None)?
            .send(state, person)
            .await?,
    )?;
    if !me.person_present || me.subject != person.user.to_string() {
        return Err(Error::Refused);
    }
    let member = me.memberships.into_iter().find(|m| &m.workspace_id == ws);
    if member.is_none() && me.partial {
        return Err(Error::Unavailable);
    }
    Ok(member)
}

// A workspace read can enter a workspace. Check existing membership before
// reading it, including when the user opens an old card after leaving.
async fn preview(state: &AppState, person: Person, ws: &WorkspaceId) -> Result<Preview> {
    let me = membership(state, person, ws)
        .await?
        .ok_or(Error::Missing)?
        .member_id;
    let workspace: Workspace = parse(
        &call(state, "getWorkspace", Some(ws), None)?
            .send(state, person)
            .await?,
    )?;
    if workspace.id != *ws {
        return Err(Error::Unavailable);
    }
    let mut mine = None;
    let mut others = Vec::new();
    let mut cursor = None;
    let mut seen = std::collections::HashSet::new();
    for _ in 0..32 {
        let mut req = call(state, "listMembers", Some(ws), None)?;
        req.request = req.request.query(&[("limit", 200)]);
        if let Some(key) = &cursor {
            req.request = req.request.query(&[("cursor", key)]);
        }
        let roster: Page<Entry> = parse(&req.send(state, person).await?)?;
        if roster.items.len() > 200 {
            return Err(Error::Unavailable);
        }
        for member in roster.items.into_iter().filter(|m| m.active) {
            if !seen.insert(member.id.clone()) {
                return Err(Error::Changed);
            }
            if member.id == me {
                mine = Some((member.role, member.revision));
            } else if member.role == Role::Owner {
                others.push(Successor {
                    id: member.id,
                    name: member.display_name,
                });
            }
        }
        // Only a departing owner needs to find the other owners. Use the
        // stored role here, even when the effective organization role is lower.
        if roster.next_cursor.is_none() || mine.is_some_and(|(role, _)| role != Role::Owner) {
            cursor = None;
            break;
        }
        if cursor == roster.next_cursor
            || roster
                .next_cursor
                .as_ref()
                .is_some_and(|c| c.is_empty() || c.len() > 512)
        {
            return Err(Error::Unavailable);
        }
        cursor = roster.next_cursor;
    }
    if cursor.is_some() {
        return Err(Error::Unavailable);
    }
    let (role, revision) = mine.ok_or(Error::Changed)?;
    let last = role == Role::Owner && others.is_empty();
    if matches!(&workspace.owner, Owner::Person(id) if *id==person.user.to_string()) {
        if role != Role::Owner {
            return Err(Error::Changed);
        }
    } else {
        others.clear();
    }
    others.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    let review = canonical_digest(&json!([
        config.base,
        config.client_id,
        person.user,
        person.sid,
        ws,
        workspace.name,
        workspace.owner,
        me,
        role,
        revision,
        last,
        others
    ]));
    Ok(Preview {
        workspace: workspace.id,
        name: workspace.name,
        review,
        last_owner: last,
        organization: matches!(&workspace.owner, Owner::Organization(_)),
        owners: others,
        owner: workspace.owner,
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
    accept: Option<(String, Option<MemberId>)>,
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
    let mut view = tokio::time::timeout(
        Duration::from_secs(15),
        Box::pin(preview(state, person, &ws)),
    )
    .await
    .map_err(|_| Error::Unavailable)??;
    if let Some(intent) = &intent {
        view.review = canonical_digest(&json!([intent.row.digest, view.review]));
    }
    let Some((digest, successor)) = accept else {
        let mut result = value(view)?;
        if let Some(intent) = intent {
            result["conversation"] = json!(intent.row.conversation_id);
            result["button"] = json!(intent.button);
        }
        return Ok(result);
    };
    if view.review != digest {
        return Err(Error::Changed);
    }
    if view.last_owner {
        return Err(Error::Reason(StatusCode::CONFLICT, "last_owner"));
    }
    // Name even a sole successor. A racing change must not hand the
    // workspace to someone other than the person shown in the review.
    let successor = match (successor, view.owners.as_slice()) {
        (None, []) => None,
        (None, [one]) => Some(one.id.clone()),
        (Some(id), owners) if owners.iter().any(|o| o.id == id) => Some(id),
        _ => return Err(Error::Invalid),
    };
    if let Some(intent) = intent {
        Box::pin(intent.consume(state, person)).await?;
    }
    Box::pin(send(state, person, &ws, successor, &view.owner)).await
}
