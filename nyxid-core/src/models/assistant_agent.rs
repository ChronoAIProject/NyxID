use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "assistant_agents";

/// Bounds for an agent's durable memory.
pub const MAX_MEMORY_NOTES: usize = 50;
pub const MAX_MEMORY_NOTE_CHARS: usize = 500;
pub const MAX_DISPLAY_NAME_CHARS: usize = 40;
pub const MAX_PERSONA_CHARS: usize = 2000;
pub const MAX_VOICE_INSTRUCTIONS_CHARS: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    /// The owner's single personal agent and chief of staff. Full access.
    Nyxbot,
    /// A persistent specialist created by the owner or by NyxBot. Acts only
    /// with its grants; when it lacks access it tells the person it works
    /// for, or NyxBot only for work NyxBot assigned or shares a group with.
    Specialist,
}

/// Authority granted to a specialist. Every thread key of the agent mirrors
/// these fields; they are re-applied at every turn start.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentGrants {
    /// Owner-visible `UserService` IDs.
    #[serde(default)]
    pub service_ids: Vec<String>,
    /// Platform catalog (`DownstreamService`) IDs.
    #[serde(default)]
    pub platform_service_ids: Vec<String>,
    /// Read-only NyxID account tools.
    #[serde(default)]
    pub account_read: bool,
}

/// What guests may do with one of a specialist's services. Operations the
/// owner put behind approval stay the owner's at every level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuestAccess {
    /// Reads only: an operation its stored catalog contract marks
    /// read-only, else GET, HEAD or OPTIONS.
    Read,
    /// Reads, creates and acts (GET, HEAD, OPTIONS, POST), never changes or
    /// removes what exists (PUT, PATCH, DELETE, or an operation its spec
    /// marks as deleting or replacing data). A compiled NyxID append-only
    /// attestation may permit a POST despite its destructive marker.
    #[default]
    Use,
    /// Everything the specialist may do with the service.
    All,
}

impl GuestAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Use => "use",
            Self::All => "all",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "read" => Some(Self::Read),
            "use" => Some(Self::Use),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

/// One thing the agent chose to remember. Agent-authored, bounded, never
/// secrets; shown to the owner, who can delete it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MemoryNote {
    pub id: String,
    pub text: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

/// Server-established model transport from an admitted owner turn. Digests
/// bind execution and request identity without retaining prompts or secrets.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerModelRoute {
    pub profile: String,
    pub catalog_service_id: String,
    pub connection_id: Option<String>,
    pub operation: String,
    pub execution: String,
}

/// A persistent NyxBot agent. Conversations are its threads (web chats and
/// channel chats); its identity, grants and memory are shared across them.
#[derive(Clone, Serialize, Deserialize)]
pub struct AssistantAgent {
    #[serde(rename = "_id")]
    pub id: String,
    /// Polymorphic owner: a person or organization User. Only specialists may be org-owned.
    pub user_id: String,
    pub kind: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_maintainer_user_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_user_ids: Option<Vec<String>>,
    #[serde(default)]
    pub org_access_revision: i64,
    #[serde(default)]
    pub org_use_revision: i64,
    #[serde(default)]
    pub org_maintain_revision: i64,
    /// Serializes a new personal specialist link with retirement.
    #[serde(default)]
    pub channel_link_revision: i64,
    /// Local discovery hint refreshed by Guild reconciliation. Never grants access.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coordinator_workspaces: Vec<String>,
    /// Display name. Specialists use a short unique slug-like name.
    pub name: String,
    /// A specialist's role and scope (bounded, shown to the owner).
    #[serde(default)]
    pub description: String,
    /// Optional specialty label for profile routing.
    #[serde(default)]
    pub specialty: Option<String>,
    #[serde(default)]
    pub grants: AgentGrants,
    /// What people other than the owner (guests in the chats a specialist
    /// answers) may do with each granted service, by service ID. A service
    /// without an entry uses [`GuestAccess::Use`]. Beside `grants`, not in it,
    /// so writers of `grants` that predate it never erase it.
    #[serde(default)]
    pub guest_access: BTreeMap<String, GuestAccess>,
    /// Stored beside grants so older grant writers cannot erase restrictions.
    #[serde(default)]
    pub operation_scopes: super::agent_operation_scope::OperationScopes,
    /// Guest-only intersection; an empty selection withholds a service. Old
    /// readers ignore these fields and still deserialize the unchanged level enum.
    #[serde(default)]
    pub guest_operation_scopes: super::agent_operation_scope::OperationScopes,
    #[serde(default)]
    pub guest_operation_scope_revisions: BTreeMap<String, i64>,
    /// Untrusted guidance; sibling fields survive older grant writers.
    #[serde(default)]
    pub skills: Vec<super::catalog_skill_revision::SkillReference>,
    #[serde(default)]
    pub skills_revision: i64,
    /// Own choices for built-in skills; absent keys inherit.
    #[serde(default)]
    pub system_skill_overrides: BTreeMap<String, bool>,
    #[serde(default)]
    pub skill_metadata: BTreeMap<String, AgentSkillMetadata>,
    #[serde(default)]
    pub skillsets: Vec<super::ornn_skillset::SkillsetReference>,
    #[serde(default)]
    pub skillset_metadata: BTreeMap<String, super::ornn_skillset::SkillsetMetadata>,
    /// Includes revisions for services returned to all operations.
    #[serde(default)]
    pub operation_scope_revisions: BTreeMap<String, i64>,
    /// Beside grants so older replicas rewriting service grants retain these.
    #[serde(default)]
    pub machine_node_ids: Vec<String>,
    #[serde(default)]
    pub machine_access: Option<Box<super::machine_access::Policy>>,
    #[serde(default)]
    pub saved_login_ids: Vec<String>,
    /// `user` or `nyxbot`.
    pub created_by: String,
    /// NyxAgent profile for new threads.
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_choice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub owner_model_route: Option<Box<OwnerModelRoute>>,
    /// Closed-reason notification timestamps; BSON datetimes, never guest text.
    #[serde(default)]
    pub guest_model_notices: std::collections::BTreeMap<String, bson::DateTime>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub guest_approval_refusals:
        BTreeMap<String, super::guest_approval_refusal::GuestApprovalRefusal>,
    /// Optional per-agent approval policy; absent inherits the owner's mode.
    #[serde(default)]
    pub access_mode_override: Option<super::assistant_settings::AccessMode>,
    /// Send one progress reply for channel turns needing external checks after five seconds.
    #[serde(default)]
    pub channel_checking_notice: bool,
    /// Where NyxID delivers this agent's events when no thread asked for them.
    #[serde(default)]
    pub home_conversation_id: Option<String>,
    #[serde(default)]
    pub memory: Vec<MemoryNote>,
    /// A friendly name the user chose ("Luna"); `name` stays the @handle.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Cosmetic configuration; absent derives a client-side default.
    #[serde(default)]
    pub avatar: Option<super::assistant_avatar::Avatar>,
    /// Personality and tone the user asked for. Style only, never authority.
    #[serde(default)]
    pub persona: Option<String>,
    /// Bot-level voice behavior and guidance for any connected service, shared
    /// by all voice clients. Never execution authority or a client binding.
    #[serde(default)]
    pub voice_instructions: Option<String>,
    /// Destroyed agents keep read-only threads and cannot act.
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub destroyed_at: Option<DateTime<Utc>>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentSkillMetadata {
    pub description: String,
    pub size_bytes: usize,
    /// Owner-selected files automatically supplied as untrusted turn context.
    #[serde(default)]
    pub preload_paths: Vec<String>,
    #[serde(default)]
    pub preload_bytes: usize,
}

impl AssistantAgent {
    pub fn member_use(&self, eligibility_revision: i64) -> super::org_membership::MemberUse {
        super::org_membership::MemberUse {
            org_use_revision: self.org_use_revision,
            eligibility_revision,
        }
    }

    pub fn is_nyxbot(&self) -> bool {
        self.kind == AgentKind::Nyxbot
    }
}

impl std::fmt::Debug for AssistantAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssistantAgent")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillSelection {
    pub expected_revision: i64,
    pub skills: Vec<super::catalog_skill_revision::SkillReference>,
}

impl std::fmt::Debug for SkillSelection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillSelection")
            .field("expected_revision", &self.expected_revision)
            .field("count", &self.skills.len())
            .finish_non_exhaustive()
    }
}
