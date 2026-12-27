//! Explanations for the person who owns a share. These never grant tool access.
use super::{directory::Directory, limits, registration};
use crate::{
    AppState,
    models::guild_share::{self, OwnerKind, Share, Status},
};
use futures::TryStreamExt;
use guild_client::contract::{ids::WorkspaceId, org::Lifecycle};
use mongodb::bson::doc;
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    Reconnect,
    Confirmation,
    Administrator,
    Membership,
    Viewer,
    Permission,
    Stopped,
    Archived,
    Disabled,
    Pending,
    Unavailable,
}
impl Reason {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Administrator => "An organization administrator must approve this change.",
            Self::Confirmation => {
                "An organization administrator needs to confirm this agent’s settings."
            }
            Self::Reconnect => {
                "This agent is no longer connected to this workspace. Reconnect it to continue."
            }
            Self::Membership => {
                "You don’t have an active membership here. Ask a workspace administrator to restore access."
            }
            Self::Viewer => {
                "You can only view this workspace. Your shared agents can work again when you become a member."
            }
            Self::Permission => {
                "You can’t share agents here. Ask a workspace administrator to allow it."
            }
            Self::Stopped => "This workspace is stopped. No changes are possible until it resumes.",
            Self::Archived => "This workspace is archived. No changes are possible.",
            Self::Disabled => {
                "This agent is disabled here. Ask a workspace administrator to enable it."
            }
            Self::Pending => "The workspace hasn’t confirmed this agent yet. NyxID will retry.",
            Self::Unavailable => "NyxID couldn’t check sharing. Try again later.",
        }
    }
}

// One runtime lookup for all this person's agents on the board.
pub(crate) struct Check {
    member: Option<String>,
    runtime: String,
    publish: bool,
}
impl Check {
    async fn load(state: &AppState, actor: &str, share: &Share) -> Result<Self, Reason> {
        let cfg = state.guild.as_ref().ok_or(Reason::Unavailable)?;
        let id =
            WorkspaceId::try_from(share.workspace_id.clone()).map_err(|_| Reason::Unavailable)?;
        let b = tokio::time::timeout(limits::DIRECTORY_TIMEOUT, async {
            let directory = Directory::connect(state).await?;
            let binding = directory
                .binding(id.clone(), &share.user_id, share.owner_kind())
                .await?;
            if share.organization.is_some() && directory.participant(&id, actor).await?.is_none() {
                return Ok(None);
            }
            Ok::<_, super::directory::DirectoryError>(binding)
        })
        .await
        .map_err(|_| Reason::Unavailable)?
        .map_err(|_| Reason::Unavailable)?
        .ok_or(Reason::Permission)?;
        if b.stopped {
            return Err(Reason::Stopped);
        }
        if b.info.state != Lifecycle::Active {
            return Err(Reason::Archived);
        }
        use guild_client::contract::runtime::AgentOwner;
        let member = match (b.owner, share.owner_kind()) {
            (AgentOwner::Member(id), OwnerKind::Person) if actor == share.user_id => {
                Some(id.into())
            }
            (AgentOwner::Workspace, OwnerKind::Organization) => None,
            _ => return Err(Reason::Permission),
        };
        Ok(Self {
            member,
            runtime: cfg.runtime_id.clone(),
            publish: b.publish,
        })
    }
    pub(crate) fn reason(&self, s: &Share) -> Option<Reason> {
        if self.runtime != s.runtime_id || !self.publish {
            return Some(Reason::Permission);
        }
        if s.status == Status::Disabled {
            return Some(Reason::Disabled);
        }
        if s.organization
            .as_ref()
            .is_some_and(|c| c.requires_confirmation)
            && s.ended_generation != Some(s.generation)
        {
            return Some(Reason::Confirmation);
        }
        if s.member_id != self.member.as_deref().unwrap_or_default()
            || s.status == Status::Blocked
            || s.ended_generation == Some(s.generation)
        {
            return Some(Reason::Reconnect);
        }
        match s.status {
            Status::Active
                if s.observed_generation == Some(s.generation) && s.remote_id.is_some() =>
            {
                None
            }
            Status::Pending | Status::Retrying => Some(Reason::Pending),
            _ => Some(Reason::Unavailable),
        }
    }
}

/// The directory of the signed-in person also applies the organization's
/// role ceiling. A retained membership in a runtime roster alone is not proof.
pub(crate) async fn check(
    state: &AppState,
    actor: &str,
    s: &Share,
    place: &Value,
) -> Result<Check, Reason> {
    if place["state"] == "archived" {
        return Err(Reason::Archived);
    }
    if place["entered"] != true {
        return Err(Reason::Membership);
    }
    if s.organization.is_some()
        && (place["owner"]["type"] != "organization" || place["owner"]["id"] != s.user_id)
    {
        return Err(Reason::Permission);
    }
    if place["role"] == "viewer" {
        return Err(Reason::Viewer);
    }
    Check::load(state, actor, s).await
}

pub(crate) async fn explain(
    state: &AppState,
    actor: &str,
    s: &Share,
    place: &Value,
) -> Option<Reason> {
    match check(state, actor, s, place).await {
        Err(reason) => Some(reason),
        Ok(check) => check.reason(s),
    }
}

pub(crate) async fn board(
    state: &AppState,
    owner: &str,
    workspace: &str,
) -> crate::errors::AppResult<Vec<Value>> {
    let mut issues = vec![];
    if state.guild.is_none() || !registration::enabled(&state.db, owner).await? {
        return Ok(issues);
    }
    let rows: Vec<Share> = state
        .db
        .collection(guild_share::COLLECTION_NAME)
        .find(doc! {"user_id":owner,"workspace_id":workspace,"organization":null,"desired":true})
        .limit(100)
        .await?
        .try_collect()
        .await?;
    if rows.is_empty() {
        return Ok(issues);
    }
    // A slow runtime must not hold up the work page.
    let check = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        Check::load(state, owner, &rows[0]),
    )
    .await
    .unwrap_or(Err(Reason::Unavailable));
    let names = registration::eligible_names(&state.db, &rows).await?;
    for s in rows {
        let reason = match &check {
            Ok(c) => c.reason(&s),
            Err(e) => Some(*e),
        };
        if let Some(reason) = reason
            && let Some(name) = names.get(&(s.user_id, s.agent_id.clone()))
        {
            issues.push(json!({"agent_id":s.agent_id,"name":name,"reason":reason,"generation":s.generation}));
        }
    }
    Ok(issues)
}

// Called only for the organization on an authorized workspace detail read.
// Do not disclose local agent IDs to people who cannot manage those agents.
pub(crate) async fn organization_issues(
    state: &AppState,
    actor: &str,
    workspace: &str,
    org: &str,
) -> crate::errors::AppResult<Vec<Value>> {
    let db = &state.db;
    let Some(cfg) = &state.guild else {
        return Ok(vec![]);
    };
    if !registration::actor_enabled(db, actor).await?
        || !super::organization::enabled(db, org, &cfg.runtime_id).await?
    {
        return Ok(vec![]);
    }
    let rows: Vec<Share> = db.collection(guild_share::COLLECTION_NAME)
        .find(doc!{"runtime_id":&cfg.runtime_id,"workspace_id":workspace,"user_id":org,"desired":true,
            "organization":{"$type":"object"},"$or":[{"status":"blocked"},{"organization.requires_confirmation":true}]})
        .limit(100).await?.try_collect().await?;
    let mut issues = vec![];
    let org_name = super::owners::visible_organization(db, actor, org).await;
    let check = tokio::sync::OnceCell::new();
    for s in rows {
        let Some((agent, policy)) = registration::governance::draft(db, actor, &s.agent_id).await?
        else {
            continue;
        };
        if policy.id != org {
            continue;
        }
        let reason = if policy.can_publish {
            match check.get_or_init(|| Check::load(state, actor, &s)).await {
                Ok(c) => c.reason(&s).unwrap_or(Reason::Unavailable),
                Err(e) => *e,
            }
        } else {
            Reason::Administrator
        };
        issues.push(json!({"agent_id":s.agent_id,"organization_id":org,"belongs_to":org_name,"name":agent.name,"generation":s.generation,"reason":reason}));
    }
    Ok(issues)
}
