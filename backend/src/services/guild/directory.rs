//! The configured service account authenticates the runtime. Only the
//! workspace directory can establish membership for the consenting person.
use guild_client::{
    Client, Credential,
    contract::{
        common::{PageQuery, ResourceRef},
        ids::{MemberId, RuntimeId, WorkspaceId},
        org::Lifecycle,
        runtime::{
            AgentAccess, AgentOwner, AgentState, Delivery, DeliveryState, NewAgentOwner, PutAgent,
            RuntimeVisibility, Scope,
        },
    },
};

use crate::{AppState, crypto::jwt, models::guild_share::Share, services::service_account_service};

use super::limits::{ACTIVE_PER_AGENT, DIRECTORY_TIMEOUT};

/// Do not propagate kit errors. They can include remote messages or URLs.
pub(super) struct Unavailable;

impl From<guild_client::Error> for Unavailable {
    fn from(_: guild_client::Error) -> Self {
        Self
    }
}

pub(super) struct Directory {
    client: Client,
    runtime: RuntimeId,
}

pub(super) struct Binding {
    workspace: WorkspaceId,
    pub member: MemberId,
    pub manage: bool,
    pub publish: bool,
}

impl Directory {
    pub async fn connect(state: &AppState) -> Result<Self, Unavailable> {
        let config = state.guild.as_ref().ok_or(Unavailable)?;
        let runtime = RuntimeId::try_from(config.runtime_id.clone()).map_err(|_| Unavailable)?;
        let token = service_account_service::authenticate_client_credentials(
            &state.db,
            &state.config,
            &state.jwt_keys,
            &config.service_account_id,
            config.service_account_secret.expose(),
            None,
        )
        .await
        .map_err(|_| Unavailable)?
        .access_token;
        let principal = jwt::verify_token(&state.jwt_keys, &state.config, &token)
            .map_err(|_| Unavailable)?
            .sub;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(DIRECTORY_TIMEOUT)
            .build()
            .map_err(|_| Unavailable)?;
        let client = Client::new(http, config.url.as_str(), Some(Credential::Bearer(token)));
        let me = client.get_me().await?;
        if me.person_present || me.subject != principal || !me.runtimes.contains(&runtime) {
            return Err(Unavailable);
        }
        let info = client.get_runtime(&runtime).await?;
        if info.id != runtime
            || info.principal != principal
            || info.state != Lifecycle::Active
            || info.visibility != RuntimeVisibility::Public
            || !matches!(info.delivery, Delivery::Push { .. })
        {
            return Err(Unavailable);
        }
        Ok(Self {
            client: client.as_runtime(&runtime),
            runtime,
        })
    }

    /// None is authoritative disconnection or member removal. Transport
    /// errors, an incomplete scan and missing scopes never prove archive.
    pub async fn binding(
        &self,
        workspace: WorkspaceId,
        owner: &str,
    ) -> Result<Option<Binding>, Unavailable> {
        let mut query = PageQuery {
            limit: Some(200),
            cursor: None,
        };
        let connection = loop {
            let page = self
                .client
                .list_runtime_connections(&self.runtime, &query)
                .await?;
            if let Some(row) = page.items.into_iter().find(|c| c.workspace_id == workspace) {
                if row.runtime_id != self.runtime {
                    return Err(Unavailable);
                }
                break row;
            }
            if !advance(&mut query, page.next_cursor)? {
                return Ok(None);
            }
        };
        let info = self.client.get_workspace(&workspace).await?;
        if info.id != workspace {
            return Err(Unavailable);
        }
        query.cursor = None;
        let member = loop {
            let page = self.client.list_members(&workspace, &query).await?;
            if let Some(row) = page
                .items
                .into_iter()
                .find(|m| m.subject == owner && m.active)
            {
                break row.id;
            }
            if !advance(&mut query, page.next_cursor)? {
                return Ok(None);
            }
        };
        let manage = connection.scopes.contains(&Scope::AgentsManage);
        let publish = manage
            && connection.scopes.contains(&Scope::WorkPerform)
            && connection.scopes.contains(&Scope::WorkCreate)
            && matches!(
                connection.delivery_state,
                DeliveryState::Healthy | DeliveryState::Retrying
            )
            && info.state == Lifecycle::Active
            && info.spend_unit == "credit";
        Ok(Some(Binding {
            workspace,
            member,
            manage,
            publish,
        }))
    }

    pub async fn put(
        &self,
        row: &Share,
        binding: &Binding,
        name: Option<&str>,
    ) -> Result<(String, bool), Unavailable> {
        if !binding.manage
            || (name.is_some() && !binding.publish)
            || binding.workspace.as_str() != row.workspace_id
            || self.runtime.as_str() != row.runtime_id
            || binding.member.as_str() != row.member_id
        {
            return Err(Unavailable);
        }
        let state = if name.is_some() {
            AgentState::Active
        } else {
            AgentState::Archived
        };
        let request = PutAgent {
            name: name.unwrap_or("Archived agent").to_owned(),
            description: if name.is_some() {
                "Personal NyxID agent".into()
            } else {
                String::new()
            },
            owner: NewAgentOwner::Person(row.user_id.clone()),
            access: Some(AgentAccess::Owner),
            state: Some(state),
            max_concurrent_runs: Some(ACTIVE_PER_AGENT),
            capabilities: vec![],
            skills: vec![],
            extensions: Default::default(),
            resources: if name.is_some() {
                vec![ResourceRef {
                    kind: "memory".into(),
                    name: "Memory".into(),
                    uri: format!("urn:uuid:{}", row.id),
                    version: None,
                }]
            } else {
                vec![]
            },
        };
        let agent = self
            .client
            .put_agent(&binding.workspace, &self.runtime, &row.agent_id, &request)
            .await?;
        if agent.runtime_id != self.runtime
            || agent.external_id != row.agent_id
            || agent.name != request.name
            || agent.owner != AgentOwner::Member(binding.member.clone())
            || agent.state != state
            || agent.access != AgentAccess::Owner
            || agent.max_concurrent_runs != ACTIVE_PER_AGENT
            || row
                .remote_id
                .as_deref()
                .is_some_and(|id| id != agent.id.as_str())
        {
            return Err(Unavailable);
        }
        Ok((agent.id.into(), agent.enabled))
    }
}

fn advance(query: &mut PageQuery, cursor: Option<String>) -> Result<bool, Unavailable> {
    let Some(cursor) = cursor else {
        return Ok(false);
    };
    if cursor.is_empty() || cursor.len() > 512 || query.cursor.as_ref() == Some(&cursor) {
        return Err(Unavailable);
    }
    query.cursor = Some(cursor);
    Ok(true)
}
