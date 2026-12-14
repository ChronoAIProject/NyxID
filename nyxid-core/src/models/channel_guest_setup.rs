use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::channel_guest_access::AnswerAudience;
use super::channel_guest_policy::GuestDataRule;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SetupAudience {
    OwnerOnly,
    Selected { guest_ids: Vec<String> },
    ChannelPolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillDeclaration {
    pub version: u8,
    pub skill_id: String,
    pub skill_revision: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillDeclarationFile {
    pub version: u8,
    pub rules: Vec<GuestDataRule>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupConfiguration {
    pub audience: Option<SetupAudience>,
    #[serde(default)]
    pub rules: Vec<GuestDataRule>,
    #[serde(default)]
    pub declarations: Vec<SkillDeclaration>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PreparedSetup {
    pub draft_revision: i64,
    pub maintainer_id: String,
    pub ownership_version: i64,
    pub skill_rules: Vec<GuestDataRule>,
    pub skill_selection: Option<PreparedSelection>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct GuestSetup {
    #[serde(rename = "_id")]
    pub bot_id: String,
    pub owner_id: String,
    pub revision: i64,
    pub draft: Option<SetupConfiguration>,
    #[serde(default)]
    pub prepared: Option<PreparedSetup>,
    #[serde(default)]
    pub pending_activation: bool,
    pub applied: Option<SetupConfiguration>,
    pub applied_agent_id: Option<String>,
    pub applied_binding_id: Option<String>,
    pub policy_revision: i64,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

impl GuestSetup {
    pub const COLLECTION_NAME: &'static str = "channel_guest_setup";
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    pub skill_id: String,
    pub audiences: Vec<AnswerAudience>,
    pub all_requests_approved: bool,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Selection {
    pub revision: i64,
    pub skills_revision: i64,
    pub bot_owner: String,
    #[serde(default)]
    pub bot_ownership_version: i64,
    pub binding_id: String,
    pub agent_id: String,
    pub maintainer: String,
    pub attachments: Vec<Attachment>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedOverride {
    pub agent_id: String,
    pub skills_revision: i64,
    pub maintain_revision: i64,
    pub chat_id: String,
    pub binding_generation: i64,
}

/// Server-observed binding and rights attached to a maintainer's staged choice.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedSelection {
    pub bot_id: String,
    pub expected_revision: i64,
    pub agent_owner: String,
    pub maintain_revision: i64,
    pub binding_agent: Option<String>,
    pub binding_owner: String,
    pub binding_org_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<PreparedOverride>,
    pub selection: Selection,
}
