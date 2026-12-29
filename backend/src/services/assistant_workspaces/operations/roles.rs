//! Only a signed-in person can change membership. The chat reader can
//! resolve a unique name and seal a proposal, never send a PUT.
use super::*;
use crate::{
    models::org_membership::OrgRole,
    services::{
        assistant_acknowledgement_service::{self as acks, ChatAuthority},
        assistant_continuation::canonical_digest,
        assistant_workspaces::setup::{
            Actor as SetupActor,
            intent::{self, Kind},
        },
        coordination_service::{LeaseStore, cluster_lease_runtime},
        organization_directory::{self, Check},
    },
};
use guild_client::contract::{common::PageQuery, org::PutMember};

#[derive(Deserialize, Serialize)]
pub(super) struct Entry {
    pub id: MemberId,
    pub role: Role,
    pub effective_role: Option<Role>,
    pub active: bool,
    pub display_name: String,
    pub revision: Revision,
    subject: String,
    #[serde(skip)]
    ceiling: Option<Role>,
}

#[derive(Serialize)]
pub(super) struct Successor {
    pub id: MemberId,
    pub name: String,
}

impl Entry {
    pub(super) fn successor(&self) -> Successor {
        Successor {
            id: self.id.clone(),
            name: self.display_name.clone(),
        }
    }
}

enum Reader<'a> {
    Person(Person),
    Chat(&'a delegated::WorkspaceFacts<'a>),
}

pub(super) struct Roster {
    pub workspace: Workspace,
    pub entries: Vec<Entry>,
    pub me: MemberId,
    caller: Role,
    leads: bool,
    digest: String,
}

impl Roster {
    // Opening a workspace can enter it. Require existing membership first.
    pub(super) async fn load(
        state: &AppState,
        person: Person,
        ws: &WorkspaceId,
        leaving: bool,
    ) -> Result<Self> {
        let me = leave::membership(state, person, ws)
            .await?
            .ok_or(Error::Missing)?;
        let workspace: Workspace = parse(
            &call(state, "getWorkspace", Some(ws), None)?
                .send(state, person)
                .await?,
        )?;
        if workspace.id != *ws {
            return Err(Error::Changed);
        }
        Self::read(
            state,
            &person.user.to_string(),
            me.member_id,
            me.role.ok_or(Error::Refused)?,
            workspace,
            Reader::Person(person),
            leaving,
        )
        .await
    }

    async fn read(
        state: &AppState,
        user: &str,
        me: MemberId,
        caller: Role,
        workspace: Workspace,
        source: Reader<'_>,
        leaving: bool,
    ) -> Result<Self> {
        let mut entries = Vec::new();
        let mut q = PageQuery {
            limit: Some(200),
            cursor: None,
        };
        let mut subjects = std::collections::HashSet::new();
        for _ in 0..32 {
            let page: Page<Entry> = match &source {
                Reader::Chat(reader) => reader.roster(&q).await?,
                Reader::Person(person) => {
                    let mut req = call(state, "listMembers", Some(&workspace.id), None)?;
                    req.request = req.request.query(&q);
                    parse(&req.send(state, *person).await?)?
                }
            };
            if page.items.len() > 200 {
                return Err(Error::Unavailable);
            }
            for member in page.items.into_iter().filter(|m| m.active) {
                if !subjects.insert(member.subject.clone()) {
                    return Err(Error::Changed);
                }
                entries.push(member);
            }
            if page
                .next_cursor
                .as_ref()
                .is_some_and(|c| c.is_empty() || c.len() > 512 || Some(c) == q.cursor.as_ref())
            {
                return Err(Error::Unavailable);
            }
            q.cursor = page.next_cursor;
            if q.cursor.is_none() {
                break;
            }
        }
        if q.cursor.is_some() {
            return Err(Error::Unavailable);
        }
        entries.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
        if entries.windows(2).any(|p| p[0].id == p[1].id)
            || !entries
                .iter()
                .any(|m| m.id == me && m.subject == user && m.effective_role == Some(caller))
        {
            return Err(Error::Changed);
        }
        // An existing owner suffices for a departure. Requiring local
        // organization authority here would block a person's own removal.
        let needs_grant = !leaving || !entries.iter().any(|m| m.id != me && m.role == Role::Owner);
        let mut leads = false;
        if let Owner::Organization(org) = &workspace.owner
            && caller >= Role::Admin
            && needs_grant
        {
            // Effective access alone cannot tell whether a member is eligible
            // for promotion. Use the same primary directory as the receiver.
            for chunk in entries.chunks_mut(100) {
                let checks: Vec<_> = chunk
                    .iter()
                    .map(|m| Check {
                        organization_id: org.clone(),
                        subject: m.subject.clone(),
                    })
                    .collect();
                for (m, role) in chunk.iter_mut().zip(
                    organization_directory::check(&state.db, &checks, &[], &[])
                        .await?
                        .roles,
                ) {
                    m.ceiling = role.map(|r| match r {
                        OrgRole::Admin => Role::Owner,
                        OrgRole::Member => Role::Member,
                        OrgRole::Viewer => Role::Viewer,
                    });
                    if m.id == me {
                        leads = role == Some(OrgRole::Admin);
                        if !leads {
                            return Err(Error::Changed);
                        }
                    }
                }
            }
        }
        let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
        let digest = canonical_digest(&json!([
            config.base,
            config.client_id,
            workspace.id,
            workspace.revision,
            workspace.name,
            workspace.owner,
            workspace.state,
            workspace.stopped.is_some(),
            me,
            entries,
            entries.iter().map(|m| m.ceiling).collect::<Vec<_>>()
        ]));
        Ok(Self {
            workspace,
            entries,
            me,
            caller,
            leads,
            digest,
        })
    }

    pub(super) fn member(&self, id: &MemberId) -> Result<&Entry> {
        self.entries
            .iter()
            .find(|m| &m.id == id)
            .ok_or(Error::Changed)
    }

    pub(super) fn owns(&self, member: &Entry) -> bool {
        matches!(&self.workspace.owner, Owner::Person(s) if s==&member.subject)
    }

    pub(super) fn permits(&self, m: &Entry, to: Role) -> bool {
        let owner = self.caller == Role::Owner;
        if self.workspace.state != Lifecycle::Active
            || self.workspace.stopped.is_some()
            || self.caller < Role::Admin
            || m.role == to
            || Uuid::parse_str(&m.subject).is_err()
            || ((m.role == Role::Owner || to == Role::Owner) && !owner)
            || ((m.role == Role::Admin || to == Role::Admin) && !owner && !self.leads)
            || (m.role == Role::Owner
                && !self
                    .entries
                    .iter()
                    .any(|o| o.role == Role::Owner && o.id != m.id))
        {
            return false;
        }
        // The receiver applies the organization's ceiling on promotions.
        to < m.role || matches!(self.workspace.owner, Owner::Person(_)) || Some(to) <= m.ceiling
    }

    pub(super) fn review(&self, person: Person, action: &str, proposal: Option<&str>) -> String {
        canonical_digest(&json!([
            self.digest,
            person.user,
            person.sid,
            action,
            proposal
        ]))
    }

    pub(super) async fn put(
        &self,
        state: &AppState,
        person: Person,
        m: &Entry,
        role: Role,
        successor: Option<MemberId>,
    ) -> Result<()> {
        if !self.permits(m, role) {
            return Err(Error::Refused);
        }
        let ws = &self.workspace.id;
        let subject = Uuid::parse_str(&m.subject).map_err(|_| Error::Changed)?;
        let mut req = call(
            state,
            "putMember",
            Some(ws),
            Some(Resource::Subject(subject)),
        )?;
        req.request = req.request.json(&PutMember {
            display_name: m.display_name.clone(),
            role,
            new_owner: successor.map(|s| s.to_string()),
        });
        let matches = |got: &Entry| {
            got.active
                && got.id == m.id
                && got.subject == m.subject
                && got.role == role
                && (role != Role::Owner || got.effective_role == Some(role))
                && got.revision > m.revision
        };
        match req.send(state, person).await {
            Ok(bytes) if parse::<Entry>(&bytes).is_ok_and(|got| matches(&got)) => return Ok(()),
            Ok(_)
            | Err(Error::Unavailable | Error::RetryAfter(StatusCode::SERVICE_UNAVAILABLE, ..)) => {}
            Err(e) => return Err(e),
        }
        // An uncertain reply is never a reason to send a second write.
        let now = Box::pin(Self::load(state, person, ws, false)).await?;
        if matches(now.member(&m.id)?) {
            Ok(())
        } else {
            Err(Error::Changed)
        }
    }
}

// Serialize the final read and writes across NyxID replicas. The upstream
// member API has natural repeats but no conditional update.
pub(super) async fn locked(
    state: &AppState,
    ws: &WorkspaceId,
    action: impl Future<Output = Result<Value>>,
) -> Result<Value> {
    let base = &state.workspaces.as_ref().ok_or(Error::Refused)?.base;
    let scope = canonical_digest(&json!([base, ws]));
    let runtime = cluster_lease_runtime();
    let lease = runtime
        .acquire(&state.db, &format!("workspace-members-{scope}"))
        .await?
        .ok_or(Error::Busy)?;
    let result = runtime
        .run_while_renewed(&state.db, &lease, Box::pin(action))
        .await;
    let _ = LeaseStore::release(&state.db, &lease).await;
    result.unwrap_or(Err(Error::Unavailable))
}

#[derive(Serialize, Deserialize)]
struct Choice {
    workspace: WorkspaceId,
    member: MemberId,
    role: Role,
    digest: String,
}

pub(in crate::services::assistant_workspaces) async fn prepare(
    state: &AppState,
    chat: &ChatAuthority,
    args: &Value,
) -> Result<Value> {
    let ws: WorkspaceId =
        serde_json::from_value(args["workspace_id"].clone()).map_err(|_| Error::Invalid)?;
    let name = args["person"]
        .as_str()
        .ok_or(Error::Invalid)?
        .trim()
        .to_lowercase();
    let role = serde_json::from_value(args["role"].clone()).map_err(|_| Error::Invalid)?;
    let source = delegated::source(&state.db, chat)
        .await?
        .ok_or(Error::Refused)?;
    let reader = delegated::Facts::open(state, chat, &source).await?;
    let place = reader
        .memberships()
        .iter()
        .find(|p| p.workspace_id == ws && p.role >= Role::Admin)
        .ok_or(Error::Refused)?;
    let facts = reader.select(place).await?;
    let info: Workspace =
        serde_json::from_value(value(facts.info())?).map_err(|_| Error::Unavailable)?;
    let roster = Roster::read(
        state,
        &chat.user_id,
        place.member_id.clone(),
        place.role,
        info,
        Reader::Chat(&facts),
        false,
    )
    .await?;
    reader.finish().await?;
    let mut people = roster
        .entries
        .iter()
        .filter(|m| m.display_name.trim().to_lowercase() == name);
    let member = people.next().ok_or(Error::Missing)?;
    if name.is_empty() || people.next().is_some() {
        return Err(Error::Reason(StatusCode::CONFLICT, "ambiguous_member"));
    }
    if !roster.permits(member, role) {
        return Err(Error::Refused);
    }
    let choice = Choice {
        workspace: ws,
        member: member.id.clone(),
        role,
        digest: roster.digest,
    };
    SetupActor::Chat(chat).check(state, true).await?;
    let mode = acks::effective_access_mode(&state.db, chat).await?;
    intent::prepare(
        state,
        chat,
        &json!(choice),
        &choice.digest,
        mode,
        Kind::Role,
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ChangeRole {
    proposal: Option<String>,
    member: MemberId,
    role: Role,
    review: String,
    new_owner: Option<MemberId>,
}

pub(super) async fn review(
    state: &AppState,
    person: Person,
    workspace: Option<WorkspaceId>,
    proposal: Option<String>,
    accept: Option<ChangeRole>,
) -> Result<Value> {
    let proposal = accept
        .as_ref()
        .map_or(proposal.as_deref(), |a| a.proposal.as_deref());
    let (ws, prepared) = match (workspace, proposal) {
        (Some(ws), None) => (ws, None),
        (None, Some(id)) => {
            SetupActor::Human(person).check(state, true).await?;
            let action = intent::open_for(state, person, id, Kind::Role).await?;
            let choice: Choice = serde_json::from_value(action.payload["args"].clone())
                .map_err(|_| Error::Changed)?;
            (choice.workspace.clone(), Some((action, choice)))
        }
        _ => return Err(Error::Invalid),
    };
    let execute = async {
        let roster = tokio::time::timeout(
            Duration::from_secs(15),
            Box::pin(Roster::load(state, person, &ws, false)),
        )
        .await
        .map_err(|_| Error::Unavailable)??;
        if roster.caller < Role::Admin {
            return Err(Error::Refused);
        }
        let review = roster.review(person, "role", proposal);
        if let Some((_, choice)) = &prepared
            && (choice.digest != roster.digest
                || !roster.permits(roster.member(&choice.member)?, choice.role))
        {
            return Err(Error::Changed);
        }
        if let Some(a) = &accept {
            if review != a.review
                || prepared
                    .as_ref()
                    .is_some_and(|(_, choice)| choice.member != a.member || choice.role != a.role)
            {
                return Err(Error::Changed);
            }
            let m = roster.member(&a.member)?;
            if !roster.permits(m, a.role) {
                return Err(Error::Refused);
            }
            if roster.owns(m) {
                let heir = roster.member(a.new_owner.as_ref().ok_or(Error::Invalid)?)?;
                if heir.id == m.id || heir.role != Role::Owner {
                    return Err(Error::Invalid);
                }
            } else if a.new_owner.is_some() {
                return Err(Error::Invalid);
            }
            if let Some((action, _)) = &prepared {
                action.consume(state, person).await?
            }
            roster
                .put(state, person, m, a.role, a.new_owner.clone())
                .await?;
            return Ok(json!({"ok":true}));
        }
        let members: Vec<_> = roster
            .entries
            .iter()
            .map(|m| {
                let choices: Vec<_> = [Role::Viewer, Role::Member, Role::Admin, Role::Owner]
                    .into_iter()
                    .filter(|r| roster.permits(m, *r))
                    .collect();
                json!({
                    "id": m.id, "name": m.display_name, "role": m.role,
                    "choices": choices, "owns": roster.owns(m)
                })
            })
            .collect();
        let mut view =
            json!({"workspace":ws,"name":roster.workspace.name,"review":review,"members":members});
        if let Some((action, choice)) = &prepared {
            view["conversation"] = json!(action.row.conversation_id);
            view["button"] = json!(action.button);
            view["member"] = json!(choice.member);
            view["role"] = json!(choice.role);
        }
        Ok(view)
    };
    if accept.is_some() {
        locked(state, &ws, execute).await
    } else {
        execute.await
    }
}
