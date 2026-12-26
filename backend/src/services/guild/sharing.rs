//! Explanations for the person who owns a share. These never grant tool access.
use super::{directory::Directory, limits, registration};
use crate::{
    AppState,
    models::guild_share::{self, Share, Status},
};
use futures::TryStreamExt;
use guild_client::contract::{ids::WorkspaceId, org::Lifecycle};
use mongodb::bson::doc;
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    Reconnect,
    Membership,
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
            Self::Reconnect => {
                "This agent is no longer connected to this workspace. Reconnect it to continue."
            }
            Self::Membership => {
                "You don’t have an active membership here. Ask a workspace administrator to restore access."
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
    member: String,
    runtime: String,
    publish: bool,
}
impl Check {
    async fn load(state: &AppState, owner: &str, workspace: &str) -> Result<Self, Reason> {
        let cfg = state.guild.as_ref().ok_or(Reason::Unavailable)?;
        let id = WorkspaceId::try_from(workspace.to_owned()).map_err(|_| Reason::Unavailable)?;
        let b = tokio::time::timeout(limits::DIRECTORY_TIMEOUT, async {
            Directory::connect(state)
                .await?
                .binding(id, owner, crate::models::guild_share::OwnerKind::Person)
                .await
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
        let guild_client::contract::runtime::AgentOwner::Member(member) = b.owner else {
            return Err(Reason::Permission);
        };
        Ok(Self {
            member: member.into(),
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
        if s.member_id != self.member || s.status == Status::Blocked {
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
pub(crate) async fn check(state: &AppState, s: &Share, place: &Value) -> Result<Check, Reason> {
    if place["state"] == "archived" {
        return Err(Reason::Archived);
    }
    if place["entered"] != true {
        return Err(Reason::Membership);
    }
    let check = Check::load(state, &s.user_id, &s.workspace_id).await?;
    if place["role"] == "viewer" {
        return Err(Reason::Permission);
    }
    Ok(check)
}

pub(crate) async fn explain(state: &AppState, s: &Share, place: &Value) -> Option<Reason> {
    match check(state, s, place).await {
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
        .find(doc! {"user_id":owner,"workspace_id":workspace,"desired":true})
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
        Check::load(state, owner, workspace),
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
