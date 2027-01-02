//! One owner's independent choice per agent and workspace. No remote credentials.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "guild_shares";

#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Tools {
    #[default]
    Off,
    Read,
    ReadAndCreate,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Active,
    Disabled,
    Paused,
    Blocked,
    Retrying,
    Archiving,
    Archived,
}

/// Who can start this particular agent in this workspace. Independent
/// from tool grants and the owner's permission mode.
#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Assignment {
    #[default]
    Owner,
    Department,
    Workspace,
}

/// The owner ID stays in user_id. A receipt carries the kind of the share
/// that produced it, even after retirement or transfer of the specialist.
#[derive(Clone, Copy, Default, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerKind {
    #[default]
    Person,
    Organization,
}

impl OwnerKind {
    pub fn is_person(&self) -> bool {
        *self == Self::Person
    }
}

/// The public model selection and the exact transport approved at publication.
/// No provider secrets or request data belong in this binding.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelRoute {
    pub profile: String,
    pub catalog: String,
    pub slug: String,
    pub connection: Option<String>,
    pub credential: super::usage_meter::CredentialClass,
    pub binding: String,
}

/// An administrator confirms this destination independently of direct chat.
/// The publisher's identity is audit evidence only.
#[derive(Clone, Serialize, Deserialize)]
pub struct OrganizationConsent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_route: Option<ModelRoute>,
    pub mode: super::assistant_settings::AccessMode,
    /// Narrowing by an administrator requires fresh consent. Removing a
    /// departing member from a list does not revoke the organization grant.
    pub requires_confirmation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_digest: Option<String>,
    /// The server issues this receipt only for explicit administrator consent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication_id: Option<String>,
    /// Exact public pins confirmed for this particular publication.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub public_skills: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PendingRequest {
    pub id: String,
    pub deadline: bson::DateTime,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Share {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_request: Option<PendingRequest>,
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub agent_id: String,
    pub runtime_id: String,
    pub workspace_id: String,
    /// Old readers require a string. Empty means no member and cannot
    /// parse as a remote member ID. Only organization shares permit it.
    pub member_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<OrganizationConsent>,
    #[serde(default)]
    pub remote_id: Option<String>,
    #[serde(default)]
    pub desired: bool,
    #[serde(default)]
    pub tools: Tools,
    #[serde(default)]
    pub access: Assignment,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub show_skills: bool,
    #[serde(default)]
    pub show_model: bool,
    pub generation: i64,
    #[serde(default)]
    pub sync_revision: i64,
    #[serde(default)]
    pub observed_generation: Option<i64>,
    /// A maintainer can narrow settings within the same administrator decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_publication: Option<String>,
    /// Last generation outside the current registration, or the current
    /// generation if the workspace ended it and the owner has not republished.
    #[serde(default)]
    pub ended_generation: Option<i64>,
    /// Digest of the disclosed directory fields, for missed updates.
    #[serde(default)]
    pub handle_hash: Option<String>,
    pub status: Status,
    /// Set durably before a publish. Even a lost reply requires archive.
    pub may_be_live: bool,
    #[serde(default)]
    pub lease_id: Option<String>,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub lease_until: Option<DateTime<Utc>>,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub due_at: Option<DateTime<Utc>>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

impl Share {
    /// A pending personal edit can keep existing work waiting on the last
    /// confirmed registration. Starting work still requires active status.
    pub fn continues_registration(&self) -> bool {
        self.observed_generation == Some(self.generation)
            || (self.organization.is_none()
                && self.pending_request.is_some()
                && matches!(self.status, Status::Pending | Status::Retrying)
                && self.ended_generation != Some(self.generation)
                && self
                    .observed_generation
                    .is_some_and(|n| n.checked_add(1) == Some(self.generation)))
    }

    pub fn owner_kind(&self) -> OwnerKind {
        match self.organization {
            Some(_) => OwnerKind::Organization,
            None => OwnerKind::Person,
        }
    }
}
