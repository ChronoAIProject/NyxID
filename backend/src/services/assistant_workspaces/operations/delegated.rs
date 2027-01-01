//! Private chat and notice readers. Each delegated credential stays
//! inside the GET reader for its purpose.
use super::*;
use crate::services::{
    assistant_acknowledgement_service::ChatAuthority, feature_flag_service as flags,
};
use crate::{
    errors::AppResult,
    models::user,
    services::{assistant_workspaces as workspaces, guild::requester::goals},
};
use guild_client::contract::view::Team;
use guild_client::contract::{
    ask::{Ask, AskQuery},
    inbox::Membership as Place,
    org::Workspace as Info,
    runtime::{Agent as PublicAgent, AgentQuery},
    work::{WorkItem, WorkItemQuery},
};
use mongodb::Database;

pub(crate) const FACTS: &str = "workspace_facts";
pub(crate) const RECURRING: &str = "workspace_recurring";
pub(crate) const TTL: i64 = 20;

pub(crate) async fn active(db: &Database, owner: &str) -> AppResult<bool> {
    if !flags::personal_flag_enabled(db, owner, flags::WORKSPACES_FLAG_KEY).await? {
        return Ok(false);
    }
    Ok(db
        .collection::<user::User>(user::COLLECTION_NAME)
        .find_one(bson::doc! {
            "_id":owner,"is_active":true,"platform_personal_deleting":{"$ne":true}
        })
        .await?
        .is_some_and(|u| u.user_type.is_person()))
}

pub(crate) async fn visible(db: &Database, chat: &ChatAuthority) -> AppResult<bool> {
    Ok(source(db, chat).await?.is_some())
}

pub(crate) async fn source(db: &Database, chat: &ChatAuthority) -> AppResult<Option<String>> {
    if !chat.is_orchestrator() {
        return Ok(None);
    }
    report_source(db, chat).await
}

pub(crate) async fn report_source(
    db: &Database,
    chat: &ChatAuthority,
) -> AppResult<Option<String>> {
    if chat.guild.is_some() || chat.guest || !active(db, &chat.user_id).await? {
        return Ok(None);
    }
    Box::pin(goals::private_owner(db, chat)).await
}

async fn check(
    state: &AppState,
    chat: &ChatAuthority,
    expected: Option<&str>,
    purpose: &str,
) -> Result<String> {
    let binding = if purpose == FACTS {
        match report_source(&state.db, chat).await? {
            Some(binding) => Some(binding),
            None => Box::pin(goals::scheduled_source(&state.db, chat)).await?,
        }
    } else {
        source(&state.db, chat).await?
    }
    .ok_or(Error::Refused)?;
    if state.shutdown.is_draining() || expected.is_some_and(|prior| prior != binding) {
        return Err(Error::Refused);
    }
    chat.ensure_live_turn(&state.db, None, None, purpose)
        .await
        .map_err(|_| Error::Refused)?;
    Ok(binding)
}

fn bearer(state: &AppState, chat: &ChatAuthority, purpose: &str) -> Result<header::HeaderValue> {
    delegated_bearer(state, &chat.user_id, purpose)
}

fn delegated_bearer(state: &AppState, user: &str, purpose: &str) -> Result<header::HeaderValue> {
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    let iat = chrono::Utc::now().timestamp();
    let claims = workspaces::Claims {
        iss: state.config.jwt_issuer.clone(),
        aud: state.config.jwt_audience().to_owned(),
        sub: user.into(),
        name: None,
        sid: None,
        delegated: Some(true),
        roles: None,
        authorization_details: None,
        client_id: config.client_id.clone(),
        iat,
        exp: iat + TTL,
        jti: Uuid::new_v4(),
        token_type: "access".into(),
        purpose: purpose.into(),
    };
    workspaces::secret_header(workspaces::sign(state, &claims)?).map_err(Error::from)
}

pub(crate) const ASK_NOTICE: &str = "workspace_ask_notice";

// Keep the credential inside this narrow GET reader. No caller-selected
// operation, URL, agent, session, write or general-purpose facts handle.
pub(crate) struct AskReader<'a> {
    state: &'a AppState,
    token: header::HeaderValue,
    workspace: WorkspaceId,
    member: MemberId,
}

impl<'a> AskReader<'a> {
    pub(crate) async fn open(
        state: &'a AppState,
        user: &str,
        workspace: &WorkspaceId,
        member: &MemberId,
    ) -> Result<Self> {
        if !crate::services::guild::notices::enabled(&state.db, user).await? {
            return Err(Error::Refused);
        }
        let token = delegated_bearer(state, user, ASK_NOTICE)?;
        let me: Directory = Facts::get(state, &token, "getMe", None, None, &()).await?;
        if me.person_present || me.subject != user || me.memberships.len() > 1000 {
            return Err(Error::Unavailable);
        }
        let mut entries = me
            .memberships
            .iter()
            .filter(|m| &m.workspace_id == workspace);
        let Some(entry) = entries.next() else {
            return Err(if me.partial {
                Error::Unavailable
            } else {
                Error::Missing
            });
        };
        if entries.next().is_some() {
            return Err(Error::Unavailable);
        }
        if &entry.member_id != member
            || !matches!(entry.role, Role::Member | Role::Admin | Role::Owner)
        {
            return Err(Error::Refused);
        }
        Ok(Self {
            state,
            token,
            workspace: workspace.clone(),
            member: member.clone(),
        })
    }

    pub(crate) async fn page(
        &self,
        wide: bool,
        cursor: Option<String>,
        limit: u32,
    ) -> Result<Page<Ask>> {
        let query = AskQuery {
            to_id: Some(self.member.to_string()),
            to_coordinator: wide,
            state: Some(AskState::Open),
            limit: Some(limit),
            cursor,
            ..Default::default()
        };
        Facts::get(
            self.state,
            &self.token,
            "listAsks",
            Some(&self.workspace),
            None,
            &query,
        )
        .await
    }

    pub(crate) async fn ask(&self, id: &AskId) -> Result<Ask> {
        Facts::get(
            self.state,
            &self.token,
            "getAsk",
            Some(&self.workspace),
            Some(Resource::Ask(id)),
            &(),
        )
        .await
    }

    pub(crate) async fn item(&self, id: &WorkItemId) -> Result<WorkItem> {
        Facts::get(
            self.state,
            &self.token,
            "getWorkItem",
            Some(&self.workspace),
            Some(Resource::Item(id)),
            &(),
        )
        .await
    }
}

pub(super) async fn check_recurring(
    state: &AppState,
    chat: &ChatAuthority,
    expected: Option<&str>,
) -> Result<String> {
    check(state, chat, expected, RECURRING).await
}

pub(super) fn recurring_token(
    state: &AppState,
    chat: &ChatAuthority,
) -> Result<header::HeaderValue> {
    bearer(state, chat, RECURRING)
}

#[derive(Deserialize, PartialEq)]
pub(super) struct Directory {
    pub(super) subject: String,
    pub(super) person_present: bool,
    #[serde(default)]
    pub(super) partial: bool,
    pub(super) memberships: Vec<Place>,
}

pub(crate) struct Choices<'a> {
    pub rows: Vec<(&'a Place, Lifecycle)>,
    pub partial: bool,
    pub skip_shares: std::collections::HashSet<&'a str>,
}

impl Directory {
    // getMyWorkspaces requires person_present. Use the service's directory
    // operation for state only. An empty organization list asks for entered
    // places alone. A directory entry never grants a delegated read.
    pub(super) async fn choices(
        &self,
        state: &AppState,
        include_archived: bool,
    ) -> Result<Choices<'_>> {
        let mut rows = vec![];
        let mut partial = self.partial;
        // Leave missing memberships available for the existing reconnect
        // check, but never resolve a known archive as a live share.
        let mut skip_shares = std::collections::HashSet::new();
        if !self.memberships.is_empty() {
            let bearer = directory_token(state).await?;
            let mut request = call(state, "findWorkspaces", None, None)?;
            request.request = request.request.json(&FindWorkspaces {
                subject: self.subject.clone(),
                organization_ids: vec![],
            });
            let found: Found = parse(&request.send_directory(&bearer).await?)?;
            partial |= found.partial;
            let mut entries = std::collections::HashMap::new();
            for place in found.workspaces {
                if place.entered && entries.insert(place.id.clone(), place).is_some() {
                    return Err(Error::Unavailable);
                }
            }
            for member in &self.memberships {
                skip_shares.insert(member.workspace_id.as_str());
                let Some(p) = entries.get(&member.workspace_id) else {
                    partial = true;
                    continue;
                };
                if p.name != member.workspace_name
                    || p.role != member.role
                    || p.state == Lifecycle::Unknown
                {
                    partial = true;
                    continue;
                }
                if p.state == Lifecycle::Active {
                    skip_shares.remove(member.workspace_id.as_str());
                }
                if p.state == Lifecycle::Active || include_archived {
                    rows.push((member, p.state));
                }
            }
            rows.sort_by_key(|(m, l)| (*l == Lifecycle::Archived, m.workspace_id.clone()));
        }
        Ok(Choices {
            rows,
            partial,
            skip_shares,
        })
    }
}

pub(crate) struct Facts<'a> {
    state: &'a AppState,
    chat: &'a ChatAuthority,
    token: header::HeaderValue,
    binding: String,
    directory: Directory,
    appointments: Option<Vec<goals::coordinator::Appointment>>,
    /// A workspace whose appointment could not be checked is missing.
    unchecked: bool,
}

fn allowed(operation: &str) -> bool {
    matches!(
        operation,
        "getMe"
            | "getWorkspace"
            | "getRuntime"
            | "getPeriodUse"
            | "getUsage"
            | activity::WORK_STATS
            | "getAsk"
            | "listMembers"
            | "listAgents"
            | "listDepartments"
            | "getTeam"
            | "listWorkItems"
            | "getWorkItem"
            | "listAsks"
    ) && OPERATIONS.iter().any(|op| {
        op.id == operation && matches!((op.method, op.repeat), (Method::Get, Repeat::Safe))
    })
}

impl<'a> Facts<'a> {
    pub(crate) async fn open(
        state: &'a AppState,
        chat: &'a ChatAuthority,
        expected: &str,
    ) -> Result<Self> {
        // Setup, management and template callers never accept a specialist.
        if !chat.is_orchestrator() {
            return Err(Error::Refused);
        }
        Box::pin(Self::report(state, chat, expected)).await
    }

    pub(crate) async fn report(
        state: &'a AppState,
        chat: &'a ChatAuthority,
        expected: &str,
    ) -> Result<Self> {
        let binding = check(state, chat, Some(expected), FACTS).await?;
        let mut unchecked = false;
        let appointments = if chat.is_orchestrator() {
            None
        } else {
            let (appointed, complete) = Box::pin(goals::coordinator::appointments(state, chat))
                .await
                .map_err(|_| Error::Refused)?;
            if appointed.is_empty() {
                return Err(Error::Missing);
            }
            unchecked = !complete;
            Some(appointed)
        };
        let token = bearer(state, chat, FACTS)?;
        let directory = Self::directory(state, chat, &token, appointments.as_deref()).await?;
        Ok(Self {
            state,
            chat,
            token,
            binding,
            appointments,
            unchecked,
            directory,
        })
    }

    // No caller can supply a URL, a request builder, an acting-as header
    // or an operation. The transport follows no redirects.
    async fn get<T: DeserializeOwned>(
        state: &AppState,
        token: &header::HeaderValue,
        op: &'static str,
        ws: Option<&WorkspaceId>,
        resource: Option<Resource<'_>>,
        query: &impl Serialize,
    ) -> Result<T> {
        if !allowed(op) {
            return Err(Error::Refused);
        }
        let mut request = call(state, op, ws, resource)?;
        if !matches!(
            op,
            "getMe" | "getRuntime" | "getWorkspace" | "getWorkItem" | "getAsk"
        ) {
            request.request = request.request.query(query);
        }
        parse(&request.send_with(token.clone()).await?)
    }

    async fn directory(
        state: &AppState,
        chat: &ChatAuthority,
        token: &header::HeaderValue,
        appointments: Option<&[goals::coordinator::Appointment]>,
    ) -> Result<Directory> {
        let mut d: Directory = Self::get(state, token, "getMe", None, None, &()).await?;
        if d.person_present || d.subject != chat.user_id || d.memberships.len() > 1000 {
            return Err(Error::Refused);
        }
        d.memberships
            .sort_by(|a, b| a.workspace_id.as_str().cmp(b.workspace_id.as_str()));
        if d.memberships
            .windows(2)
            .any(|pair| pair[0].workspace_id == pair[1].workspace_id)
        {
            return Err(Error::Refused);
        }
        if let Some(allowed) = appointments {
            d.memberships.retain(|m| {
                allowed.iter().any(|a| {
                    a.matches(m.workspace_id.as_str(), m.member_id.as_str())
                        && a.info.name == m.workspace_name
                })
            });
            if d.memberships.len() != allowed.len() {
                return Err(Error::Refused);
            }
        }
        Ok(d)
    }

    pub(crate) fn appointment(
        &self,
        workspace: &str,
        member: &str,
    ) -> Option<&goals::coordinator::Appointment> {
        self.appointments
            .as_ref()?
            .iter()
            .find(|a| a.matches(workspace, member))
    }

    pub(crate) async fn choices(&self, include_archived: bool) -> Result<Choices<'_>> {
        if self.appointments.is_some() {
            // The runtime has already verified active membership and state.
            return Ok(Choices {
                rows: self
                    .memberships()
                    .iter()
                    .map(|m| (m, Lifecycle::Active))
                    .collect(),
                partial: self.partial(),
                skip_shares: Default::default(),
            });
        }
        self.directory.choices(self.state, include_archived).await
    }

    pub(crate) fn memberships(&self) -> &[Place] {
        &self.directory.memberships
    }
    pub(crate) fn partial(&self) -> bool {
        self.directory.partial || self.unchecked
    }
    // Check membership again after collecting the data. In particular, a
    // leave and rejoin is a different member even if the subject is unchanged.
    pub(crate) async fn finish(self) -> Result<()> {
        if let Some(appointments) = &self.appointments {
            for appointment in appointments {
                Box::pin(appointment.recheck(self.state))
                    .await
                    .map_err(|_| Error::Refused)?;
            }
        }
        let now = Self::directory(
            self.state,
            self.chat,
            &self.token,
            self.appointments.as_deref(),
        )
        .await?;
        if now != self.directory {
            return Err(Error::Refused);
        }
        check(self.state, self.chat, Some(&self.binding), FACTS).await?;
        Ok(())
    }

    pub(crate) async fn select(&self, place: &Place) -> Result<WorkspaceFacts<'_>> {
        if !self.memberships().contains(place) {
            return Err(Error::Refused);
        }
        let info: Info = Self::get(
            self.state,
            &self.token,
            "getWorkspace",
            Some(&place.workspace_id),
            None,
            &(),
        )
        .await?;
        if info.id != place.workspace_id
            || info.name != place.workspace_name
            || (self.appointments.is_some()
                && (info.state != Lifecycle::Active
                    || self
                        .appointment(info.id.as_str(), place.member_id.as_str())
                        .is_none_or(|a| {
                            a.info.coordinator != info.coordinator || a.info.owner != info.owner
                        })))
        {
            return Err(Error::Refused);
        }
        Ok(WorkspaceFacts {
            state: self.state,
            token: &self.token,
            info,
            member: place.member_id.clone(),
            can_manage: matches!(place.role, Role::Owner | Role::Admin),
        })
    }
}

pub(crate) struct WorkspaceFacts<'a> {
    state: &'a AppState,
    token: &'a header::HeaderValue,
    info: Info,
    pub(crate) member: MemberId,
    pub(crate) can_manage: bool,
}

impl WorkspaceFacts<'_> {
    pub(crate) fn info(&self) -> &Info {
        &self.info
    }

    async fn page<T: DeserializeOwned>(
        &self,
        op: &'static str,
        query: &impl Serialize,
    ) -> Result<T> {
        Facts::get(self.state, self.token, op, Some(&self.info.id), None, query).await
    }
    pub(crate) async fn period(
        &self,
        q: &guild_client::contract::org::PeriodUseQuery,
    ) -> Result<guild_client::contract::org::PeriodUse> {
        self.page("getPeriodUse", q).await
    }
    pub(crate) async fn work(&self, q: &WorkItemQuery) -> Result<Page<WorkItem>> {
        self.page("listWorkItems", q).await
    }
    pub(super) async fn cost_page(&self, q: &WorkItemQuery) -> Result<Page<cost::Node>> {
        self.page("listWorkItems", q).await
    }
    pub(crate) async fn cost(&self, w: &WorkItem) -> Value {
        cost::Reader::Chat(self)
            .detail(&self.info.id, &w.root_id, &w.id, w.usage)
            .await
    }
    pub(super) async fn cost_agents(&self, q: &AgentQuery) -> Result<Page<cost::AgentRuntime>> {
        self.page("listAgents", q).await
    }
    pub(crate) async fn work_stats(
        &self,
        q: &guild_client::contract::usage::WorkStatsQuery,
    ) -> Result<Value> {
        if !allowed(activity::WORK_STATS) {
            return Err(Error::Refused);
        }
        activity::work_stats(self.state, &self.info.id, self.token.clone(), q).await
    }
    pub(crate) async fn usage(
        &self,
        actor: &str,
        q: &guild_client::contract::usage::UsageQuery,
    ) -> Result<Value> {
        let page = self.page("getUsage", q).await?;
        cost::Reader::Chat(self)
            .report(self.state, actor, &self.info.id, q, &page)
            .await
    }
    pub(crate) async fn item(&self, key: &str) -> Result<WorkItem> {
        Facts::get(
            self.state,
            self.token,
            "getWorkItem",
            Some(&self.info.id),
            Some(Resource::ItemKey(key)),
            &(),
        )
        .await
    }
    pub(crate) async fn ask(&self, id: &AskId) -> Result<Ask> {
        Facts::get(
            self.state,
            self.token,
            "getAsk",
            Some(&self.info.id),
            Some(Resource::Ask(id)),
            &(),
        )
        .await
    }
    pub(crate) async fn departments(
        &self,
        q: &guild_client::contract::common::ExternalIdQuery,
    ) -> Result<Page<guild_client::contract::org::Department>> {
        self.page("listDepartments", q).await
    }

    // Importing a template still requires management rights.
    pub(super) async fn template_roster(&self) -> Result<(Vec<Value>, Vec<Value>)> {
        if !self.can_manage {
            return Err(Error::Missing);
        }
        let mut result = (vec![], vec![]);
        for (op, items, max) in [
            ("listAgents", &mut result.0, 32),
            ("listDepartments", &mut result.1, 16),
        ] {
            let mut query = json!({"limit":PAGE_SIZE});
            for _ in 0..100 {
                let page: Page<Value> = self.page(op, &query).await?;
                if page.items.len() > PAGE_SIZE {
                    return Err(Error::Unavailable);
                }
                items.extend(page.items.into_iter().filter(|v| v["state"] == "active"));
                if items.len() > max {
                    return Err(Error::Invalid);
                }
                let Some(next) = page.next_cursor else {
                    query = Value::Null;
                    break;
                };
                if next.is_empty() || next.len() > 512 || query["cursor"] == next {
                    return Err(Error::Unavailable);
                }
                query["cursor"] = json!(next);
            }
            if !query.is_null() {
                return Err(Error::Unavailable);
            }
        }
        Ok(result)
    }

    pub(crate) async fn team(&self) -> Result<Team> {
        self.page("getTeam", &[("limit", "200"), ("may_start_for", "new")])
            .await
    }
    // The team page limit includes departments. Fetch further pages only
    // for this display label, without widening the delegated GET scope.
    pub(super) async fn coordinator_name(&self, first: &Team) -> Option<String> {
        let id = self.info.coordinator.as_ref()?;
        let name = |page: &Team| {
            page.agents
                .iter()
                .find(|a| &a.id == id)
                .map(|a| a.name.clone())
        };
        if let Some(label) = name(first) {
            return Some(label);
        }
        let mut cursor = first.next_cursor.clone();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..100 {
            let next = cursor?;
            if next.is_empty() || next.len() > 512 || !seen.insert(next.clone()) {
                break;
            }
            let page: Team = self
                .page("getTeam", &[("limit", "200"), ("cursor", next.as_str())])
                .await
                .ok()?;
            if let Some(label) = name(&page) {
                return Some(label);
            }
            cursor = page.next_cursor;
        }
        None
    }
    pub(crate) async fn asks(&self, q: &AskQuery) -> Result<Page<Ask>> {
        self.page("listAsks", q).await
    }
    pub(crate) async fn agents(&self, q: &AgentQuery) -> Result<Page<PublicAgent>> {
        self.page("listAgents", q).await
    }
    // Only check the runtime of a verified owned agent. No runtime fields go to chat.
    pub(in crate::services::assistant_workspaces) async fn computer(
        &self,
        id: &AgentId,
        subject: &str,
    ) -> Result<PublicAgent> {
        let mut query = AgentQuery {
            limit: Some(200),
            ..Default::default()
        };
        for _ in 0..5 {
            let page = self.agents(&query).await?;
            if let Some(agent) = page.items.into_iter().find(|a| &a.id == id) {
                if agent.owner != AgentOwner::Member(self.member.clone())
                    || agent.state != AgentState::Active
                    || agent.calls_by_itself
                    || !agent.key_ids.is_empty()
                    || agent.access == AgentAccess::Unknown
                {
                    return Err(Error::Refused);
                }
                let runtime: Value = Facts::get(
                    self.state,
                    self.token,
                    "getRuntime",
                    None,
                    Some(Resource::Runtime(&agent.runtime_id)),
                    &(),
                )
                .await?;
                if runtime["id"] != agent.runtime_id.as_str()
                    || !provision::private(&runtime, subject)
                {
                    return Err(Error::Refused);
                }
                return Ok(agent);
            }
            query.cursor = page.next_cursor;
            if query.cursor.is_none() {
                return Err(Error::Missing);
            }
        }
        Err(Error::Unavailable)
    }

    pub(super) async fn roster(
        &self,
        q: &guild_client::contract::common::PageQuery,
    ) -> Result<Page<super::roles::Entry>> {
        self.page("listMembers", q).await
    }

    pub(crate) async fn labels(&self) -> Result<Vec<(MemberId, String)>> {
        let mut cursor = None;
        let mut labels = vec![];
        for _ in 0..3 {
            let page: Page<Member> = self
                .page(
                    "listMembers",
                    &guild_client::contract::common::PageQuery {
                        limit: Some(200),
                        cursor,
                    },
                )
                .await?;
            if page.items.len() > 200 {
                return Err(Error::Unavailable);
            }
            labels.extend(
                page.items
                    .into_iter()
                    .filter(|m| m.active)
                    .map(|m| (m.id, m.display_name)),
            );
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        Ok(labels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn workspace_ask_notice_introspection_rechecks_personal_flags_and_rejects_sessions() {
        use crate::services::assistant_workspaces::tests::{client, fixture, flag};
        let (state, auth) = fixture("https://example.invalid").await;
        crate::services::security_readiness_service::ready_test_replica(&state.db).await;
        let user = auth.user_id.to_string();
        for feature in [
            flags::NYXAGENT_ENGINE_FLAG_KEY,
            flags::ASSISTANT_GUILD_FLAG_KEY,
            crate::services::assistant_notification_service::FLAG_KEY,
        ] {
            flags::set_platform_override(
                &state.db,
                feature,
                &flags::FlagTarget::User(user.clone()),
                true,
                &user,
            )
            .await
            .unwrap();
        }
        let (caller, _) = client(&state, "receiver").await.unwrap();
        let header = delegated_bearer(&state, &user, ASK_NOTICE).unwrap();
        let token = header.to_str().unwrap().strip_prefix("Bearer ").unwrap();
        let mut claims = workspaces::introspect(&state, &caller, token)
            .await
            .unwrap()
            .unwrap();
        assert!(claims.sid.is_none() && claims.delegated == Some(true));
        assert!(claims.name.is_none() && claims.authorization_details.is_none());
        assert_eq!(claims.exp - claims.iat, TTL);
        claims.sid = auth.session_id;
        let contradictory = workspaces::sign(&state, &claims).unwrap();
        assert!(
            workspaces::introspect(&state, &caller, &contradictory)
                .await
                .unwrap()
                .is_none()
        );
        flag(&state, &auth, false).await;
        assert!(
            workspaces::introspect(&state, &caller, token)
                .await
                .unwrap()
                .is_none()
        );
        state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn workspace_facts_reader_refuses_writes_and_other_gets_before_transport() {
        use crate::services::assistant_workspaces::tests::{client, fixture};
        let server = wiremock::MockServer::start().await;
        let (state, auth) = fixture(&server.uri()).await;
        let now = chrono::Utc::now().timestamp();
        let claims = workspaces::Claims {
            iss: state.config.jwt_issuer.clone(),
            aud: state.config.jwt_audience().to_string(),
            sub: auth.user_id.to_string(),
            client_id: state.workspaces.as_ref().unwrap().client_id.clone(),
            name: None,
            sid: None,
            delegated: Some(true),
            roles: None,
            authorization_details: None,
            iat: now,
            exp: now + TTL,
            jti: Uuid::new_v4(),
            token_type: "access".into(),
            purpose: FACTS.into(),
        };
        let (caller, _) = client(&state, "receiver").await.unwrap();
        let token = workspaces::sign(&state, &claims).unwrap();
        assert!(
            workspaces::introspect(&state, &caller, &token)
                .await
                .unwrap()
                .is_some()
        );
        let header = workspaces::secret_header(token).unwrap();
        assert!(allowed("listWorkItems"));
        assert!(allowed("getPeriodUse"));
        assert!(allowed("getUsage"));
        assert!(allowed(activity::WORK_STATS));
        for name in [
            "createWorkItem",
            "answerAsk",
            "listTriggers",
            "getAgent",
            "getMyWorkspaces",
        ] {
            assert_eq!(
                Facts::get::<Value>(&state, &header, name, None, None, &()).await,
                Err(Error::Refused)
            );
        }
        assert!(server.received_requests().await.unwrap().is_empty());
        state.db.drop().await.unwrap();
    }
}
