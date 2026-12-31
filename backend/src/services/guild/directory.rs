//! The configured service account authenticates the runtime. Only the
//! workspace directory can establish membership for the consenting person.
#[cfg(test)]
mod kit;

use guild_client::{
    Client, Credential,
    contract::{
        common::{PageQuery, ResourceRef},
        ids::{AgentId, RuntimeId, WorkspaceId},
        org::{Lifecycle, Owner},
        runtime::{
            AgentAccess, AgentOwner, AgentState, Delivery, DeliveryState, NewAgentOwner, PutAgent,
            RuntimeVisibility, Scope, SkillRef,
        },
    },
};

use crate::{
    AppState,
    crypto::jwt,
    models::guild_share::{OwnerKind, Share},
    services::service_account_service,
};

use super::limits::DIRECTORY_TIMEOUT;

/// Do not propagate kit errors. They can include remote messages or URLs.
pub(super) enum DirectoryError {
    Unavailable,
    Retry(std::time::Duration),
    Refused,
}
pub(super) use DirectoryError::Unavailable;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use zeroize::Zeroizing;

pub(super) struct Token {
    account: String,
    secret: Zeroizing<String>,
    address: url::Url,
    runtime: RuntimeId,
    // Unauthenticated base client. Only the token generation owns the
    // verification result. Acting-As and run fences belong to each call.
    base: Client,
    verified: Arc<tokio::sync::OnceCell<tokio::time::Instant>>,
    // Only a query capability. Try the new shape again on token renewal.
    legacy_comments: Arc<AtomicBool>,
    bearer: Zeroizing<String>,
    principal: String,
    expires: i64,
    invalid: Arc<AtomicBool>,
}

pub(super) fn stopped_conflict(error: &guild_client::Error) -> bool {
    matches!(error, guild_client::Error::Refused(r)
        if r.problem.status == 409 && r.problem.code == guild_client::contract::error::ErrorCode::InvalidState
            && super::stopped(r.problem.conflict.as_ref(),r.problem.current.as_ref()))
}

#[derive(Clone)]
pub(super) struct Directory {
    pub(super) client: Client,
    pub(super) legacy_comments: Arc<AtomicBool>,
    runtime: RuntimeId,
    invalid: Arc<AtomicBool>,
}

pub(super) struct Binding {
    workspace: WorkspaceId,
    subject: String,
    pub owner: AgentOwner,
    pub names: super::owners::Names,
    pub info: guild_client::contract::org::Workspace,
    pub manage: bool,
    pub publish: bool,
    pub archive_only: bool,
    pub stopped: bool,
    pub member_revision: u64,
    pub connection_revision: u64,
}

impl Binding {
    pub fn matches(&self, share: &Share) -> bool {
        self.workspace.as_str() == share.workspace_id
            && self.subject == share.user_id
            && match (&self.owner, share.owner_kind()) {
                (AgentOwner::Member(id), OwnerKind::Person) => id.as_str() == share.member_id,
                (AgentOwner::Workspace, OwnerKind::Organization) => share.member_id.is_empty(),
                _ => false,
            }
    }
}

async fn credential(
    state: &AppState,
) -> Result<tokio::sync::MutexGuard<'_, Option<Token>>, DirectoryError> {
    let config = state.guild.as_ref().ok_or(Unavailable)?;
    let runtime = RuntimeId::try_from(config.runtime_id.clone()).map_err(|_| Unavailable)?;
    // Keep one connection pool across token renewals for this exact
    // configuration. Never send an existing bearer to a new address.
    let mut slot = config.token.lock().await;
    if slot.as_ref().is_some_and(|t| {
        t.account != config.service_account_id
            || t.secret.as_str() != config.service_account_secret.expose()
            || t.address != config.url
            || t.runtime != runtime
    }) {
        *slot = None;
    }
    if slot.as_ref().is_none_or(|t| {
        t.expires <= chrono::Utc::now().timestamp() + super::limits::TOKEN_MARGIN_SECONDS
            || t.invalid.load(Ordering::Acquire)
    }) {
        let base = match slot.take() {
            Some(t) => t.base,
            None => {
                let http = reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(DIRECTORY_TIMEOUT)
                    .build()
                    .map_err(|_| Unavailable)?;
                Client::new(http, config.url.as_str(), None)
            }
        };
        let mut retries = 0;
        let bearer = loop {
            match service_account_service::authenticate_client_credentials(
                &state.db,
                &state.config,
                &state.jwt_keys,
                &config.service_account_id,
                config.service_account_secret.expose(),
                None,
            )
            .await
            {
                Ok(issued) => break Zeroizing::new(issued.access_token),
                Err(crate::errors::AppError::Conflict(_)) if retries < 2 => {
                    let delay = (50 + u64::from(rand::random::<u8>())) << retries;
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                    retries += 1;
                }
                Err(_) => return Err(Unavailable),
            }
        };
        let claims =
            jwt::verify_token(&state.jwt_keys, &state.config, &bearer).map_err(|_| Unavailable)?;
        *slot = Some(Token {
            account: config.service_account_id.clone(),
            secret: Zeroizing::new(config.service_account_secret.expose().to_owned()),
            address: config.url.clone(),
            runtime: runtime.clone(),
            base,
            verified: Default::default(),
            legacy_comments: Default::default(),
            principal: claims.sub,
            expires: claims.exp - i64::from(rand::random::<u8>() % 15),
            bearer,
            invalid: Default::default(),
        });
    }
    Ok(slot)
}

pub(in crate::services) async fn directory_credential(
    state: &AppState,
) -> Option<(Zeroizing<String>, Arc<AtomicBool>)> {
    let slot = credential(state).await.ok()?;
    let token = slot.as_ref()?;
    Some((token.bearer.clone(), token.invalid.clone()))
}

pub(super) enum RegistrationState {
    Removed,
    Ended,
    Other,
}

impl Directory {
    pub async fn connect(state: &AppState) -> Result<Self, DirectoryError> {
        let mut slot = credential(state).await?;
        let runtime = slot.as_ref().ok_or(Unavailable)?.runtime.clone();
        let token = slot.as_mut().ok_or(Unavailable)?;
        if token
            .verified
            .get()
            .is_some_and(|at| at.elapsed() >= super::limits::RUNTIME_CHECK_INTERVAL)
        {
            token.verified = Default::default();
        }
        let principal = token.principal.clone();
        let invalid = token.invalid.clone();
        let verified = token.verified.clone();
        let legacy_comments = token.legacy_comments.clone();
        let client = token
            .base
            .with(Credential::Bearer(token.bearer.to_string()));
        drop(slot);
        let directory = Self {
            client: client.as_runtime(&runtime),
            legacy_comments,
            runtime: runtime.clone(),
            invalid,
        };
        // No token lock over I/O. Share only a successful handshake. The
        // service checks the current principal and connection on every
        // acting request. Never cache a workspace, agent, share or lease.
        verified
            .get_or_try_init(|| async {
                let me = client.get_me().await.map_err(|e| directory.rejected(&e))?;
                if me.person_present || me.subject != principal || !me.runtimes.contains(&runtime) {
                    return Err(Unavailable);
                }
                let info = client
                    .get_runtime(&runtime)
                    .await
                    .map_err(|e| directory.rejected(&e))?;
                if info.id != runtime
                    || info.principal.as_deref() != Some(principal.as_str())
                    || info.state != Lifecycle::Active
                    || info.visibility != RuntimeVisibility::Public
                    || !matches!(info.delivery, Delivery::Push { .. })
                {
                    return Err(Unavailable);
                }
                Ok(tokio::time::Instant::now())
            })
            .await?;
        if directory.invalid.load(Ordering::Acquire) {
            return Err(Unavailable);
        }
        Ok(directory)
    }

    pub(super) async fn resume_suspended(state: &AppState) -> Result<(), DirectoryError> {
        let directory = Self::connect(state).await?;
        let mut query = PageQuery {
            limit: Some(200),
            cursor: None,
        };
        let mut seen = std::collections::HashSet::new();
        loop {
            let page = directory
                .client
                .list_runtime_connections(&directory.runtime, &query)
                .await
                .map_err(|e| directory.rejected(&e))?;
            for c in page.items {
                if c.runtime_id != directory.runtime {
                    return Err(Unavailable);
                }
                if !matches!(c.delivery_state, DeliveryState::Suspended)
                    || !seen.insert(c.workspace_id.clone())
                {
                    continue;
                }
                if state.shutdown.is_draining() || state.pools.locally_stalled() {
                    return Ok(());
                }
                let key = uuid::Uuid::new_v4().to_string();
                let result = directory
                    .client
                    .resume_connection(&c.workspace_id, &directory.runtime, &key)
                    .await;
                if let Err(e) = result {
                    directory.rejected(&e);
                    tracing::warn!("Suspended workspace connection could not be resumed");
                } else {
                    tracing::warn!("Resumed a suspended workspace connection");
                }
            }
            if !advance(&mut query, page.next_cursor)? {
                return Ok(());
            }
        }
    }

    /// Minimum wait before replaying the same operation. A fresh credential
    /// can resolve a 401. An unreadable success may already have committed.
    /// The caller adds backoff and keeps the original idempotency key.
    pub(super) fn retry_after(&self, error: &guild_client::Error) -> Option<std::time::Duration> {
        if error.signed_out() {
            self.invalid.store(true, Ordering::Release);
            return Some(std::time::Duration::ZERO);
        }
        if matches!(error, guild_client::Error::Unreadable { .. }) {
            return Some(std::time::Duration::ZERO);
        }
        error.repeat()
    }

    pub(super) fn rejected(&self, error: &guild_client::Error) -> DirectoryError {
        self.retry_after(error)
            .map_or(DirectoryError::Refused, DirectoryError::Retry)
    }

    /// None is authoritative disconnection or personal member removal. Transport
    /// errors, an incomplete scan and missing scopes never prove archive.
    pub async fn binding(
        &self,
        workspace: WorkspaceId,
        subject: &str,
        kind: OwnerKind,
    ) -> Result<Option<Binding>, DirectoryError> {
        self.lookup(workspace, subject, kind, false).await
    }

    pub async fn lookup(
        &self,
        workspace: WorkspaceId,
        subject: &str,
        kind: OwnerKind,
        labels: bool,
    ) -> Result<Option<Binding>, DirectoryError> {
        self.scan(workspace, subject, kind, labels, None).await
    }

    // Only sync can see a changed owner for cleanup. Normal reads and
    // publication continue to require the workspace's exact organization.
    pub(super) async fn reconcile_binding(
        &self,
        workspace: WorkspaceId,
        row: &Share,
    ) -> Result<Option<Binding>, DirectoryError> {
        self.scan(workspace, &row.user_id, row.owner_kind(), false, Some(row))
            .await
    }

    async fn scan(
        &self,
        workspace: WorkspaceId,
        subject: &str,
        kind: OwnerKind,
        labels: bool,
        cleanup: Option<&Share>,
    ) -> Result<Option<Binding>, DirectoryError> {
        let mut query = PageQuery {
            limit: Some(200),
            cursor: None,
        };
        let connection = loop {
            let page = self
                .client
                .list_runtime_connections(&self.runtime, &query)
                .await
                .map_err(|e| self.rejected(&e))?;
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
        let info = self
            .client
            .get_workspace(&workspace)
            .await
            .map_err(|e| self.rejected(&e))?;
        if info.id != workspace {
            return Err(Unavailable);
        }
        let organization = kind == OwnerKind::Organization;
        let changed = organization
            && !matches!(&info.owner, Owner::Organization(id) if id == subject && !id.is_empty());
        if changed && !cleanup.is_some_and(|r| r.may_be_live) {
            return Err(Unavailable);
        }
        query.cursor = None;
        // Reuse the mandatory membership scan. Extra pages for labels
        // never affect authorization or turn a partial roster into a refusal.
        let mut names = super::owners::Names::default();
        let manage = connection.scopes.contains(&Scope::AgentsManage);
        let can_read = connection.scopes.contains(&Scope::WorkPerform)
            || connection.scopes.contains(&Scope::WorkspaceRead);
        let mut member = None;
        let mut member_revision = 0;
        let mut pages = 0;
        if !organization || labels {
            loop {
                let page = match self.client.list_members(&workspace, &query).await {
                    Ok(page) => page,
                    // This connection can retire our registration but cannot prove
                    // membership. Only the reconciler may use this cleanup path.
                    Err(e)
                        if manage
                            && !can_read
                            && cleanup.is_some()
                            && e.code()
                                == Some(guild_client::contract::error::ErrorCode::Forbidden) =>
                    {
                        let row = cleanup.ok_or(Unavailable)?;
                        if !row.may_be_live {
                            return Ok(None);
                        }
                        let id =
                            guild_client::contract::ids::MemberId::try_from(row.member_id.clone())
                                .map_err(|_| Unavailable)?;
                        member = Some((id, None));
                        break;
                    }
                    Err(e) if !organization && member.is_none() => return Err(self.rejected(&e)),
                    Err(_) => {
                        names = super::owners::Names::unavailable();
                        break;
                    }
                };
                pages += 1;
                for m in page.items.into_iter().filter(|m| m.active) {
                    if !organization && m.subject == subject && member.is_none() {
                        member_revision = m.revision.0;
                        member = Some((m.id.clone(), m.effective_role));
                    }
                    if labels && pages <= 3 {
                        names.add(m.id.as_str(), &m.display_name);
                    }
                }
                if (organization || member.is_some())
                    && (!labels || pages >= 3 || page.next_cursor.is_none())
                {
                    break;
                }
                match advance(&mut query, page.next_cursor) {
                    Ok(true) => (),
                    Ok(false) => return Ok(None),
                    Err(e) if !organization && member.is_none() => return Err(e),
                    Err(_) => {
                        names = super::owners::Names::unavailable();
                        break;
                    }
                }
            }
        }
        let (owner, may_publish) = if organization {
            (AgentOwner::Workspace, !changed)
        } else if let Some((member, role)) = member {
            (
                AgentOwner::Member(member),
                role.is_some_and(|r| r != guild_client::contract::org::Role::Viewer),
            )
        } else {
            return Ok(None);
        };
        let publish = may_publish
            && manage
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
            subject: if changed {
                String::new()
            } else {
                subject.to_owned()
            },
            owner,
            names,
            stopped: info.stopped.is_some(),
            member_revision,
            connection_revision: connection.revision.0,
            info,
            manage,
            archive_only: !can_read || !may_publish,
            publish,
        }))
    }

    /// Bind the review to this exact active membership and revision.
    pub async fn participant(
        &self,
        workspace: &WorkspaceId,
        actor: &str,
    ) -> Result<Option<String>, DirectoryError> {
        self.membership(workspace, |m| m.subject == actor, false)
            .await
    }

    pub(super) async fn membership(
        &self,
        workspace: &WorkspaceId,
        matches: impl Fn(&guild_client::contract::org::Member) -> bool,
        read_only: bool,
    ) -> Result<Option<String>, DirectoryError> {
        let mut query = PageQuery {
            limit: Some(200),
            cursor: None,
        };
        loop {
            let page = self
                .client
                .list_members(workspace, &query)
                .await
                .map_err(|e| self.rejected(&e))?;
            if let Some(row) = page.items.into_iter().find(|m| m.active && matches(m)) {
                if row.effective_role.is_none_or(|role| {
                    !read_only && role == guild_client::contract::org::Role::Viewer
                }) {
                    return Ok(None);
                }
                let key = serde_json::to_string(&(workspace, &row.id, row.revision))
                    .map_err(|_| Unavailable)?;
                return Ok(Some(super::routing::digest(&key)));
            }
            if !advance(&mut query, page.next_cursor)? {
                return Ok(None);
            }
        }
    }

    pub async fn stopped(&self, workspace: &WorkspaceId) -> Result<bool, DirectoryError> {
        let info = self
            .client
            .get_workspace(workspace)
            .await
            .map_err(|e| self.rejected(&e))?;
        if &info.id != workspace {
            return Err(Unavailable);
        }
        Ok(info.stopped.is_some())
    }

    /// Whether the workspace archived a registration that it had confirmed
    /// for the current choice. A refused read proves nothing.
    pub async fn registration_state(
        &self,
        row: &Share,
        workspace: &WorkspaceId,
    ) -> Result<RegistrationState, DirectoryError> {
        let Some(id) = row.remote_id.clone().filter(|_| {
            row.may_be_live
                && match &row.organization {
                    Some(consent) => {
                        consent.publication_id.is_some()
                            && row.observed_publication == consent.publication_id
                    }
                    None => {
                        row.observed_generation == Some(row.generation)
                            || (row.pending_request.is_some()
                                && row.observed_generation == Some(row.generation - 1))
                    }
                }
        }) else {
            return Ok(RegistrationState::Other);
        };
        let id = AgentId::try_from(id).map_err(|_| Unavailable)?;
        match self
            .client
            .get_agent(workspace, &id, &Default::default())
            .await
        {
            Ok(agent)
                if agent.id == id
                    && agent.runtime_id == self.runtime
                    && agent.external_id == row.agent_id
                    && agent.state == AgentState::Archived =>
            {
                Ok(if agent.removed.is_some() {
                    RegistrationState::Removed
                } else {
                    RegistrationState::Ended
                })
            }
            Ok(_) => Ok(RegistrationState::Other),
            Err(e) => match self.rejected(&e) {
                DirectoryError::Refused => Ok(RegistrationState::Other),
                retry => Err(retry),
            },
        }
    }

    pub async fn archive(&self, row: &Share, binding: &Binding) -> Result<(), DirectoryError> {
        let departed = !row.desired
            && row.organization.is_none()
            && matches!(binding.owner, AgentOwner::Member(_))
            && binding.workspace.as_str() == row.workspace_id
            && binding.subject == row.user_id;
        let transferred = row.organization.is_some()
            && row.may_be_live
            && binding.workspace.as_str() == row.workspace_id
            && binding.subject.is_empty()
            && matches!(binding.owner, AgentOwner::Workspace);
        if !binding.manage
            || self.runtime.as_str() != row.runtime_id
            || !(binding.matches(row) || departed || transferred)
        {
            return Err(Unavailable);
        }
        self.client
            .archive_agent(&binding.workspace, &self.runtime, &row.agent_id)
            .await
            .map_err(|e| self.rejected(&e))
    }

    pub async fn put(
        &self,
        row: &Share,
        binding: &Binding,
        card: Option<&super::card::Card>,
        values: bool,
        open_goals: u32,
    ) -> Result<(String, AgentState, bool), DirectoryError> {
        if !binding.manage
            || (card.is_some()
                && (!binding.publish
                    || binding.stopped
                    || !row.desired
                    || row
                        .organization
                        .as_ref()
                        .is_some_and(|c| c.requires_confirmation)))
            || self.runtime.as_str() != row.runtime_id
            || !binding.matches(row)
        {
            return Err(Unavailable);
        }
        let state = if card.is_some() {
            AgentState::Active
        } else {
            AgentState::Archived
        };
        let request = PutAgent {
            takes_work: None,
            scopes: None,
            name: card.map_or("Archived agent", |c| &c.name).to_owned(),
            description: card.map_or_else(String::new, |c| c.description.clone()),
            owner: match binding.owner {
                AgentOwner::Workspace => NewAgentOwner::Workspace,
                AgentOwner::Member(_) => NewAgentOwner::Person(row.user_id.clone()),
            },
            access: Some(if card.is_some() {
                super::assignment::remote(row.access)
            } else {
                AgentAccess::Owner
            }),
            state: Some(state),
            max_concurrent_runs: Some(open_goals),
            supports: if values && card.is_some() {
                vec![guild_client::contract::values::EXPECTED_VALUES.into()]
            } else {
                vec![]
            },
            capabilities: vec![],
            model: card.and_then(|c| c.model.clone()),
            skills: card
                .into_iter()
                .flat_map(|c| &c.skills)
                .map(|name| SkillRef {
                    name: name.clone(),
                    uri: None,
                    version: None,
                })
                .collect(),
            extensions: Default::default(),
            resources: if card.is_some() && row.organization.is_none() {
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
            .await
            .map_err(|e| self.rejected(&e))?;
        if agent.runtime_id != self.runtime
            || agent.external_id != row.agent_id
            || agent.name != request.name
            || agent.description != request.description
            || agent.model != request.model
            || agent.skills != request.skills
            || agent.supports != request.supports
            || agent.owner != binding.owner
            || (agent.state != state
                && !(agent.state == AgentState::Archived
                    && agent
                        .removed
                        .as_ref()
                        .is_some_and(|r| r.on_restore == state)))
            || Some(agent.access) != request.access
            || Some(agent.max_concurrent_runs) != request.max_concurrent_runs
            || row
                .remote_id
                .as_deref()
                .is_some_and(|id| id != agent.id.as_str())
        {
            return Err(Unavailable);
        }
        Ok((agent.id.into(), agent.state, agent.enabled))
    }
}

fn advance(query: &mut PageQuery, cursor: Option<String>) -> Result<bool, DirectoryError> {
    let Some(cursor) = cursor else {
        return Ok(false);
    };
    if cursor.is_empty() || cursor.len() > 512 || query.cursor.as_ref() == Some(&cursor) {
        return Err(Unavailable);
    }
    query.cursor = Some(cursor);
    Ok(true)
}

// Only supplement a redacted per-agent row that the person has already
// read. Never return the service account's report, cursor or totals.
pub(crate) async fn agent_spend(
    state: &AppState,
    actor: &str,
    workspace: &WorkspaceId,
    query: &guild_client::contract::usage::UsageQuery,
    rows: &mut [serde_json::Value],
) -> crate::errors::AppResult<()> {
    use crate::models::guild_share;
    use futures::TryStreamExt;
    use guild_client::contract::{ids::AgentId, usage::UsageBy};
    use mongodb::bson::doc;
    let Some(runtime) = state.guild.as_ref() else {
        return Ok(());
    };
    if query.by != UsageBy::Agent || query.id.is_some() {
        return Ok(());
    }
    let ids = rows
        .iter()
        .filter(|r| r["spend_micros"].is_null())
        .filter_map(|r| r["id"].as_str())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return Ok(());
    }
    let mut shares=state.db.collection::<Share>(guild_share::COLLECTION_NAME)
        .find(doc!{"runtime_id":&runtime.runtime_id,"workspace_id":workspace.as_str(),"remote_id":{"$in":ids},"organization":{"$type":"object"}}).await?;
    // All supplemental lookups share one page deadline. A failed or slow
    // lookup leaves the amount hidden in the original person report.
    let deadline = tokio::time::Instant::now() + DIRECTORY_TIMEOUT;
    while let Some(share) = shares.try_next().await? {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        let Some(remote) = &share.remote_id else {
            continue;
        };
        let Ok(agent) = AgentId::try_from(remote.clone()) else {
            continue;
        };
        let Some(row) = rows.iter_mut().find(|r| r["id"] == *remote) else {
            continue;
        };
        let eligible = || async {
            super::registration::actor_enabled(&state.db, actor)
                .await
                .unwrap_or(false)
                && super::registration::manager(&state.db, actor, &share.agent_id)
                    .await
                    .is_ok_and(|(a, _)| a.user_id == share.user_id)
        };
        if !eligible().await {
            continue;
        }
        let read = async {
            let directory = Directory::connect(state).await.ok()?;
            let binding = directory
                .binding(workspace.clone(), &share.user_id, OwnerKind::Organization)
                .await
                .ok()??;
            if !binding.matches(&share) {
                return None;
            }
            directory
                .membership(workspace, |m| m.subject == actor, true)
                .await
                .ok()??;
            let current = directory
                .client
                .get_agent(workspace, &agent, &Default::default())
                .await
                .ok()?;
            if current.id != agent
                || current.owner != AgentOwner::Workspace
                || current.runtime_id.as_str() != share.runtime_id
                || current.external_id != share.agent_id
            {
                return None;
            }
            let mut exact = guild_client::contract::usage::UsageQuery {
                id: Some(remote.clone()),
                cursor: None,
                limit: Some(1),
                ..query.clone()
            };
            let mut result = None;
            let mut positions = std::collections::HashSet::new();
            loop {
                let mut page = directory.client.get_usage(workspace, &exact).await.ok()?;
                if !page.items.is_empty() {
                    if result.is_some() || page.items.len() != 1 {
                        return None;
                    }
                    result = page.items.pop();
                }
                let Some(next) = page.next_cursor else { break };
                if next.is_empty() || next.len() > 512 || !positions.insert(next.clone()) {
                    return None;
                }
                exact.cursor = Some(next);
            }
            let one = result?;
            if one.id != *remote
                || row["runs"].as_str()?.parse().ok() != Some(one.runs)
                || row["runs_of_unknown_cost"].as_str()?.parse().ok()
                    != Some(one.runs_of_unknown_cost)
            {
                return None;
            }
            directory
                .membership(workspace, |m| m.subject == actor, true)
                .await
                .ok()??;
            one.spend_micros
        };
        if let Ok(Some(amount)) = tokio::time::timeout_at(deadline, Box::pin(read)).await
            && eligible().await
        {
            row["spend_micros"] = serde_json::json!(amount.to_string());
        }
    }
    Ok(())
}
