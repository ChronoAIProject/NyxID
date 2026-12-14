use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestAssurance {
    ProviderVerified,
    Unverified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerAudience {
    Private,
    Shared,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestActor {
    pub id: String,
    pub assurance: GuestAssurance,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedAssignment {
    pub agent_id: String,
    pub settings_chat_id: String,
    pub settings_generation: i64,
    pub channel_generation: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_binding_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub followed_child_id: Option<String>,
}

impl std::fmt::Debug for HostedAssignment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostedAssignment([REDACTED])")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestTurn {
    pub bot_id: String,
    pub binding_id: String,
    pub platform: String,
    pub conversation_id: String,
    pub source_event_id: String,
    pub actor: GuestActor,
    pub audience: AnswerAudience,
    /// Positive authenticated shared-room evidence. Older Shared rows may have
    /// represented an unknown destination and cannot authorize a Sheets write.
    #[serde(default)]
    pub shared_room_verified: bool,
    pub policy_revision: i64,
    pub activation_epoch: i64,
    #[serde(default)]
    pub bot_revision: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta_grant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted_assignment: Option<HostedAssignment>,
}

use sha2::{Digest, Sha256};

pub const CONVERSATION_PREFIX: &str = "nyxag-";

pub fn digest(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hex::encode(hash.finalize())
}

pub fn event_identity(bot_id: &str, binding_id: &str, platform: &str, event_id: &str) -> String {
    digest(&[
        "channel-guest-event-v1",
        bot_id,
        binding_id,
        platform,
        event_id,
    ])
}

impl GuestTurn {
    // Unverified actors are event-scoped; the follow validator independently
    // binds the retained source sender and exact event delivery.
    pub fn matches_sender(&self, sender: &str) -> bool {
        let (scope, subject) = match self.actor.assurance {
            GuestAssurance::ProviderVerified => ("provider", sender),
            GuestAssurance::Unverified => ("event", self.source_event_id.as_str()),
        };
        let mut parts = vec![
            "channel-guest-actor-v1",
            self.bot_id.as_str(),
            self.binding_id.as_str(),
            self.platform.as_str(),
            scope,
            subject,
        ];
        parts.extend(self.meta_grant_id.as_deref());
        self.actor.id == digest(&parts)
    }

    pub fn allows_shared_sheets_write(&self) -> bool {
        self.shared_room_verified
            && self.audience == AnswerAudience::Shared
            && self.actor.assurance == GuestAssurance::ProviderVerified
    }

    pub fn hosted_conversation_id(&self) -> String {
        let audience = match self.audience {
            AnswerAudience::Private => "private",
            AnswerAudience::Shared => "shared",
        };
        let epoch = self.activation_epoch.to_string();
        let revision = self.bot_revision.to_string();
        let policy = self.policy_revision.to_string();
        let mut scope = vec![
            "channel-guest-session-v1",
            &self.bot_id,
            &self.binding_id,
            &self.platform,
            &self.conversation_id,
            &self.actor.id,
            audience,
            &epoch,
            &revision,
            &policy,
        ];
        if self.allows_shared_sheets_write() {
            scope.push("verified-shared-room-v1");
        }
        let settings_generation;
        let channel_generation;
        if let Some(assignment) = &self.hosted_assignment {
            settings_generation = assignment.settings_generation.to_string();
            channel_generation = assignment.channel_generation.to_string();
            scope.extend([
                "hosted-assignment-v1",
                assignment.agent_id.as_str(),
                assignment.settings_chat_id.as_str(),
                &settings_generation,
                &channel_generation,
            ]);
            scope.extend(assignment.org_binding_revision.as_deref());
            if let Some(child) = assignment.followed_child_id.as_deref() {
                scope.extend(["followed-child", child]);
            }
        }
        let hash = digest(&scope);
        format!("{CONVERSATION_PREFIX}{}", &hash[..32])
    }

    pub fn work_id(&self) -> String {
        event_identity(
            &self.bot_id,
            &self.binding_id,
            &self.platform,
            &self.source_event_id,
        )
    }
}

pub fn verified_room(
    bot: &str,
    binding: &str,
    platform: &str,
    conversation: &str,
    grant: Option<&str>,
) -> String {
    let mut room_scope = vec![
        "channel-guest-room-v1",
        bot,
        binding,
        platform,
        conversation,
    ];
    room_scope.extend(grant);
    digest(&room_scope)
}

impl GuestTurn {
    pub fn verified_room_id(&self) -> Option<String> {
        (self.actor.assurance == GuestAssurance::ProviderVerified
            && !self.conversation_id.is_empty())
        .then(|| {
            verified_room(
                &self.bot_id,
                &self.binding_id,
                &self.platform,
                &self.conversation_id,
                self.meta_grant_id.as_deref(),
            )
        })
    }
}
