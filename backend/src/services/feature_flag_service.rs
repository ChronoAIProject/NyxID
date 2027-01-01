//! Feature flags (platform-admin managed).
//!
//! Code-declared flags and runtime-created flags share rollout resolution:
//! code default -> global -> org -> legacy role -> org user -> platform user.
//! An explicit disable wins ties between matching org memberships.
//! Feature flag operators manage their own runtime definitions; feature flag
//! admins manage every flag. Creator identity is separate from editable metadata.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures::TryStreamExt;
use mongodb::bson::{self, doc};
#[cfg(test)]
use mongodb::options::{FindOneAndUpdateOptions, ReturnDocument};
#[cfg(test)]
use uuid::Uuid;

use crate::errors::{AppError, AppResult};
use crate::models::feature_flag_definition::{
    COLLECTION_NAME as DEFINITIONS, FeatureFlagDefinition,
};
use crate::models::feature_flag_metadata::{
    COLLECTION_NAME as METADATA_COLLECTION, FeatureFlagMetadata,
};
use crate::models::feature_flag_override::{COLLECTION_NAME, FeatureFlagOverride, FlagTargetKind};
use crate::models::org_membership::OrgRole;
use crate::models::user::{COLLECTION_NAME as USERS, User};
use crate::services::org_service;

// ─────────────────────────────────────────────────────────────────────────────
// Registry (source of truth — declared in code)
// ─────────────────────────────────────────────────────────────────────────────

/// A feature flag definition. `default_enabled` is the value used when no
/// override applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeatureFlagDef {
    pub key: &'static str,
    pub description: &'static str,
    pub default_enabled: bool,
}

/// The known feature flags. Keys are stable identifiers referenced by both the
/// backend and `frontend/src/lib/feature-flags.ts`.
///
const AI_ASSISTANT_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: "experimental:ai-assistant",
    description: "AI Assistant chat surface (mock-data preview).",
    default_enabled: false,
};

/// Staged rollout for usage billing: only flagged owners are charged and see
/// the billing surface, even when `BILLING_ENABLED` and Lago are configured.
/// Off by default so charging can be piloted on a staff-selected org cohort.
pub const BILLING_FLAG_KEY: &str = "experimental:billing";
const CLAIMS_REFILLS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: super::billing::offers::FLAG,
    description: "Enable credit offers and claims on compatible billing servers.",
    default_enabled: false,
};
const ORG_CREDIT_FUNDING_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: super::billing::transfers::FLAG,
    description: "Enable personal-to-organization credit contributions and linked funding.",
    default_enabled: false,
};

#[cfg(not(test))]
const BILLING_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: BILLING_FLAG_KEY,
    description: "Usage billing and wallet charging (staged rollout).",
    default_enabled: false,
};

/// Test builds default the billing flag ON: the billing suites assume
/// charging is active, and the disabled path is exercised explicitly through
/// override rows.
#[cfg(test)]
const BILLING_FLAG_TEST: FeatureFlagDef = FeatureFlagDef {
    key: BILLING_FLAG_KEY,
    description: "Usage billing and wallet charging (staged rollout).",
    default_enabled: true,
};

/// Per-person rollout for CMA's prepaid Sandbox allocation billing. This is
/// deliberately separate from the general billing flag so operators can
/// enable CMA for a pilot owner independently of other metered traffic.
/// This is the sole CMA rollout gate for new Sandbox coverage; it resolves
/// global, matching organization, then personal overrides.
pub const CMA_SANDBOX_BILLING_FLAG_KEY: &str = "experimental:cma-sandbox-billing";

const CMA_SANDBOX_BILLING_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: CMA_SANDBOX_BILLING_FLAG_KEY,
    description: "Enable prepaid CMA Sandbox allocation billing for the selected global, organization, or personal rollout audience.",
    default_enabled: false,
};

/// Lago plan writes are shared across owners and have an independent runtime gate.
pub const CMA_SANDBOX_RATE_SYNC_FLAG_KEY: &str = "experimental:cma-sandbox-rate-sync";
const CMA_SANDBOX_RATE_SYNC_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: CMA_SANDBOX_RATE_SYNC_FLAG_KEY,
    description: "Synchronize CMA Sandbox rate cards to Lago (global only). Disabling preserves existing rates and does not change billing admission gates.",
    default_enabled: true,
};

pub const CRASH_REPORTS_FLAG_KEY: &str = "diagnostics:crash-reports";
const CRASH_REPORTS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: CRASH_REPORTS_FLAG_KEY,
    description: "Enable policy-2 crash diagnostics for the acting person.",
    default_enabled: false,
};

/// Acting-person rollout for connected-service health and readiness monitoring.
pub const SERVICE_MONITORING_FLAG_KEY: &str = "services:monitoring";
const SERVICE_MONITORING_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: SERVICE_MONITORING_FLAG_KEY,
    description: "Enable connected-service monitoring status, configuration and explicit checks through chrono-probe for the acting person.",
    default_enabled: false,
};

/// Operator-selected engine for the human assistant surface. The backend
/// direct routes enforce this independently of the frontend selection.
pub const DIRECT_CHAT_ENGINE_FLAG_KEY: &str = "experimental:direct-chat-engine";

const DIRECT_CHAT_ENGINE_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: DIRECT_CHAT_ENGINE_FLAG_KEY,
    description: "Enables Direct Chat through Chrono-LLM.",
    default_enabled: false,
};

pub const MCP_PROGRAMS_FLAG_KEY: &str = "mcp:programs";
const MCP_PROGRAMS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: MCP_PROGRAMS_FLAG_KEY,
    description: "Run short programs over connected MCP tools with the caller's permissions and approvals.",
    default_enabled: false,
};

pub const VOICE_GROK_FLAG_KEY: &str = "assistant:voice-grok";
const VOICE_GROK_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: VOICE_GROK_FLAG_KEY,
    description: "Grok voice private beta (push-to-talk/headphones only).",
    default_enabled: false,
};
pub const VOICE_GROK_PLATFORM_FLAG_KEY: &str = "assistant:voice-grok-platform";
const VOICE_GROK_PLATFORM_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: VOICE_GROK_PLATFORM_FLAG_KEY,
    description: "Paid platform Grok voice; enable only after provider invoice validation.",
    default_enabled: false,
};

pub const VOICE_OPENAI_PLATFORM_FLAG_KEY: &str = "assistant:voice-openai-platform";
const VOICE_OPENAI_PLATFORM_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: VOICE_OPENAI_PLATFORM_FLAG_KEY,
    description: "Allows platform GPT-Live only after forced-close and invoice reconciliation validation.",
    default_enabled: false,
};

pub const VOICE_AGENT_KEY_FLAG_KEY: &str = "assistant:voice-agent-key";
const VOICE_AGENT_KEY_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: VOICE_AGENT_KEY_FLAG_KEY,
    description: "Allow ordinary Agent Keys with an exact Bot Voice service grant to invoke personal Bots through realtime voice, preserving the Bot's existing permissions, tool confirmations and billing.",
    default_enabled: false,
};

pub const ASSISTANT_VOICE_FLAG_KEY: &str = "assistant:voice";
const ASSISTANT_VOICE_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ASSISTANT_VOICE_FLAG_KEY,
    description: "Enables private assistant voice foundations; provider adapters require a later rollout.",
    default_enabled: false,
};

pub const DISCORD_GATEWAY_FLAG_KEY: &str = "channel:discord-gateway";
const DISCORD_GATEWAY_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: DISCORD_GATEWAY_FLAG_KEY,
    description: "Receive ordinary Discord messages through leased Gateway sessions. Interactions remain independent.",
    default_enabled: false,
};

pub const NYXBOT_THREAD_FOLLOW_FLAG_KEY: &str = "nyxbot:thread-follow";
pub const NYXBOT_RELAY_RESPONSE_RECOVERY_FLAG_KEY: &str = "nyxbot:relay-response-recovery";
const NYXBOT_RELAY_RESPONSE_RECOVERY_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: NYXBOT_RELAY_RESPONSE_RECOVERY_FLAG_KEY,
    description: "Staged durable response recovery for relay-sourced NyxBot gateway channels. Requires fleet readiness and gateway support; enable for one owner before widening.",
    default_enabled: false,
};
pub const NYXBOT_ADAPTERS_FLAG_KEY: &str = "nyxbot:service-adapters";
const NYXBOT_ADAPTERS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: NYXBOT_ADAPTERS_FLAG_KEY,
    description: "Phone/SMS/Custom LLM bindings. Enable only after every API replica enforces channel_adapter_origin at tool dispatch.",
    default_enabled: false,
};
const NYXBOT_THREAD_FOLLOW_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: NYXBOT_THREAD_FOLLOW_FLAG_KEY,
    description: "Staged direct-relay channel thread follow. Gateway follow remains unavailable until a compatible gateway is negotiated.",
    default_enabled: false,
};

pub const SYSTEM_SKILLS_FLAG_KEY: &str = "assistant:system-skills";
const SYSTEM_SKILLS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: SYSTEM_SKILLS_FLAG_KEY,
    description: "Admin-selected public built-in skills with NyxBot defaults/override and per-agent choices. Upgrade all replicas before enabling to avoid repeated session resets.",
    default_enabled: false,
};

pub const SKILL_PIN_DISABLE_FLAG_KEY: &str = "assistant:skill-pin-disable";
const SKILL_PIN_DISABLE_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: SKILL_PIN_DISABLE_FLAG_KEY,
    description: "Enables persisted disabled skill pins after all replicas understand the field.",
    default_enabled: false,
};

pub const SKILL_RUNS_FLAG_KEY: &str = "assistant:skill-runs";
const SKILL_RUNS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: SKILL_RUNS_FLAG_KEY,
    description: "NYX skill template: skill outlines in NyxBot's skill tools and guidance. Off by default; pilot with personal overrides after every replica is upgraded.",
    default_enabled: false,
};

pub const ASSISTANT_AVATARS_FLAG_KEY: &str = "assistant:avatars";
const ASSISTANT_AVATARS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ASSISTANT_AVATARS_FLAG_KEY,
    description: "Personalised agent avatars and the avatar editor. Stored configurations are retained while disabled.",
    default_enabled: false,
};

const OWN_MODEL_KEYS: FeatureFlagDef = FeatureFlagDef {
    key: super::assistant_platform_model::own::FLAG,
    description: "Use personal inference connections for explicitly selected NyxBot models.",
    default_enabled: false,
};

const ASSISTANT_MODEL_POLICY_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: super::assistant_model_policy::FLAG,
    description: "Apply scoped model choices and Auto routing at turn admission.",
    default_enabled: false,
};

pub const ASSISTANT_MODEL_CONTROLS_FLAG_KEY: &str = "assistant:model-controls";
const ASSISTANT_MODEL_CONTROLS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ASSISTANT_MODEL_CONTROLS_FLAG_KEY,
    description: "Shows advanced model and reasoning controls for internal assistant users. Other users see Thinking and Permissions.",
    default_enabled: false,
};

pub const ASSISTANT_WORKSPACE_PREVIEW_FLAG_KEY: &str = "assistant:workspace-preview";
const ASSISTANT_WORKSPACE_PREVIEW_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ASSISTANT_WORKSPACE_PREVIEW_FLAG_KEY,
    description: "Shows the Activity and Artifacts workspace previews for an explicitly selected rollout audience.",
    default_enabled: false,
};

/// Gates the owner-managed CMA Sandbox and Agent execution surfaces.
pub const ASSISTANT_CMA_SANDBOXES_FLAG_KEY: &str = "assistant:cma-sandboxes";
const ASSISTANT_CMA_SANDBOXES_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ASSISTANT_CMA_SANDBOXES_FLAG_KEY,
    description: "Enables owner-scoped CMA Sandbox management and Agent execution views after all replicas support the durable reference contract.",
    default_enabled: false,
};

pub const NYXAGENT_ENGINE_FLAG_KEY: &str = "assistant:nyxagent-engine";
const NYXAGENT_ENGINE_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: NYXAGENT_ENGINE_FLAG_KEY,
    description: "Routes assistant chat through NyxAgent (catalog slug llm-nyx).",
    default_enabled: true,
};

pub const SHARED_AGENTS_FLAG_KEY: &str = "assistant:shared-agents";
const SHARED_AGENTS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: SHARED_AGENTS_FLAG_KEY,
    description: "Allows personal specialist sharing after all replicas enforce shared authority and consent.",
    default_enabled: false,
};

pub const COMBINED_OFFER: &str = "handovers:combined-offer";
pub const ADMIN_TAKEOVER: &str = "handovers:admin-takeover";
const ADMIN_TAKEOVER_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ADMIN_TAKEOVER,
    description: "Allow organization administrators to offer a former member's automations.",
    default_enabled: false,
};
const COMBINED_OFFER_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: COMBINED_OFFER,
    description: "Allow personal owners to offer multiple resources together.",
    default_enabled: false,
};

pub const AUTOMATION_TRANSFER: &str = "automations:ownership-transfer";
const AUTOMATION_TRANSFER_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: AUTOMATION_TRANSFER,
    description: "Allow personal automation transfers with recipient review and paused setup.",
    default_enabled: false,
};

pub const SPECIALIST_TRANSFER: &str = "assistant:specialist-transfer";
const SPECIALIST_TRANSFER_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: SPECIALIST_TRANSFER,
    description: "Allow personal owners to transfer specialists after recipient acceptance.",
    default_enabled: false,
};

const ORG_SPECIALIST_CHANNELS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: "nyxbot:org-specialist-channels",
    description: "Organization specialist channels with member identity and org-paid guests; requires recorded capability support from every live executing replica.",
    default_enabled: false,
};

pub const ORG_AGENT_ACCESS_FLAG_KEY: &str = "assistant:org-agent-access-lists-v1";
const ORG_AGENT_ACCESS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ORG_AGENT_ACCESS_FLAG_KEY,
    description: "Allow organization Admins to edit specialist access lists after fleet readiness.",
    default_enabled: false,
};

const ORG_AGENTS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: "assistant:org-agents",
    description: "Allows organization specialist creation after all replicas enforce live member authority.",
    default_enabled: false,
};

const NAMED_APPROVERS: FeatureFlagDef = FeatureFlagDef {
    key: super::org_service_approvers::FLAG,
    description: "Allow named approver configuration on organization services after fleet activation.",
    default_enabled: false,
};
pub const GUEST_OPERATION_SCOPES_FLAG_KEY: &str = "assistant:guest-operation-scopes";
const GUEST_OPERATION_SCOPES_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: GUEST_OPERATION_SCOPES_FLAG_KEY,
    description: "Configure guest-only operation limits after all replicas enforce them. Saved limits are always enforced.",
    default_enabled: false,
};

pub const AGENT_OPERATION_SCOPES_FLAG_KEY: &str = "assistant:operation-scopes";
const AGENT_OPERATION_SCOPES_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: AGENT_OPERATION_SCOPES_FLAG_KEY,
    description: "Allows configuring specialist operation scopes after every replica supports enforcement. Existing scopes are always enforced.",
    default_enabled: false,
};

pub const ASSISTANT_GENERATED_ARTIFACTS_FLAG_KEY: &str = "assistant:generated-artifacts";
pub const TURN_HANDOFF_FLAG_KEY: &str = "assistant:turn-handoff";
const TURN_HANDOFF_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: TURN_HANDOFF_FLAG_KEY,
    description: "Allow eligible assistant turns to reattach across replicas when the fleet and model support it.",
    default_enabled: false,
};
const ASSISTANT_GENERATED_ARTIFACTS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ASSISTANT_GENERATED_ARTIFACTS_FLAG_KEY,
    description: "Admit generated Sandbox files for Web user turns once capability support is recorded and every live API and async worker supports it.",
    default_enabled: false,
};

pub const ASSISTANT_PDF_VISION_FLAG_KEY: &str = "assistant:pdf-vision";
const ASSISTANT_PDF_VISION_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ASSISTANT_PDF_VISION_FLAG_KEY,
    description: "Render PDF pages without text for vision models after upgrading all attachment readers and encryption workers.",
    default_enabled: false,
};

pub const ASSISTANT_CHANNEL_MEDIA_FLAG_KEY: &str = "assistant:channel-media";
const ASSISTANT_CHANNEL_MEDIA_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ASSISTANT_CHANNEL_MEDIA_FLAG_KEY,
    description: "Admit owner Lark/Feishu media after every replica supports channel uploads.",
    default_enabled: false,
};
pub const ASSISTANT_CHANNEL_GUEST_MEDIA_FLAG_KEY: &str = "assistant:channel-guest-media";
pub const GUEST_HANDOFF: &str = "assistant:guest-handoff";
const GUEST_HANDOFF_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: GUEST_HANDOFF,
    description: "Allow a personal specialist owner to deliver guest files to a fixed directory on a personal machine.",
    default_enabled: false,
};
const ASSISTANT_CHANNEL_GUEST_MEDIA_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ASSISTANT_CHANNEL_GUEST_MEDIA_FLAG_KEY,
    description: "Allow personal channel guests' current-message media after all replicas support exact-turn guest media authority.",
    default_enabled: false,
};
pub const ASSISTANT_ATTACHMENT_WRITES_FLAG_KEY: &str = "assistant:attachment-writes";
const ASSISTANT_ATTACHMENT_WRITES_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ASSISTANT_ATTACHMENT_WRITES_FLAG_KEY,
    description: "Enable managed attachment writes after every replica supports their enforcement.",
    default_enabled: false,
};

pub const ASSISTANT_INVOCATIONS_FLAG_KEY: &str = "assistant:owner-invocations";
const ASSISTANT_INVOCATIONS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ASSISTANT_INVOCATIONS_FLAG_KEY,
    description: "Admit owner CLI/API invocations only after every replica supports their lineage. After first admission, use forward fixes; disabling admission and draining work do not permit older binaries to return.",
    default_enabled: false,
};

pub const ASSISTANT_LIVE_TURN_GATE_FLAG_KEY: &str = "assistant:live-turn-gate";
const ASSISTANT_LIVE_TURN_GATE_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ASSISTANT_LIVE_TURN_GATE_FLAG_KEY,
    description: "Require assistant conversation keys to have a live turn before execution.",
    default_enabled: false,
};

const CONNECTION_TRANSFER_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: super::ownership_transfer_service::connection::FLAG,
    description: "Allow personal owners to transfer eligible app connections with recipient consent.",
    default_enabled: false,
};

const SAVED_LOGIN_CREATIONS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: super::saved_login_service::receipt_create::FLAG,
    description: "Enable receipt-backed saved-login creation after the fleet supports receipt cleanup.",
    default_enabled: false,
};

pub const MACHINE_CAPABILITIES_FLAG_KEY: &str = "assistant:machine-capabilities";
const MACHINE_CAPABILITIES_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: MACHINE_CAPABILITIES_FLAG_KEY,
    description: "Enable the capability editor and deny-by-default new assignments after upgrading all replicas; stored restrictions are always enforced.",
    default_enabled: false,
};
pub const ORG_INSTRUCTION_FLAG_KEY: &str = "assistant:org-instruction-v1";
pub const EXECUTION_PERMISSIONS_FLAG_KEY: &str = "permissions:execution-v1";
const EXECUTION_PERMISSIONS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: EXECUTION_PERMISSIONS_FLAG_KEY,
    description: "Explicit execution permissions for assistant chats: one approval card can save a permission (one operation, task, window or until revoked) and resume the request; covered requests skip repeated prompts. Per-person enables only; requires the reader, dispatch and authoring readiness capabilities",
    default_enabled: false,
};
const ORG_INSTRUCTION_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ORG_INSTRUCTION_FLAG_KEY,
    description: "Require exact owner instruction for organization connections in every access mode",
    default_enabled: false,
};
pub const HOSTED_CONNECT_INTENT_FLAG_KEY: &str = "assistant:hosted-connect-intent-v1";
const HOSTED_CONNECT_INTENT_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: HOSTED_CONNECT_INTENT_FLAG_KEY,
    description: "Write immutable assistant hosted connection intent",
    default_enabled: false,
};

pub const MACHINE_CONTEXTS_FLAG_KEY: &str = "assistant:machine-contexts";
const MACHINE_CONTEXTS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: MACHINE_CONTEXTS_FLAG_KEY,
    description: "Opt in to separate workspaces and browsers on supported Linux nodes with owner approval. Full isolation requires a separate machine container or VM.",
    default_enabled: false,
};

pub const AGENT_LEARNING_FLAG_KEY: &str = "assistant:agent-learning";
const AGENT_LEARNING_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: AGENT_LEARNING_FLAG_KEY,
    description: "Allows opt-in automatic learning proposals for assistant agents.",
    default_enabled: false,
};

pub const WORKSPACE_ORG_AGENTS_FLAG_KEY: &str = "assistant:workspace-org-agents";
const WORKSPACE_ORG_AGENTS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: WORKSPACE_ORG_AGENTS_FLAG_KEY,
    description: "Allow organization specialists in their organization’s workspaces after fleet readiness and explicit administrator consent.",
    default_enabled: false,
};

pub const WORKSPACE_SETUP_FLAG_KEY: &str = "assistant:workspace-setup";
const WORKSPACE_SETUP_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: WORKSPACE_SETUP_FLAG_KEY,
    description: "Review and approve private workspace setup proposals in NyxBot chat.",
    default_enabled: false,
};

pub const WORKSPACE_REQUESTS_FLAG_KEY: &str = "assistant:workspace-requests";
const WORKSPACE_REQUESTS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: WORKSPACE_REQUESTS_FLAG_KEY,
    description: "Review and approve exact workspace setup requests from apps and personal agent keys.",
    default_enabled: false,
};

pub const WORKSPACE_TEMPLATES_FLAG_KEY: &str = "assistant:workspace-templates";
const WORKSPACE_TEMPLATES_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: WORKSPACE_TEMPLATES_FLAG_KEY,
    description: "Allow people to save and reuse private workspace templates.",
    default_enabled: false,
};

pub const WORKSPACE_CONTRACTS_FLAG_KEY: &str = "assistant:workspace-contracts";
const WORKSPACE_CONTRACTS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: WORKSPACE_CONTRACTS_FLAG_KEY,
    description: "Show workflows of a workspace with a graph, approvals and runs.",
    default_enabled: false,
};

// Independent rollout. CMA must accept signed personal principals first.
pub const WORKSPACE_CMA_FLAG_KEY: &str = "assistant:workspace-cma-agents";
const WORKSPACE_CMA_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: WORKSPACE_CMA_FLAG_KEY,
    description: "Let people link their own CMA agents to Workspaces.",
    default_enabled: false,
};

pub const WORKSPACES_FLAG_KEY: &str = "assistant:workspaces";
const WORKSPACES_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: WORKSPACES_FLAG_KEY,
    description: "Show personal and organization workspaces in the assistant.",
    default_enabled: false,
};

pub const ASSISTANT_GUILD_FLAG_KEY: &str = "assistant:guild";
const ASSISTANT_GUILD_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ASSISTANT_GUILD_FLAG_KEY,
    description: "Let personal NyxBot and specialist agents receive work in a workspace when their owner shares them.",
    default_enabled: false,
};

pub const ASSISTANT_NOTIFICATIONS_FLAG_KEY: &str = "assistant:notifications";
const ASSISTANT_NOTIFICATIONS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: ASSISTANT_NOTIFICATIONS_FLAG_KEY,
    description: "NyxBot Notifications: the durable feed, bell, push preferences and the nyxid__list_notifications tool. Upgrade all replicas before enabling.",
    default_enabled: false,
};

pub const STAGING_QR_LOGIN: FeatureFlagDef = FeatureFlagDef {
    key: "auth:staging-qr-login",
    description: "Allow a production account to approve staging device sign-ins for its verified email.",
    default_enabled: false,
};

pub const MOBILE_MFA_FLAG_KEY: &str = "auth:mobile-mfa";
const MOBILE_MFA_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: MOBILE_MFA_FLAG_KEY,
    description: "Require MFA for mobile social sign-ins. While off, anyone holding the account's social first factor can sign in through mobile without an MFA code.",
    default_enabled: false,
};

/// Resolve once for the signing-in person, including live org overrides.
pub async fn mobile_mfa_required(db: &mongodb::Database, person: &str) -> AppResult<bool> {
    Ok(resolve_personal_features(db, person)
        .await?
        .iter()
        .any(|key| key == MOBILE_MFA_FLAG_KEY))
}

const OAUTH_REFRESH_CLIENT_AUTH_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: OAUTH_REFRESH_CLIENT_AUTH_FLAG_KEY,
    description: "Authenticate confidential OAuth refreshes and require the issuing client ID (global only).",
    default_enabled: false,
};

pub const INVITATION_CODE_FLAG_KEY: &str = "auth:invitation-code";
const INVITATION_CODE_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: INVITATION_CODE_FLAG_KEY,
    description: "Require an invitation code for new account registration (global only).",
    default_enabled: true,
};

const OAUTH_EXACT_REDIRECTS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: OAUTH_EXACT_REDIRECTS_FLAG_KEY,
    description: "Require registered public OAuth callbacks and an exact reviewed callback for silent consent (global only).",
    default_enabled: false,
};

pub const APP_TOKEN_MANAGEMENT_FLAG_KEY: &str = "auth:app-token-management-v1";
const APP_TOKEN_MANAGEMENT_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: APP_TOKEN_MANAGEMENT_FLAG_KEY,
    description: "Require administrator designation for OAuth clients using account management routes (global only).",
    default_enabled: false,
};

/// Mobile builds that embed both production domain sets read this global flag
/// from `/public/config` on both API hosts at launch and use the new API,
/// frontend and legal domains while it is on. Global only: the app reads it
/// before anyone signs in.
pub const MOBILE_NEW_DOMAINS_FLAG_KEY: &str = "mobile:new-domains";
const MOBILE_NEW_DOMAINS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: MOBILE_NEW_DOMAINS_FLAG_KEY,
    description: "Mobile apps built with both production domain sets switch to the new API, frontend and legal domains on their next launch (global only).",
    default_enabled: false,
};

const CHANNEL_GUEST_ACCESS_FLAG: FeatureFlagDef = FeatureFlagDef {
    key: super::channel_guest_access::FLAG,
    description: "Enable the channel guest audience add-on for selected bots. Global only and requires serving-fleet readiness.",
    default_enabled: false,
};

/// Flags resolved without a user or organization; only a global override applies.
const GLOBAL_ONLY_FLAG_KEYS: &[&str] = &[
    CLAIMS_REFILLS_FLAG.key,
    OAUTH_REFRESH_CLIENT_AUTH_FLAG_KEY,
    INVITATION_CODE_FLAG_KEY,
    OAUTH_EXACT_REDIRECTS_FLAG_KEY,
    APP_TOKEN_MANAGEMENT_FLAG_KEY,
    super::channel_guest_access::FLAG,
    MOBILE_NEW_DOMAINS_FLAG_KEY,
    CMA_SANDBOX_RATE_SYNC_FLAG_KEY,
];

pub const OAUTH_EXACT_REDIRECTS_FLAG_KEY: &str = "auth:oauth-exact-redirects-v1";
pub const OAUTH_REFRESH_CLIENT_AUTH_FLAG_KEY: &str = "auth:oauth-refresh-client-auth-v1";

pub(crate) fn requires_oauth_policy_admin(key: &str) -> bool {
    is_global_only(key)
        && matches!(
            key,
            APP_TOKEN_MANAGEMENT_FLAG_KEY
                | OAUTH_EXACT_REDIRECTS_FLAG_KEY
                | OAUTH_REFRESH_CLIENT_AUTH_FLAG_KEY
        )
}

pub(crate) fn is_global_only(flag_key: &str) -> bool {
    GLOBAL_ONLY_FLAG_KEYS.contains(&flag_key)
}

/// NyxBot reaches personal and org chat-app bots through the Agent Event
/// Gateway (Telegram always does). Resolve each flag for the linking person,
/// including their live org membership overrides. Turning it on moves verified
/// bots when the gateway accepts the platform; refusals stay on NyxID's relay
/// and retry daily. Turning it off returns gateway bots to the relay. Both
/// directions wait for active answers and retain the route and settings.
/// Keyed by canonical platform.
pub const NYXBOT_GATEWAY_FLAGS: &[(&str, &str)] = &[
    ("lark", "nyxbot:gateway-lark"),
    ("feishu", "nyxbot:gateway-feishu"),
    ("discord", "nyxbot:gateway-discord"),
    ("slack", "nyxbot:gateway-slack"),
    ("whatsapp", "nyxbot:gateway-whatsapp"),
    ("x", "nyxbot:gateway-x"),
    ("aurinko", "nyxbot:gateway-aurinko"),
];

/// Independent CMA custom-event channels use the same default-off gateway
/// rollout family, but have no chat platform to key their flag to.
pub const NYXBOT_CUSTOM_EVENT_GATEWAY_FLAG_KEY: &str = "nyxbot:gateway-custom-event";

const fn nyxbot_gateway_flag(key: &'static str, description: &'static str) -> FeatureFlagDef {
    FeatureFlagDef {
        key,
        description,
        default_enabled: false,
    }
}

const NYXBOT_GATEWAY_FLAG_DEFS: [FeatureFlagDef; 8] = [
    nyxbot_gateway_flag(
        "nyxbot:gateway-lark",
        "NyxBot reaches personal and linked org Lark bots through the Agent Event Gateway once the gateway takes Lark (text only there); flag off returns them to NyxID's relay.",
    ),
    nyxbot_gateway_flag(
        "nyxbot:gateway-feishu",
        "NyxBot reaches personal and linked org Feishu bots through the Agent Event Gateway once the gateway takes Feishu (text only there); flag off returns them to NyxID's relay.",
    ),
    nyxbot_gateway_flag(
        "nyxbot:gateway-discord",
        "NyxBot reaches personal and linked org Discord bots through the Agent Event Gateway once the gateway verifies Discord; flag off returns them to NyxID's relay.",
    ),
    nyxbot_gateway_flag(
        "nyxbot:gateway-slack",
        "NyxBot reaches personal and linked org Slack bots through the Agent Event Gateway once the gateway verifies Slack; flag off returns them to NyxID's relay.",
    ),
    nyxbot_gateway_flag(
        "nyxbot:gateway-whatsapp",
        "NyxBot can use native WhatsApp on the Agent Event Gateway for dedicated-app BYO bots after credential and callback verification. Managed Embedded Signup remains on the relay. Turning the flag off requires restoring and verifying the Meta relay callback.",
    ),
    nyxbot_gateway_flag(
        "nyxbot:gateway-x",
        "NyxBot reaches personal and linked org X bots through the Agent Event Gateway once the gateway supports X; flag off returns them to NyxID's relay.",
    ),
    nyxbot_gateway_flag(
        "nyxbot:gateway-aurinko",
        "NyxBot reaches personal and linked org email (Aurinko) bots through the Agent Event Gateway once the gateway supports them; flag off returns them to NyxID's relay.",
    ),
    nyxbot_gateway_flag(
        NYXBOT_CUSTOM_EVENT_GATEWAY_FLAG_KEY,
        "Allow owner-managed CMA custom-event channels to invoke an existing NyxBot or specialist.",
    ),
];

#[cfg(not(test))]
pub const FEATURE_FLAGS: &[FeatureFlagDef] = &[
    OAUTH_REFRESH_CLIENT_AUTH_FLAG,
    FeatureFlagDef {
        key: "channels:messenger",
        description: "Allow the acting person to connect Messenger inboxes; existing management remains available when disabled.",
        default_enabled: false,
    },
    FeatureFlagDef {
        key: "channels:instagram",
        description: "Allow the acting person to connect Instagram professional inboxes; existing management remains available when disabled.",
        default_enabled: false,
    },
    INVITATION_CODE_FLAG,
    OAUTH_EXACT_REDIRECTS_FLAG,
    APP_TOKEN_MANAGEMENT_FLAG,
    MOBILE_NEW_DOMAINS_FLAG,
    CHANNEL_GUEST_ACCESS_FLAG,
    MOBILE_MFA_FLAG,
    STAGING_QR_LOGIN,
    NYXAGENT_ENGINE_FLAG,
    ASSISTANT_AVATARS_FLAG,
    ASSISTANT_MODEL_POLICY_FLAG,
    OWN_MODEL_KEYS,
    ASSISTANT_MODEL_CONTROLS_FLAG,
    ASSISTANT_WORKSPACE_PREVIEW_FLAG,
    ASSISTANT_CMA_SANDBOXES_FLAG,
    SKILL_PIN_DISABLE_FLAG,
    SKILL_RUNS_FLAG,
    SYSTEM_SKILLS_FLAG,
    NYXBOT_THREAD_FOLLOW_FLAG,
    NYXBOT_RELAY_RESPONSE_RECOVERY_FLAG,
    DISCORD_GATEWAY_FLAG,
    NYXBOT_ADAPTERS_FLAG,
    AGENT_OPERATION_SCOPES_FLAG,
    TURN_HANDOFF_FLAG,
    ASSISTANT_GENERATED_ARTIFACTS_FLAG,
    GUEST_OPERATION_SCOPES_FLAG,
    NAMED_APPROVERS,
    ASSISTANT_CHANNEL_MEDIA_FLAG,
    ASSISTANT_PDF_VISION_FLAG,
    ASSISTANT_CHANNEL_GUEST_MEDIA_FLAG,
    GUEST_HANDOFF_FLAG,
    ASSISTANT_ATTACHMENT_WRITES_FLAG,
    ASSISTANT_LIVE_TURN_GATE_FLAG,
    ASSISTANT_INVOCATIONS_FLAG,
    MACHINE_CAPABILITIES_FLAG,
    SAVED_LOGIN_CREATIONS_FLAG,
    CONNECTION_TRANSFER_FLAG,
    MACHINE_CONTEXTS_FLAG,
    ORG_INSTRUCTION_FLAG,
    EXECUTION_PERMISSIONS_FLAG,
    HOSTED_CONNECT_INTENT_FLAG,
    AGENT_LEARNING_FLAG,
    ASSISTANT_NOTIFICATIONS_FLAG,
    ASSISTANT_GUILD_FLAG,
    WORKSPACES_FLAG,
    WORKSPACE_SETUP_FLAG,
    WORKSPACE_REQUESTS_FLAG,
    WORKSPACE_TEMPLATES_FLAG,
    WORKSPACE_CONTRACTS_FLAG,
    WORKSPACE_CMA_FLAG,
    WORKSPACE_ORG_AGENTS_FLAG,
    ORG_AGENTS_FLAG,
    ORG_AGENT_ACCESS_FLAG,
    COMBINED_OFFER_FLAG,
    ADMIN_TAKEOVER_FLAG,
    AUTOMATION_TRANSFER_FLAG,
    SPECIALIST_TRANSFER_FLAG,
    ORG_SPECIALIST_CHANNELS_FLAG,
    SHARED_AGENTS_FLAG,
    ASSISTANT_VOICE_FLAG,
    VOICE_AGENT_KEY_FLAG,
    VOICE_OPENAI_PLATFORM_FLAG,
    VOICE_GROK_FLAG,
    VOICE_GROK_PLATFORM_FLAG,
    AI_ASSISTANT_FLAG,
    BILLING_FLAG,
    CLAIMS_REFILLS_FLAG,
    ORG_CREDIT_FUNDING_FLAG,
    CMA_SANDBOX_BILLING_FLAG,
    CMA_SANDBOX_RATE_SYNC_FLAG,
    SERVICE_MONITORING_FLAG,
    CRASH_REPORTS_FLAG,
    FeatureFlagDef {
        key: super::platform_model_service::FLAG,
        description: "Platform model catalog; activation requires complete model execution and billing readiness.",
        default_enabled: false,
    },
    DIRECT_CHAT_ENGINE_FLAG,
    MCP_PROGRAMS_FLAG,
    NYXBOT_GATEWAY_FLAG_DEFS[0],
    NYXBOT_GATEWAY_FLAG_DEFS[1],
    NYXBOT_GATEWAY_FLAG_DEFS[2],
    NYXBOT_GATEWAY_FLAG_DEFS[3],
    NYXBOT_GATEWAY_FLAG_DEFS[4],
    NYXBOT_GATEWAY_FLAG_DEFS[5],
    NYXBOT_GATEWAY_FLAG_DEFS[6],
    NYXBOT_GATEWAY_FLAG_DEFS[7],
];

/// Test builds carry a placeholder flag so the resolution / override pipeline
/// can exercise multiple definitions alongside the production registry entry.
#[cfg(test)]
pub const FEATURE_FLAGS: &[FeatureFlagDef] = &[
    OAUTH_REFRESH_CLIENT_AUTH_FLAG,
    FeatureFlagDef {
        key: "channels:messenger",
        description: "Allow the acting person to connect Messenger inboxes; existing management remains available when disabled.",
        default_enabled: false,
    },
    FeatureFlagDef {
        key: "channels:instagram",
        description: "Allow the acting person to connect Instagram professional inboxes; existing management remains available when disabled.",
        default_enabled: false,
    },
    INVITATION_CODE_FLAG,
    OAUTH_EXACT_REDIRECTS_FLAG,
    APP_TOKEN_MANAGEMENT_FLAG,
    MOBILE_NEW_DOMAINS_FLAG,
    CHANNEL_GUEST_ACCESS_FLAG,
    MOBILE_MFA_FLAG,
    STAGING_QR_LOGIN,
    NYXAGENT_ENGINE_FLAG,
    ASSISTANT_AVATARS_FLAG,
    ASSISTANT_MODEL_POLICY_FLAG,
    OWN_MODEL_KEYS,
    ASSISTANT_MODEL_CONTROLS_FLAG,
    ASSISTANT_WORKSPACE_PREVIEW_FLAG,
    ASSISTANT_CMA_SANDBOXES_FLAG,
    SKILL_PIN_DISABLE_FLAG,
    SKILL_RUNS_FLAG,
    SYSTEM_SKILLS_FLAG,
    NYXBOT_THREAD_FOLLOW_FLAG,
    NYXBOT_RELAY_RESPONSE_RECOVERY_FLAG,
    DISCORD_GATEWAY_FLAG,
    NYXBOT_ADAPTERS_FLAG,
    AGENT_OPERATION_SCOPES_FLAG,
    TURN_HANDOFF_FLAG,
    ASSISTANT_GENERATED_ARTIFACTS_FLAG,
    GUEST_OPERATION_SCOPES_FLAG,
    NAMED_APPROVERS,
    ASSISTANT_CHANNEL_MEDIA_FLAG,
    ASSISTANT_PDF_VISION_FLAG,
    ASSISTANT_CHANNEL_GUEST_MEDIA_FLAG,
    GUEST_HANDOFF_FLAG,
    ASSISTANT_ATTACHMENT_WRITES_FLAG,
    ASSISTANT_LIVE_TURN_GATE_FLAG,
    ASSISTANT_INVOCATIONS_FLAG,
    MACHINE_CAPABILITIES_FLAG,
    SAVED_LOGIN_CREATIONS_FLAG,
    CONNECTION_TRANSFER_FLAG,
    MACHINE_CONTEXTS_FLAG,
    ORG_INSTRUCTION_FLAG,
    EXECUTION_PERMISSIONS_FLAG,
    HOSTED_CONNECT_INTENT_FLAG,
    AGENT_LEARNING_FLAG,
    ASSISTANT_NOTIFICATIONS_FLAG,
    ASSISTANT_GUILD_FLAG,
    WORKSPACES_FLAG,
    WORKSPACE_SETUP_FLAG,
    WORKSPACE_REQUESTS_FLAG,
    WORKSPACE_TEMPLATES_FLAG,
    WORKSPACE_CONTRACTS_FLAG,
    WORKSPACE_CMA_FLAG,
    WORKSPACE_ORG_AGENTS_FLAG,
    ORG_AGENTS_FLAG,
    ORG_AGENT_ACCESS_FLAG,
    COMBINED_OFFER_FLAG,
    ADMIN_TAKEOVER_FLAG,
    AUTOMATION_TRANSFER_FLAG,
    SPECIALIST_TRANSFER_FLAG,
    ORG_SPECIALIST_CHANNELS_FLAG,
    SHARED_AGENTS_FLAG,
    ASSISTANT_VOICE_FLAG,
    VOICE_AGENT_KEY_FLAG,
    VOICE_OPENAI_PLATFORM_FLAG,
    VOICE_GROK_FLAG,
    VOICE_GROK_PLATFORM_FLAG,
    AI_ASSISTANT_FLAG,
    BILLING_FLAG_TEST,
    CLAIMS_REFILLS_FLAG,
    ORG_CREDIT_FUNDING_FLAG,
    CMA_SANDBOX_BILLING_FLAG,
    CMA_SANDBOX_RATE_SYNC_FLAG,
    SERVICE_MONITORING_FLAG,
    CRASH_REPORTS_FLAG,
    FeatureFlagDef {
        key: super::platform_model_service::FLAG,
        description: "Platform model catalog; activation requires complete model execution and billing readiness.",
        default_enabled: false,
    },
    DIRECT_CHAT_ENGINE_FLAG,
    MCP_PROGRAMS_FLAG,
    NYXBOT_GATEWAY_FLAG_DEFS[0],
    NYXBOT_GATEWAY_FLAG_DEFS[1],
    NYXBOT_GATEWAY_FLAG_DEFS[2],
    NYXBOT_GATEWAY_FLAG_DEFS[3],
    NYXBOT_GATEWAY_FLAG_DEFS[4],
    NYXBOT_GATEWAY_FLAG_DEFS[5],
    NYXBOT_GATEWAY_FLAG_DEFS[6],
    NYXBOT_GATEWAY_FLAG_DEFS[7],
    FeatureFlagDef {
        key: "example_ui",
        description: "Test-only placeholder flag.",
        default_enabled: false,
    },
];

/// Look up a flag definition by key. `None` for unknown keys.
pub fn find_flag(key: &str) -> Option<&'static FeatureFlagDef> {
    FEATURE_FLAGS.iter().find(|f| f.key == key)
}

/// Flags that take their default from another flag. Whoever has the second one
/// also has the first, until an override of the first says otherwise.
const FOLLOWED_FLAGS: &[(&str, &str)] = &[
    (WORKSPACES_FLAG_KEY, ASSISTANT_GUILD_FLAG_KEY),
    (WORKSPACE_SETUP_FLAG_KEY, ASSISTANT_GUILD_FLAG_KEY),
    (WORKSPACE_REQUESTS_FLAG_KEY, ASSISTANT_GUILD_FLAG_KEY),
    (WORKSPACE_ORG_AGENTS_FLAG_KEY, ASSISTANT_GUILD_FLAG_KEY),
];

/// The flag that decides the default of `key`. It follows no flag itself.
pub fn followed_flag(key: &str) -> Option<&'static str> {
    FOLLOWED_FLAGS
        .iter()
        .find(|(follower, _)| *follower == key)
        .map(|(_, followed)| *followed)
}

/// What `key` follows, unless it is a runtime definition with the same name.
fn followed_definition(key: &str, id: Option<&str>) -> Option<&'static FeatureFlagDef> {
    id.is_none()
        .then(|| followed_flag(key).and_then(find_flag))?
}

/// The flags whose overrides decide `keys`.
fn with_followed<'a>(keys: &[&'a str]) -> Vec<&'a str> {
    let mut all = keys.to_vec();
    for followed in keys.iter().filter_map(|key| followed_flag(key)) {
        if !all.contains(&followed) {
            all.push(followed);
        }
    }
    all
}

/// A resolved definition. Built-in definitions have no runtime creator.
#[derive(Clone, Debug)]
pub struct FlagDefinition {
    pub created_at: Option<chrono::DateTime<Utc>>,
    pub id: Option<String>,
    pub key: String,
    pub description: String,
    pub default_enabled: bool,
    pub created_by: Option<String>,
}

impl From<&FeatureFlagDef> for FlagDefinition {
    fn from(def: &FeatureFlagDef) -> Self {
        Self {
            created_at: None,
            id: None,
            key: def.key.to_owned(),
            description: def.description.to_owned(),
            default_enabled: def.default_enabled,
            created_by: None,
        }
    }
}

impl From<FeatureFlagDefinition> for FlagDefinition {
    fn from(def: FeatureFlagDefinition) -> Self {
        Self {
            created_at: Some(def.created_at),
            id: Some(def.id),
            key: def.flag_key,
            description: def.description,
            default_enabled: def.default_enabled,
            created_by: Some(def.created_by),
        }
    }
}

pub async fn list_definitions(db: &mongodb::Database) -> AppResult<Vec<FlagDefinition>> {
    let rows: Vec<FeatureFlagDefinition> = db
        .collection::<FeatureFlagDefinition>(DEFINITIONS)
        .find(doc! {})
        .await?
        .try_collect()
        .await?;
    let mut definitions: Vec<FlagDefinition> = FEATURE_FLAGS.iter().map(Into::into).collect();
    definitions.extend(
        rows.into_iter()
            .filter(|row| find_flag(&row.flag_key).is_none())
            .map(Into::into),
    );
    definitions.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(definitions)
}

pub async fn get_definition(db: &mongodb::Database, key: &str) -> AppResult<FlagDefinition> {
    if let Some(def) = find_flag(key) {
        return Ok(def.into());
    }
    db.collection::<FeatureFlagDefinition>(DEFINITIONS)
        .find_one(doc! { "flag_key": key })
        .await?
        .map(Into::into)
        .ok_or_else(|| AppError::BadRequest(format!("unknown feature flag '{key}'")))
}

/// Serialize Meta enrollment changes with OAuth installation commits.  The
/// channel flags are built-ins and therefore have no definition row to lock;
/// this one shared platform fence is the mutation row used by both the admin
/// flag writer and the installer.  It is intentionally platform-wide rather
/// than per-person, so a disable cannot race one actor's final commit.
pub(crate) async fn fence_meta_enrollment_in_session(
    db: &mongodb::Database,
    platform: &str,
    session: &mut mongodb::ClientSession,
) -> AppResult<()> {
    if !matches!(platform, "messenger" | "instagram") {
        return Ok(());
    }
    db.collection::<bson::Document>("feature_flag_enrollment_fences")
        .update_one(
            doc! {"_id": format!("channels:{platform}")},
            doc! {"$inc": {"revision": 1_i64}},
        )
        .upsert(true)
        .session(&mut *session)
        .await?;
    Ok(())
}

pub fn validate_flag_key(key: &str) -> AppResult<()> {
    if key.is_empty()
        || key.len() > 128
        || !key.as_bytes()[0].is_ascii_lowercase() && !key.as_bytes()[0].is_ascii_digit()
        || !key
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b":_-".contains(&c))
    {
        return Err(AppError::BadRequest("flag key must be 1-128 lowercase letters, digits, colons, underscores or hyphens, starting with a letter or digit".into()));
    }
    Ok(())
}

#[cfg(test)]
pub async fn create_definition(
    db: &mongodb::Database,
    key: &str,
    description: &str,
    default_enabled: bool,
    actor: &str,
) -> AppResult<FlagDefinition> {
    validate_flag_key(key)?;
    if find_flag(key).is_some() {
        return Err(AppError::Conflict("Feature flag already exists".into()));
    }
    let description =
        normalize_metadata_field(Some(description), MAX_FLAG_DESCRIPTION_LEN, "description")?
            .ok_or_else(|| AppError::BadRequest("description is required".into()))?;
    let row = FeatureFlagDefinition {
        id: Uuid::new_v4().to_string(),
        flag_key: key.to_owned(),
        description,
        default_enabled,
        created_by: actor.to_owned(),
        created_at: Utc::now(),
    };
    if let Err(error) = db
        .collection::<FeatureFlagDefinition>(DEFINITIONS)
        .insert_one(&row)
        .await
    {
        if matches!(error.kind.as_ref(), mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(write)) if write.code == 11000)
        {
            return Err(AppError::Conflict("Feature flag already exists".into()));
        }
        return Err(error.into());
    }
    Ok(row.into())
}

// ─────────────────────────────────────────────────────────────────────────────
// Target
// ─────────────────────────────────────────────────────────────────────────────

/// Ergonomic view of an override's scope, used by the service and handlers.
/// Maps to the flat `(target_kind, target_key)` columns on the stored row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlagTarget {
    /// Platform-wide (everyone, org or not). A baseline below org scopes.
    Global,
    /// Every member of the org.
    Org,
    /// Members holding this role.
    Role(OrgRole),
    /// A single user. Their `member_user_id` (org context) or user id (personal).
    User(String),
}

impl FlagTarget {
    #[cfg(test)]
    pub fn kind(&self) -> FlagTargetKind {
        match self {
            Self::Global => FlagTargetKind::Global,
            Self::Org => FlagTargetKind::Org,
            Self::Role(_) => FlagTargetKind::Role,
            Self::User(_) => FlagTargetKind::User,
        }
    }

    /// Storage key: `None` for global/org scope, role string for role scope,
    /// user id for user scope.
    #[cfg(test)]
    pub fn key(&self) -> Option<String> {
        match self {
            Self::Global | Self::Org => None,
            Self::Role(role) => Some(role.as_str().to_string()),
            Self::User(user_id) => Some(user_id.clone()),
        }
    }

    /// Parse a wire target (`kind` + optional `value`) into a `FlagTarget`,
    /// validating that role targets name a real role and that a value is
    /// present/absent as the kind requires.
    pub fn from_parts(kind: FlagTargetKind, value: Option<&str>) -> AppResult<Self> {
        match kind {
            FlagTargetKind::Global => Ok(Self::Global),
            FlagTargetKind::Org => Ok(Self::Org),
            FlagTargetKind::Role => {
                let raw = value.ok_or_else(|| {
                    AppError::BadRequest("role target requires a target_value".to_string())
                })?;
                let role = match raw {
                    "admin" => OrgRole::Admin,
                    "member" => OrgRole::Member,
                    "viewer" => OrgRole::Viewer,
                    other => {
                        return Err(AppError::BadRequest(format!(
                            "invalid org role '{other}'; expected admin, member, or viewer"
                        )));
                    }
                };
                Ok(Self::Role(role))
            }
            FlagTargetKind::User => {
                let user_id = value.ok_or_else(|| {
                    AppError::BadRequest("user target requires a target_value".to_string())
                })?;
                if user_id.trim().is_empty() {
                    return Err(AppError::BadRequest(
                        "user target_value must not be empty".to_string(),
                    ));
                }
                Ok(Self::User(user_id.to_string()))
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Resolution
// ─────────────────────────────────────────────────────────────────────────────

/// Pick the enabled value of the override matching `(flag_key, kind, key)`.
fn pick_override(
    overrides: &[FeatureFlagOverride],
    flag_key: &str,
    kind: FlagTargetKind,
    key: Option<&str>,
    definition_id: Option<&str>,
) -> Option<bool> {
    overrides
        .iter()
        .find(|o| {
            o.flag_key == flag_key
                && o.definition_id.as_deref() == definition_id
                && o.target_kind == kind
                && o.target_key.as_deref() == key
        })
        .map(|o| o.enabled)
}

/// Compute the enabled-flag keys for a member in an org context.
///
/// Pure and DB-free so precedence is unit-testable. Per flag, most-specific
/// wins: `default → global → org → legacy role → legacy org user → platform user`.
/// Both user scopes match `member_user_id`; legacy role rows match `role`.
pub fn resolve_from_overrides(
    platform: &[FeatureFlagOverride],
    org: &[FeatureFlagOverride],
    member_user_id: &str,
    role: OrgRole,
) -> Vec<String> {
    resolve_definitions_from_overrides(
        FEATURE_FLAGS
            .iter()
            .map(|d| (d.key, d.default_enabled, None)),
        platform,
        org,
        member_user_id,
        role,
    )
}

fn resolve_definitions_from_overrides<'a>(
    definitions: impl IntoIterator<Item = (&'a str, bool, Option<&'a str>)>,
    platform: &[FeatureFlagOverride],
    org: &[FeatureFlagOverride],
    member_user_id: &str,
    role: OrgRole,
) -> Vec<String> {
    let mut enabled_keys = Vec::new();
    for (key, default_enabled, definition_id) in definitions {
        let mut enabled = match followed_definition(key, definition_id) {
            Some(followed) => !resolve_definitions_from_overrides(
                [(followed.key, followed.default_enabled, None)],
                platform,
                org,
                member_user_id,
                role,
            )
            .is_empty(),
            None => default_enabled,
        };
        if let Some(v) = pick_override(platform, key, FlagTargetKind::Global, None, definition_id) {
            enabled = v;
        }
        if let Some(v) = pick_override(org, key, FlagTargetKind::Org, None, definition_id) {
            enabled = v;
        }
        if let Some(v) = pick_override(
            org,
            key,
            FlagTargetKind::Role,
            Some(role.as_str()),
            definition_id,
        ) {
            enabled = v;
        }
        if let Some(v) = pick_override(
            org,
            key,
            FlagTargetKind::User,
            Some(member_user_id),
            definition_id,
        ) {
            enabled = v;
        }
        if let Some(v) = pick_override(
            platform,
            key,
            FlagTargetKind::User,
            Some(member_user_id),
            definition_id,
        ) {
            enabled = v;
        }
        if enabled {
            enabled_keys.push(key.to_string());
        }
    }
    enabled_keys
}

/// Pick the enabled value of an org-scoped override matching
/// `(org_user_id, flag_key, kind, key)` from a mixed multi-org row set.
fn pick_org_override(
    overrides: &[FeatureFlagOverride],
    org_user_id: &str,
    flag_key: &str,
    kind: FlagTargetKind,
    key: Option<&str>,
    definition_id: Option<&str>,
) -> Option<bool> {
    overrides
        .iter()
        .find(|o| {
            o.org_user_id.as_deref() == Some(org_user_id)
                && o.definition_id.as_deref() == definition_id
                && o.flag_key == flag_key
                && o.target_kind == kind
                && o.target_key.as_deref() == key
        })
        .map(|o| o.enabled)
}

/// Resolve the most-specific matching org-scoped override for a member across
/// all active memberships. The returned value is `None` when no org row
/// applies. If multiple memberships have a row at the same specificity, an
/// explicit disable wins that tie; this keeps a disabled org from being
/// bypassed by another membership while preserving the normal specificity
/// ordering (`user` > `role` > `org`).
fn resolve_org_membership_override(
    org_rows: &[FeatureFlagOverride],
    flag_key: &str,
    memberships: &[(String, OrgRole)],
    user_id: &str,
    definition_id: Option<&str>,
) -> Option<bool> {
    for kind in [
        FlagTargetKind::User,
        FlagTargetKind::Role,
        FlagTargetKind::Org,
    ] {
        let mut found = false;
        let mut enabled = false;
        let mut disabled = false;
        for (org_id, role) in memberships {
            let key = match kind {
                FlagTargetKind::User => Some(user_id),
                FlagTargetKind::Role => Some(role.as_str()),
                FlagTargetKind::Org => None,
                FlagTargetKind::Global => None,
            };
            if let Some(value) =
                pick_org_override(org_rows, org_id, flag_key, kind, key, definition_id)
            {
                found = true;
                enabled |= value;
                if !value {
                    // A disable wins conflicts at the same specificity.
                    disabled = true;
                }
            }
        }
        if found {
            return Some(enabled && !disabled);
        }
    }
    None
}

/// Compute the enabled-flag keys for a user in the **personal** (non-org)
/// context — the resolution behind `/users/me` and every non-org surface
/// (sidebar, `/assistant`, …).
///
/// Per-flag precedence:
/// `default → global → org → role → org-scoped user → personal user`.
/// `memberships` are the user's **active** org memberships as
/// `(org_user_id, role)`; `org_rows` are override rows across those orgs.
///
/// Pure and DB-free so the precedence matrix is unit-testable.
#[cfg(test)]
pub fn resolve_personal_from_overrides(
    platform: &[FeatureFlagOverride],
    org_rows: &[FeatureFlagOverride],
    memberships: &[(String, OrgRole)],
    user_id: &str,
) -> Vec<String> {
    resolve_personal_definitions(
        FEATURE_FLAGS
            .iter()
            .map(|d| (d.key, d.default_enabled, None)),
        platform,
        org_rows,
        memberships,
        user_id,
    )
}

pub(crate) fn resolve_personal_definitions<'a>(
    definitions: impl IntoIterator<Item = (&'a str, bool, Option<&'a str>)>,
    platform: &[FeatureFlagOverride],
    org_rows: &[FeatureFlagOverride],
    memberships: &[(String, OrgRole)],
    user_id: &str,
) -> Vec<String> {
    let mut enabled_keys = Vec::new();
    for (key, default_enabled, definition_id) in definitions {
        let mut enabled = pick_override(platform, key, FlagTargetKind::Global, None, definition_id)
            .unwrap_or_else(|| match followed_definition(key, definition_id) {
                Some(followed) => !resolve_personal_definitions(
                    [(followed.key, followed.default_enabled, None)],
                    platform,
                    org_rows,
                    memberships,
                    user_id,
                )
                .is_empty(),
                None => default_enabled,
            });
        if let Some(org_value) =
            resolve_org_membership_override(org_rows, key, memberships, user_id, definition_id)
        {
            enabled = org_value;
        }
        if let Some(personal_value) = pick_override(
            platform,
            key,
            FlagTargetKind::User,
            Some(user_id),
            definition_id,
        ) {
            enabled = personal_value;
        }
        if enabled {
            enabled_keys.push(key.to_string());
        }
    }
    enabled_keys
}

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AuthoringUnavailableReason {
    FlagOff,
    ReadinessMissing,
}

/// The caller has already established the org Admin's management permission.
pub(crate) async fn org_admin_authoring_unavailable_reason(
    db: &mongodb::Database,
    actor: &str,
    org: &str,
    key: &str,
) -> AppResult<Option<AuthoringUnavailableReason>> {
    let enabled = resolve_enabled_features(db, org, actor, OrgRole::Admin).await?;
    if !enabled.iter().any(|candidate| candidate == key) {
        return Ok(Some(AuthoringUnavailableReason::FlagOff));
    }
    match super::security_readiness_service::require_serving(db, key).await {
        Ok(()) => Ok(None),
        Err(AppError::SecurityReadinessUnavailable) => {
            Ok(Some(AuthoringUnavailableReason::ReadinessMissing))
        }
        Err(e) => Err(e),
    }
}

/// Resolve enabled-flag keys for a member of an org (org context). Applies the
/// platform-global baseline, the org's own overrides, and platform user overrides.
pub async fn resolve_enabled_features(
    db: &mongodb::Database,
    org_user_id: &str,
    member_user_id: &str,
    role: OrgRole,
) -> AppResult<Vec<String>> {
    let org = list_overrides(db, org_user_id).await?;
    let global = list_platform_overrides(db).await?;
    let definitions = list_definitions(db).await?;
    Ok(resolve_definitions_from_overrides(
        definitions
            .iter()
            .map(|d| (d.key.as_str(), d.default_enabled, d.id.as_deref())),
        &global,
        &org,
        member_user_id,
        role,
    ))
}

/// A cleared deny must pass readiness if it restores an enabled parent. For a
/// flag that follows another one, the overrides of both decide.
pub(super) async fn clear_enables_inherited_override(
    db: &mongodb::Database,
    session: &mut mongodb::ClientSession,
    key: &str,
    kind: FlagTargetKind,
    target: Option<&str>,
) -> AppResult<bool> {
    use crate::models::org_membership::{COLLECTION_NAME as MEMBERS, OrgMembership};
    let rows = db.collection::<FeatureFlagOverride>(COLLECTION_NAME);
    let keys = with_followed(&[key]);
    let follows = keys.len() > 1;
    if kind != FlagTargetKind::User {
        let mut filter = doc! {"flag_key":{"$in":&keys},"definition_id":null,"enabled":true};
        if !follows {
            if kind != FlagTargetKind::Org {
                return Ok(false);
            }
            filter.extend(doc! {"org_user_id":null,"target_kind":"global"});
        }
        return Ok(rows
            .find_one(filter)
            .session(&mut *session)
            .await?
            .is_some());
    }
    let actor = target.ok_or_else(|| AppError::BadRequest("Missing user target".into()))?;
    let mut cursor = rows
        .find(
            doc! {"flag_key":{"$in":&keys},"definition_id":null,"org_user_id":null,
            "$or":[{"target_kind":"global"},{"target_kind":"user","target_key":actor}]},
        )
        .session(&mut *session)
        .await?;
    let platform: Vec<FeatureFlagOverride> = cursor.stream(&mut *session).try_collect().await?;
    let default_enabled = find_flag(key).is_some_and(|flag| flag.default_enabled);
    let mut cursor = db
        .collection::<OrgMembership>(MEMBERS)
        .find(doc! {"member_user_id":actor,"revoked_at":null})
        .session(&mut *session)
        .await?;
    let memberships: Vec<OrgMembership> = cursor.stream(&mut *session).try_collect().await?;
    if memberships.is_empty() {
        return Ok(!resolve_personal_definitions(
            [(key, default_enabled, None)],
            &platform,
            &[],
            &[],
            actor,
        )
        .is_empty());
    }
    let orgs: Vec<_> = memberships.iter().map(|m| &m.org_user_id).collect();
    let mut cursor = rows
        .find(doc! {"flag_key":{"$in":&keys},"definition_id":null,"org_user_id":{"$in":orgs}})
        .session(&mut *session)
        .await?;
    let mut by_org: HashMap<String, Vec<FeatureFlagOverride>> = HashMap::new();
    while let Some(row) = cursor.next(&mut *session).await.transpose()? {
        if let Some(org) = &row.org_user_id {
            by_org.entry(org.clone()).or_default().push(row);
        }
    }
    Ok(memberships.iter().any(|m| {
        let overrides = by_org.get(&m.org_user_id).map_or(&[][..], Vec::as_slice);
        !resolve_definitions_from_overrides(
            [(key, default_enabled, None)],
            &platform,
            overrides,
            actor,
            m.role,
        )
        .is_empty()
    }))
}

/// Resolve enabled-flag keys for a user in the personal (non-org) context.
/// Delivered on `GET /users/me`. Org-aware: evaluates matching rows from every
/// org the user is an active member of, applying the same specificity
/// precedence as org-context resolution. An org-level disable therefore
/// overrides a global enable for that member unless a more-specific user
/// override applies.
pub async fn resolve_personal_features(
    db: &mongodb::Database,
    user_id: &str,
) -> AppResult<Vec<String>> {
    Ok(personal_feature_snapshot(db, user_id).await?.enabled)
}

pub(crate) struct PersonalFeatures {
    pub enabled: Vec<String>,
    pub memberships: Vec<crate::models::org_membership::OrgMembership>,
}

pub(crate) async fn personal_feature_snapshot(
    db: &mongodb::Database,
    user_id: &str,
) -> AppResult<PersonalFeatures> {
    let scoped_rows = async {
        let memberships = org_service::list_memberships_for_member(db, user_id, false).await?;

        // One query for the platform rows (`org_user_id: null`) plus every
        // membership org's rows — no per-org fan-out on the hot /users/me path.
        let mut scope_keys: Vec<bson::Bson> = vec![bson::Bson::Null];
        scope_keys.extend(
            memberships
                .iter()
                .map(|m| bson::Bson::String(m.org_user_id.clone())),
        );
        let rows: Vec<FeatureFlagOverride> = db
            .collection::<FeatureFlagOverride>(COLLECTION_NAME)
            .find(doc! { "org_user_id": { "$in": scope_keys } })
            .await?
            .try_collect()
            .await?;
        Ok((memberships, rows))
    };
    let ((memberships, rows), definitions) = tokio::try_join!(scoped_rows, list_definitions(db))?;
    let (org_rows, platform): (Vec<_>, Vec<_>) =
        rows.into_iter().partition(|row| row.org_user_id.is_some());
    let membership_roles: Vec<(String, OrgRole)> = memberships
        .iter()
        .map(|m| (m.org_user_id.clone(), m.role))
        .collect();

    let enabled = resolve_personal_definitions(
        definitions
            .iter()
            .map(|d| (d.key.as_str(), d.default_enabled, d.id.as_deref())),
        &platform,
        &org_rows,
        &membership_roles,
        user_id,
    );
    Ok(PersonalFeatures {
        enabled,
        memberships,
    })
}

/// Resolve built-in flags for one bounded page, sharing the same membership
/// and override reads. Apply precisely the personal precedence rules.
pub(crate) async fn personal_batch(
    db: &mongodb::Database,
    owners: &[&str],
    keys: &[&str],
) -> AppResult<HashSet<String>> {
    personal_batch_in_session(db, owners, keys, None).await
}

pub(crate) async fn personal_batch_in_session(
    db: &mongodb::Database,
    owners: &[&str],
    keys: &[&str],
    session: Option<&mut mongodb::ClientSession>,
) -> AppResult<HashSet<String>> {
    let definitions = keys
        .iter()
        .map(|k| {
            find_flag(k)
                .map(|d| (d.key, d.default_enabled, None))
                .ok_or_else(|| AppError::Internal("Unknown built-in flag".into()))
        })
        .collect::<AppResult<Vec<_>>>()?;
    Ok(personal_page_in_session(db, owners, &definitions, session)
        .await?
        .into_iter()
        .filter_map(|(id, enabled)| (enabled.len() == keys.len()).then_some(id))
        .collect())
}

/// Read memberships and relevant overrides once for a bounded page of people.
pub(crate) async fn personal_page(
    db: &mongodb::Database,
    owners: &[&str],
    definitions: &[(&str, bool, Option<&str>)],
) -> AppResult<HashMap<String, Vec<String>>> {
    personal_page_in_session(db, owners, definitions, None).await
}

async fn personal_page_in_session(
    db: &mongodb::Database,
    owners: &[&str],
    definitions: &[(&str, bool, Option<&str>)],
    mut session: Option<&mut mongodb::ClientSession>,
) -> AppResult<HashMap<String, Vec<String>>> {
    use crate::models::org_membership::{self, OrgMembership};
    if owners.is_empty() {
        return Ok(HashMap::new());
    }
    let keys: Vec<_> = definitions.iter().map(|d| d.0).collect();
    let members = db.collection::<OrgMembership>(org_membership::COLLECTION_NAME);
    let query = members.find(doc! {"member_user_id":{"$in":owners},"revoked_at":null});
    let memberships: Vec<_> = match session.as_deref_mut() {
        Some(tx) => {
            query
                .session(&mut *tx)
                .await?
                .stream(tx)
                .try_collect()
                .await?
        }
        None => query.await?.try_collect().await?,
    };
    let mut scopes = vec![bson::Bson::Null];
    let mut roles: HashMap<String, Vec<_>> = HashMap::new();
    for m in memberships {
        scopes.push(m.org_user_id.clone().into());
        roles
            .entry(m.member_user_id)
            .or_default()
            .push((m.org_user_id, m.role));
    }
    let mut filter = doc! {
        "org_user_id":{"$in":scopes},"flag_key":{"$in":with_followed(&keys)},
        "$or":[{"target_kind":{"$ne":"user"}},{"target_key":{"$in":owners}}]
    };
    if definitions.iter().all(|d| d.2.is_none()) {
        filter.insert("definition_id", bson::Bson::Null);
    }
    let overrides = db.collection::<FeatureFlagOverride>(COLLECTION_NAME);
    let query = overrides.find(filter);
    let rows: Vec<_> = match session {
        Some(tx) => {
            query
                .session(&mut *tx)
                .await?
                .stream(tx)
                .try_collect()
                .await?
        }
        None => query.await?.try_collect().await?,
    };
    let (org, platform): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.org_user_id.is_some());
    Ok(owners
        .iter()
        .map(|&id| {
            let enabled = resolve_personal_definitions(
                definitions.iter().copied(),
                &platform,
                &org,
                roles.get(id).map_or(&[], Vec::as_slice),
                id,
            );
            (id.to_owned(), enabled)
        })
        .collect())
}

/// Resolve just the built-in diagnostics flag, sharing its override snapshot
/// with the global kill switch. No definition inventory or per-org fan-out.
pub(crate) async fn resolve_crash_reporting(
    db: &mongodb::Database,
    user_id: &str,
) -> AppResult<(bool, bool)> {
    let memberships = org_service::list_memberships_for_member(db, user_id, false).await?;
    let mut scopes = vec![bson::Bson::Null];
    scopes.extend(
        memberships
            .iter()
            .map(|m| bson::Bson::String(m.org_user_id.clone())),
    );
    let rows: Vec<FeatureFlagOverride> = db
        .collection(COLLECTION_NAME)
        .find(doc! {
            "flag_key": CRASH_REPORTS_FLAG_KEY,
            "definition_id": null,
            "org_user_id": {"$in": scopes}
        })
        .await?
        .try_collect()
        .await?;
    let (org, platform): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.org_user_id.is_some());
    let killed = platform
        .iter()
        .any(|r| r.target_kind == FlagTargetKind::Global && r.target_key.is_none() && !r.enabled);
    let roles: Vec<_> = memberships
        .into_iter()
        .map(|m| (m.org_user_id, m.role))
        .collect();
    let enabled = resolve_personal_definitions(
        [(CRASH_REPORTS_FLAG_KEY, false, None)],
        &platform,
        &org,
        &roles,
        user_id,
    )
    .iter()
    .any(|k| k == CRASH_REPORTS_FLAG_KEY);
    Ok((enabled, killed))
}

pub async fn oauth_refresh_client_auth_enforced(db: &mongodb::Database) -> AppResult<bool> {
    global_flag_enabled(db, &OAUTH_REFRESH_CLIENT_AUTH_FLAG).await
}

/// Global feature flags returned on `GET /api/v1/public/config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicConfigFlags {
    pub invite_code_required: bool,
    pub mobile_new_domains: bool,
}

/// Read global flags surfaced on `GET /api/v1/public/config` in one indexed
/// query to avoid sequential database round-trips on the unauthenticated path.
pub async fn public_config_flags(db: &mongodb::Database) -> AppResult<PublicConfigFlags> {
    #[derive(serde::Deserialize)]
    struct GlobalFlagProjection {
        flag_key: String,
        enabled: bool,
    }

    let rows: Vec<GlobalFlagProjection> = db
        .collection::<GlobalFlagProjection>(COLLECTION_NAME)
        .find(doc! {
            "org_user_id": bson::Bson::Null,
            "flag_key": { "$in": [INVITATION_CODE_FLAG.key, MOBILE_NEW_DOMAINS_FLAG.key] },
            "definition_id": null,
            "target_kind": FlagTargetKind::Global.as_str(),
            "target_key": bson::Bson::Null,
        })
        .projection(doc! { "_id": 0, "flag_key": 1, "enabled": 1 })
        .limit(2)
        .await?
        .try_collect()
        .await?;
    let enabled_for = |flag: &FeatureFlagDef| {
        rows.iter()
            .find(|row| row.flag_key == flag.key)
            .map(|row| row.enabled)
            .unwrap_or(flag.default_enabled)
    };
    Ok(PublicConfigFlags {
        invite_code_required: enabled_for(&INVITATION_CODE_FLAG),
        mobile_new_domains: enabled_for(&MOBILE_NEW_DOMAINS_FLAG),
    })
}

/// Signup has no user or organization yet, so only the global override applies.
pub async fn invitation_code_required(db: &mongodb::Database) -> AppResult<bool> {
    global_flag_enabled(db, &INVITATION_CODE_FLAG).await
}

/// Read by unauthenticated mobile launches, so only the global override applies.
#[cfg(test)]
pub async fn mobile_new_domains_enabled(db: &mongodb::Database) -> AppResult<bool> {
    global_flag_enabled(db, &MOBILE_NEW_DOMAINS_FLAG).await
}

/// Resolve live for each retry pass; turning off shared Lago writes needs no redeploy.
pub async fn cma_sandbox_rate_sync_enabled(db: &mongodb::Database) -> AppResult<bool> {
    global_flag_enabled(db, &CMA_SANDBOX_RATE_SYNC_FLAG).await
}

pub async fn app_token_management_enforced(db: &mongodb::Database) -> AppResult<bool> {
    global_flag_enabled(db, &APP_TOKEN_MANAGEMENT_FLAG).await
}

pub async fn oauth_exact_redirects_enforced(db: &mongodb::Database) -> AppResult<bool> {
    global_flag_enabled(db, &OAUTH_EXACT_REDIRECTS_FLAG).await
}

pub(crate) async fn channel_guest_access_enabled(db: &mongodb::Database) -> AppResult<bool> {
    global_flag_enabled(db, &CHANNEL_GUEST_ACCESS_FLAG).await
}

pub(crate) async fn credit_offers_enabled(db: &mongodb::Database) -> AppResult<bool> {
    global_flag_enabled(db, &CLAIMS_REFILLS_FLAG).await
}

async fn global_flag_enabled(db: &mongodb::Database, flag: &FeatureFlagDef) -> AppResult<bool> {
    let override_row = db
        .collection::<FeatureFlagOverride>(COLLECTION_NAME)
        .find_one(doc! {
            "org_user_id": bson::Bson::Null,
            "flag_key": flag.key,
            "definition_id": null,
            "target_kind": FlagTargetKind::Global.as_str(),
            "target_key": bson::Bson::Null,
        })
        .await?;
    Ok(override_row
        .map(|row| row.enabled)
        .unwrap_or(flag.default_enabled))
}

/// Whether the billing rollout flag is enabled for a billing owner.
///
/// Personal wallets use the person's active org memberships; org wallets use
/// that org's overrides. Both apply `default -> global -> org -> user`, including
/// the acting person's platform user override as the final value.
pub async fn billing_rollout_enabled(
    db: &mongodb::Database,
    billing_owner_id: &str,
    actor_user_id: &str,
) -> AppResult<bool> {
    let enabled = if billing_owner_id == actor_user_id {
        resolve_personal_features(db, billing_owner_id).await?
    } else {
        let org = list_overrides(db, billing_owner_id).await?;
        let global = list_platform_overrides(db).await?;
        resolve_from_overrides(&global, &org, actor_user_id, OrgRole::Member)
    };
    Ok(enabled.iter().any(|key| key == BILLING_FLAG_KEY))
}

/// Whether a grant recipient is covered by the billing rollout.
///
/// Person recipients use the same personal feature resolution as their
/// billing page. Organization recipients use the org-wide member baseline;
/// legacy member-specific overrides may still make an individual member's
/// result more specific until startup migration removes those rows.
pub async fn billing_recipient_rollout_enabled(
    db: &mongodb::Database,
    recipient: &User,
) -> AppResult<bool> {
    let enabled = if recipient.user_type.is_org() {
        resolve_enabled_features(db, &recipient.id, "", OrgRole::Member).await?
    } else {
        resolve_personal_features(db, &recipient.id).await?
    };
    Ok(enabled.iter().any(|key| key == BILLING_FLAG_KEY))
}

/// Whether a personal-surface flag is on for a person: default, global,
/// matching org scopes, then their own override (as on `/users/me`).
pub async fn personal_flag_enabled(
    db: &mongodb::Database,
    user_id: &str,
    flag_key: &str,
) -> AppResult<bool> {
    // The live-turn gate runs again at each dispatch boundary. Read its
    // current overrides each time without loading the entire feature catalog.
    let keys = if flag_key == ASSISTANT_LIVE_TURN_GATE_FLAG_KEY {
        personal_flags_enabled(db, user_id, &[ASSISTANT_LIVE_TURN_GATE_FLAG_KEY]).await?
    } else {
        resolve_personal_features(db, user_id).await?
    };
    Ok(snapshot_flag_enabled(db, user_id, &keys, flag_key).await)
}

/// Keep the same readiness diagnostics for previously resolved prompt candidates.
pub(super) async fn snapshot_flag_enabled(
    db: &mongodb::Database,
    user_id: &str,
    keys: &[String],
    flag_key: &str,
) -> bool {
    let enabled = keys.iter().any(|key| key == flag_key);
    if enabled && super::security_readiness_service::CAPABILITIES.contains(&flag_key) {
        warn_if_flag_in_effect_unready(db, user_id, flag_key).await;
    }
    enabled
}

const UNREADY_FLAG_EVENT: &str = "security_readiness_flag_in_effect_unready";
const UNREADY_FLAG_INTERVAL: Duration = Duration::from_secs(60);
static UNREADY_FLAG_THROTTLE: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

#[cfg(test)]
pub(crate) fn reset_unready_flag_throttle() {
    UNREADY_FLAG_THROTTLE
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

/// Readiness gates admin activation; existing flag reads remain available.
/// Throttle locally before diagnostic I/O, then share a one-minute emission
/// window per flag across replicas so enabled flags that cannot serve remain visible.
pub(super) async fn warn_if_flag_in_effect_unready(
    db: &mongodb::Database,
    user_id: &str,
    flag_key: &str,
) {
    let throttle_key = flag_key.to_owned();
    // Isolated test databases model independent deployments in one process.
    #[cfg(test)]
    let throttle_key = format!("{}:{throttle_key}", db.name());
    {
        let mut attempts = UNREADY_FLAG_THROTTLE
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        if attempts
            .get(&throttle_key)
            .is_some_and(|last| now.duration_since(*last) < UNREADY_FLAG_INTERVAL)
        {
            return;
        }
        attempts.insert(throttle_key, now);
    }
    match super::coordination_service::RateWindowStore::admit(
        db,
        UNREADY_FLAG_EVENT,
        flag_key,
        1,
        UNREADY_FLAG_INTERVAL,
    )
    .await
    {
        Ok(admission) if admission.allowed => {}
        Ok(_) => return,
        Err(error) => {
            tracing::debug!(flag_key, %error, "Flag readiness diagnostic rate window unavailable");
            return;
        }
    }
    let report = match super::security_readiness_service::serving_report(db, flag_key).await {
        Ok(report) if !report.serving_ready => report,
        Ok(_) => return,
        Err(error) => {
            tracing::debug!(flag_key, %error, "Flag readiness diagnostic unavailable");
            return;
        }
    };
    tracing::warn!(flag_key, user_id, activated = report.activated, blockers = ?report.blockers, serving_blockers = ?report.serving_blockers, "Readiness-gated flag is enabled but its capability cannot serve");
    let _ = super::audit_service::log_actor_event(
        db.clone(),
        &super::audit_service::AuditActor {
            user_id: user_id.to_owned(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        },
        UNREADY_FLAG_EVENT,
        Some(serde_json::json!({
            "flag_key": flag_key,
            "user_id": user_id,
            "blockers": report.blockers,
            "ready": report.ready,
            "serving_ready": report.serving_ready,
            "serving_blockers": report.serving_blockers,
            "roster_warnings": report.roster_warnings,
            "activated": report.activated,
            "active_since": report.active_since,
        })),
    )
    .await;
}

/// Who a flag can be on for, so background work can skip a flag nobody has
/// turned on and narrow one piloted on a few people: `None` when it may be on
/// for anyone (on by default, or enabled globally or for an org), else exactly
/// the people with a personal enabling override (empty: nobody). A flag that
/// follows another one can be on for the people of both.
pub async fn flag_enabled_people(
    db: &mongodb::Database,
    flag_key: &str,
) -> AppResult<Option<Vec<String>>> {
    let definition = get_definition(db, flag_key).await?;
    let followed = followed_definition(flag_key, definition.id.as_deref());
    if definition.default_enabled || followed.is_some_and(|flag| flag.default_enabled) {
        return Ok(None);
    }
    let key = match followed {
        Some(followed) => bson::bson!({"$in": [flag_key, followed.key]}),
        None => flag_key.into(),
    };
    let rows: Vec<FeatureFlagOverride> = db
        .collection::<FeatureFlagOverride>(COLLECTION_NAME)
        .find(doc! { "flag_key": key, "definition_id": definition.id, "enabled": true })
        .await?
        .try_collect()
        .await?;
    Ok(personal_targets(rows.iter()))
}

fn personal_targets<'a>(
    rows: impl Iterator<Item = &'a FeatureFlagOverride>,
) -> Option<Vec<String>> {
    rows.map(
        |row| match (&row.org_user_id, row.target_kind, &row.target_key) {
            (None, FlagTargetKind::User, Some(id)) => Some(id.clone()),
            _ => None,
        },
    )
    .collect()
}

/// The transport sweep uses built-in definitions only. Preserve platform order
/// and widen selection for any default, global or organization enablement.
pub(crate) async fn gateway_targets(db: &mongodb::Database) -> AppResult<Vec<Option<Vec<String>>>> {
    let keys: Vec<_> = NYXBOT_GATEWAY_FLAGS.iter().map(|&(_, key)| key).collect();
    let rows: Vec<FeatureFlagOverride> = db
        .collection(COLLECTION_NAME)
        .find(doc! {"flag_key":{"$in":with_followed(&keys)},"definition_id":null,"enabled":true})
        .batch_size(512)
        .await?
        .try_collect()
        .await?;
    keys.into_iter()
        .map(|key| {
            let definition =
                find_flag(key).ok_or_else(|| AppError::Internal("Unknown gateway flag".into()))?;
            let followed = followed_definition(key, None);
            if definition.default_enabled || followed.is_some_and(|d| d.default_enabled) {
                return Ok(None);
            }
            Ok(personal_targets(rows.iter().filter(|row| {
                row.flag_key == key || followed.is_some_and(|d| d.key == row.flag_key)
            })))
        })
        .collect()
}

/// Share one bounded rollout read across code-declared, default-off flags.
/// Join active memberships before returning only applicable requested overrides.
pub(crate) fn personal_flags_enabled<'a>(
    db: &'a mongodb::Database,
    person: &'a str,
    keys: &'a [&'a str],
) -> futures::future::BoxFuture<'a, AppResult<Vec<String>>> {
    // Keep the targeted-resolution future behind one shared boundary in
    // the large native-tool and runtime async state machines.
    Box::pin(personal_flags_enabled_inner(db, person, keys))
}

async fn personal_flags_enabled_inner(
    db: &mongodb::Database,
    person: &str,
    keys: &[&str],
) -> AppResult<Vec<String>> {
    let rows: Vec<ScopedOverride> = db
        .collection::<FeatureFlagOverride>(COLLECTION_NAME)
        .aggregate(scoped_overrides(person, keys)?)
        .with_type::<ScopedOverride>()
        .await?
        .try_collect()
        .await?;
    Ok(resolve_scoped_overrides(person, keys, rows))
}

#[derive(serde::Deserialize)]
pub(super) struct ScopedOverride {
    #[serde(flatten)]
    row: FeatureFlagOverride,
    membership_role: Option<OrgRole>,
}

pub(super) fn scoped_overrides(person: &str, keys: &[&str]) -> AppResult<Vec<bson::Document>> {
    for key in keys {
        if find_flag(key).is_none_or(|definition| definition.default_enabled) {
            return Err(AppError::Internal("Expected default-off code flags".into()));
        }
    }
    // Exclude unrelated orgs and people before cursor batching. The indexed
    // membership join stays inside this command, including for flag-off people.
    // Explicit disables can override a global or organization enable.
    Ok(vec![
        doc! {"$match": {
            "flag_key":{"$in":with_followed(keys)}, "definition_id":null,
            "$or":[
                {"org_user_id":{"$ne":null},"$or":[
                    {"target_kind":{"$in":["org","role"]}},
                    {"target_kind":"user","target_key":person},
                ]},
                {"org_user_id":null,"target_kind":"global","target_key":null},
                {"org_user_id":null,"target_kind":"user","target_key":person},
            ],
        }},
        doc! {"$lookup": {
            "from": crate::models::org_membership::COLLECTION_NAME,
            "localField":"org_user_id", "foreignField":"org_user_id",
            "pipeline":[
                {"$match":{"member_user_id":person,"revoked_at":null}},
                {"$project":{"_id":0,"role":1}},
            ],
            "as":"membership",
        }},
        doc! {"$set":{
            "membership_role":{"$arrayElemAt":["$membership.role",0]},
        }},
        doc! {"$match":{"$or":[
            {"org_user_id":null},
            {"membership_role":{"$exists":true},"$expr":{"$or":[
                {"$ne":["$target_kind","role"]},
                {"$eq":["$target_key","$membership_role"]},
            ]}},
        ]}},
        doc! {"$unset":"membership"},
    ])
}

pub(super) fn resolve_scoped_overrides(
    person: &str,
    keys: &[&str],
    rows: Vec<ScopedOverride>,
) -> Vec<String> {
    let memberships: Vec<_> = rows
        .iter()
        .filter_map(|row| Some((row.row.org_user_id.clone()?, row.membership_role?)))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let (org_rows, platform): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .map(|row| row.row)
        .partition(|row| row.org_user_id.is_some());
    resolve_personal_definitions(
        keys.iter().map(|key| (*key, false, None)),
        &platform,
        &org_rows,
        &memberships,
        person,
    )
}

// ─────────────────────────────────────────────────────────────────────────────
// Management (platform admin)
// ─────────────────────────────────────────────────────────────────────────────

/// All override rows for an org.
pub async fn list_overrides(
    db: &mongodb::Database,
    org_user_id: &str,
) -> AppResult<Vec<FeatureFlagOverride>> {
    let rows: Vec<FeatureFlagOverride> = db
        .collection::<FeatureFlagOverride>(COLLECTION_NAME)
        .find(doc! { "org_user_id": org_user_id })
        .await?
        .try_collect()
        .await?;
    Ok(rows)
}

/// All platform-level override rows: global rollout + personal (org-less) user
/// overrides. These have `org_user_id` unset (`null`), so an org-scoped
/// `list_overrides` never returns them and vice versa.
pub async fn list_platform_overrides(
    db: &mongodb::Database,
) -> AppResult<Vec<FeatureFlagOverride>> {
    let rows: Vec<FeatureFlagOverride> = db
        .collection::<FeatureFlagOverride>(COLLECTION_NAME)
        .find(doc! { "org_user_id": bson::Bson::Null })
        .await?
        .try_collect()
        .await?;
    Ok(rows)
}

/// Safe user fields used to enrich platform-admin feature-flag responses.
#[derive(Clone, Debug)]
pub struct PlatformOverrideUserDisplay {
    pub email: String,
    pub display_name: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct PlatformOverrideUserProjection {
    #[serde(rename = "_id")]
    id: String,
    email: String,
    #[serde(default)]
    display_name: Option<String>,
}

/// Resolve every user referenced by platform overrides in one projected query.
/// Deleted users are absent and become null display fields in the response.
pub async fn fetch_platform_override_users(
    db: &mongodb::Database,
    overrides: &[FeatureFlagOverride],
) -> AppResult<HashMap<String, PlatformOverrideUserDisplay>> {
    let user_ids: HashSet<&str> = overrides
        .iter()
        .filter(|row| row.target_kind == FlagTargetKind::User)
        .filter_map(|row| row.target_key.as_deref())
        .collect();
    if user_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let cursor = db
        .collection::<PlatformOverrideUserProjection>(USERS)
        .find(doc! { "_id": { "$in": user_ids.into_iter().collect::<Vec<_>>() } })
        .projection(doc! { "_id": 1, "email": 1, "display_name": 1 })
        .await?;
    let users: Vec<PlatformOverrideUserProjection> = cursor.try_collect().await?;
    Ok(users
        .into_iter()
        .map(|user| {
            (
                user.id,
                PlatformOverrideUserDisplay {
                    email: user.email,
                    display_name: user.display_name,
                },
            )
        })
        .collect())
}

pub struct RolloutTargetDisplay {
    pub id: String,
    pub email: String,
    pub display_name: Option<String>,
    pub slug: Option<String>,
}

pub async fn search_rollout_targets(
    db: &mongodb::Database,
    kind: &str,
    search: Option<&str>,
    limit: u32,
) -> AppResult<Vec<RolloutTargetDisplay>> {
    search_accounts(db, kind, search, limit.clamp(1, 20), None, None).await
}

pub(crate) async fn search_accounts(
    db: &mongodb::Database,
    kind: &str,
    search: Option<&str>,
    limit: u32,
    after: Option<&str>,
    only_id: Option<&str>,
) -> AppResult<Vec<RolloutTargetDisplay>> {
    let mut filter = match kind {
        "person" => doc! { "user_type": { "$ne": "org" } },
        "org" => doc! { "user_type": "org" },
        _ => return Err(AppError::BadRequest("kind must be person or org".into())),
    };
    filter.insert("is_active", true);
    if let Some(id) = only_id {
        filter.insert("_id", id);
    } else if let Some(cursor) = after {
        filter.insert("_id", doc! {"$gt": cursor});
    }
    if let Some(search) = search.map(str::trim).filter(|value| !value.is_empty()) {
        if search.len() > 128 {
            return Err(AppError::BadRequest("search is too long".into()));
        }
        let pattern = regex::escape(search);
        filter.insert(
            "$or",
            vec![
                doc! { "_id": search },
                doc! { "email": { "$regex": &pattern, "$options": "i" } },
                doc! { "display_name": { "$regex": &pattern, "$options": "i" } },
                doc! { "slug": { "$regex": &pattern, "$options": "i" } },
            ],
        );
    }
    let rows: Vec<bson::Document> = db
        .collection::<bson::Document>(USERS)
        .find(filter)
        .projection(doc! { "_id": 1, "email": 1, "display_name": 1, "slug": 1 })
        .sort(doc! { "_id": 1 })
        .limit(i64::from(limit))
        .await?
        .try_collect()
        .await?;
    rows.into_iter()
        .map(|row| {
            Ok(RolloutTargetDisplay {
                id: row
                    .get_str("_id")
                    .map_err(|_| AppError::Internal("Invalid rollout target id".into()))?
                    .to_owned(),
                email: row.get_str("email").unwrap_or_default().to_owned(),
                display_name: row.get_str("display_name").ok().map(str::to_owned),
                slug: row.get_str("slug").ok().map(str::to_owned),
            })
        })
        .collect()
}

/// The org-row upsert behind [`set_platform_org_override`]. Gates live on the
/// caller.
#[cfg(test)]
async fn upsert_override_row(
    db: &mongodb::Database,
    org_user_id: &str,
    flag_key: &str,
    target: &FlagTarget,
    enabled: bool,
    actor_id: &str,
) -> AppResult<FeatureFlagOverride> {
    let definition = get_definition(db, flag_key).await?;
    let now = bson::DateTime::from_chrono(Utc::now());
    let target_key = match target.key() {
        Some(k) => bson::Bson::String(k),
        None => bson::Bson::Null,
    };

    let row = db
        .collection::<FeatureFlagOverride>(COLLECTION_NAME)
        .find_one_and_update(
            doc! {
                "org_user_id": org_user_id,
                "flag_key": flag_key,
                "definition_id": definition.id.clone(),
                "target_kind": target.kind().as_str(),
                "target_key": target_key.clone(),
            },
            doc! {
                "$set": {
                    "enabled": enabled,
                    "updated_at": now,
                    "updated_by": actor_id,
                },
                "$setOnInsert": {
                    "_id": Uuid::new_v4().to_string(),
                    "org_user_id": org_user_id,
                    "flag_key": flag_key,
                    "definition_id": definition.id.clone(),
                    "target_kind": target.kind().as_str(),
                    "target_key": target_key,
                    "created_at": now,
                },
            },
        )
        .with_options(
            FindOneAndUpdateOptions::builder()
                .upsert(true)
                .return_document(ReturnDocument::After)
                .build(),
        )
        .await?
        .ok_or_else(|| {
            AppError::Internal("feature flag override upsert did not return the row".to_string())
        })?;

    if flag_key == CRASH_REPORTS_FLAG_KEY {
        super::crash_report_service::invalidate_rollout_cache(db).await;
    }
    Ok(row)
}

/// Upsert a platform-level override (staff-controlled). Only `Global` and
/// personal `User` targets are valid — org/role scopes require an org, and are
/// rejected here.
#[cfg(test)]
pub async fn set_platform_override(
    db: &mongodb::Database,
    flag_key: &str,
    target: &FlagTarget,
    enabled: bool,
    actor_id: &str,
) -> AppResult<FeatureFlagOverride> {
    let definition = get_definition(db, flag_key).await?;
    if is_global_only(flag_key) && !matches!(target, FlagTarget::Global) {
        return Err(AppError::BadRequest(format!(
            "{flag_key} supports only a global override"
        )));
    }
    if matches!(target, FlagTarget::Org | FlagTarget::Role(_)) {
        return Err(AppError::BadRequest(
            "org and role targets require an org; use the org feature-flag API".to_string(),
        ));
    }
    if let FlagTarget::User(user_id) = target {
        let exists = db
            .collection::<User>(USERS)
            .find_one(doc! { "_id": user_id })
            .await?
            .is_some();
        if !exists {
            return Err(AppError::NotFound("User not found".to_string()));
        }
    }

    if enabled {
        super::security_readiness_service::require_flag_enable(db, flag_key).await?;
    }
    let now = bson::DateTime::from_chrono(Utc::now());
    let target_key = match target.key() {
        Some(k) => bson::Bson::String(k),
        None => bson::Bson::Null,
    };

    let row = db
        .collection::<FeatureFlagOverride>(COLLECTION_NAME)
        .find_one_and_update(
            doc! {
                "org_user_id": bson::Bson::Null,
                "flag_key": flag_key,
                "definition_id": definition.id.clone(),
                "target_kind": target.kind().as_str(),
                "target_key": target_key.clone(),
            },
            doc! {
                "$set": {
                    "enabled": enabled,
                    "updated_at": now,
                    "updated_by": actor_id,
                },
                "$setOnInsert": {
                    "_id": Uuid::new_v4().to_string(),
                    "flag_key": flag_key,
                    "definition_id": definition.id.clone(),
                    "target_kind": target.kind().as_str(),
                    "target_key": target_key,
                    "created_at": now,
                },
            },
        )
        .with_options(
            FindOneAndUpdateOptions::builder()
                .upsert(true)
                .return_document(ReturnDocument::After)
                .build(),
        )
        .await?
        .ok_or_else(|| {
            AppError::Internal(
                "platform feature flag override upsert did not return the row".to_string(),
            )
        })?;
    if flag_key == CRASH_REPORTS_FLAG_KEY {
        super::crash_report_service::invalidate_rollout_cache(db).await;
    }
    Ok(row)
}

/// Clear a platform-level override. Returns the removed row when present.
#[cfg(test)]
pub async fn clear_platform_override(
    db: &mongodb::Database,
    flag_key: &str,
    target: &FlagTarget,
) -> AppResult<Option<FeatureFlagOverride>> {
    let definition = get_definition(db, flag_key).await?;
    let target_key = match target.key() {
        Some(k) => bson::Bson::String(k),
        None => bson::Bson::Null,
    };
    let row = db
        .collection::<FeatureFlagOverride>(COLLECTION_NAME)
        .find_one_and_delete(doc! {
            "org_user_id": bson::Bson::Null,
            "flag_key": flag_key,
            "definition_id": definition.id.clone(),
            "target_kind": target.kind().as_str(),
            "target_key": target_key,
        })
        .await?;
    if flag_key == CRASH_REPORTS_FLAG_KEY {
        super::crash_report_service::invalidate_rollout_cache(db).await;
    }
    Ok(row)
}

/// Upsert an org-wide override on behalf of platform staff — rollout targeting
/// for one org cohort. The target must be an existing org account (404
/// otherwise).
#[cfg(test)]
pub async fn set_platform_org_override(
    db: &mongodb::Database,
    org_user_id: &str,
    flag_key: &str,
    enabled: bool,
    actor_id: &str,
) -> AppResult<FeatureFlagOverride> {
    get_definition(db, flag_key).await?;
    if is_global_only(flag_key) {
        return Err(AppError::BadRequest(format!(
            "{flag_key} supports only a global override"
        )));
    }
    ensure_org_exists(db, org_user_id).await?;
    if enabled {
        super::security_readiness_service::require_flag_enable(db, flag_key).await?;
    }
    upsert_override_row(
        db,
        org_user_id,
        flag_key,
        &FlagTarget::Org,
        enabled,
        actor_id,
    )
    .await
}

/// Clear an org-wide override on behalf of platform staff. Returns the removed
/// row when present (idempotent otherwise).
#[cfg(test)]
pub async fn clear_platform_org_override(
    db: &mongodb::Database,
    org_user_id: &str,
    flag_key: &str,
) -> AppResult<Option<FeatureFlagOverride>> {
    let definition = get_definition(db, flag_key).await?;
    let row = db
        .collection::<FeatureFlagOverride>(COLLECTION_NAME)
        .find_one_and_delete(doc! {
            "org_user_id": org_user_id,
            "flag_key": flag_key,
                "definition_id": definition.id.clone(),
            "target_kind": FlagTargetKind::Org.as_str(),
            "target_key": bson::Bson::Null,
        })
        .await?;
    if flag_key == CRASH_REPORTS_FLAG_KEY {
        super::crash_report_service::invalidate_rollout_cache(db).await;
    }
    Ok(row)
}

pub(crate) async fn ensure_org_exists(db: &mongodb::Database, org_user_id: &str) -> AppResult<()> {
    let is_org = db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": org_user_id })
        .await?
        .map(|user| user.user_type.is_org())
        .unwrap_or(false);
    if !is_org {
        return Err(AppError::NotFound("Organization not found".to_string()));
    }
    Ok(())
}

/// Every org-wide (`target_kind = "org"`) override row across all orgs. Powers
/// the platform-admin list view only — resolution reads a single org's rows
/// via `list_overrides`, so this must never feed the resolver.
pub async fn list_all_org_scope_overrides(
    db: &mongodb::Database,
) -> AppResult<Vec<FeatureFlagOverride>> {
    let rows: Vec<FeatureFlagOverride> = db
        .collection::<FeatureFlagOverride>(COLLECTION_NAME)
        .find(doc! {
            "target_kind": FlagTargetKind::Org.as_str(),
            "org_user_id": { "$ne": bson::Bson::Null },
        })
        .await?
        .try_collect()
        .await?;
    Ok(rows)
}

/// Safe org fields used to enrich platform-admin feature-flag responses.
#[derive(Clone, Debug)]
pub struct PlatformOverrideOrgDisplay {
    pub display_name: Option<String>,
    pub slug: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct PlatformOverrideOrgProjection {
    #[serde(rename = "_id")]
    id: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    slug: Option<String>,
}

/// Resolve every org referenced by org-scope overrides in one projected query.
/// Deleted orgs are absent and become null display fields in the response.
pub async fn fetch_override_org_display(
    db: &mongodb::Database,
    overrides: &[FeatureFlagOverride],
) -> AppResult<HashMap<String, PlatformOverrideOrgDisplay>> {
    let org_ids: HashSet<&str> = overrides
        .iter()
        .filter_map(|row| row.org_user_id.as_deref())
        .collect();
    if org_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let cursor = db
        .collection::<PlatformOverrideOrgProjection>(USERS)
        .find(doc! { "_id": { "$in": org_ids.into_iter().collect::<Vec<_>>() } })
        .projection(doc! { "_id": 1, "display_name": 1, "slug": 1 })
        .await?;
    let orgs: Vec<PlatformOverrideOrgProjection> = cursor.try_collect().await?;
    Ok(orgs
        .into_iter()
        .map(|org| {
            (
                org.id,
                PlatformOverrideOrgDisplay {
                    display_name: org.display_name,
                    slug: org.slug,
                },
            )
        })
        .collect())
}

// ─────────────────────────────────────────────────────────────────────────────
// Metadata (admin-authored documentation)
// ─────────────────────────────────────────────────────────────────────────────

pub(crate) fn has_metadata(row: &FeatureFlagMetadata) -> bool {
    row.description.is_some()
        || row.owner.is_some()
        || row.group.is_some()
        || !row.tags.is_empty()
        || row.sunset
}

/// Upper bound on an admin-written flag description.
pub const MAX_FLAG_DESCRIPTION_LEN: usize = 512;
/// Upper bound on an admin-written flag owner (a person, team, or contact).
pub const MAX_FLAG_OWNER_LEN: usize = 128;

/// Trim a free-text metadata field, treating blank input as "cleared", and
/// enforce its length budget.
pub(crate) fn normalize_metadata_field(
    value: Option<&str>,
    max_len: usize,
    field: &str,
) -> AppResult<Option<String>> {
    let Some(trimmed) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > max_len {
        return Err(AppError::BadRequest(format!(
            "{field} must be at most {max_len} characters"
        )));
    }
    Ok(Some(trimmed.to_string()))
}

/// Every metadata row, keyed by flag key. Rows for flags that have since left
/// the registry are dropped so a stale row can never resurrect a retired flag.
pub async fn list_metadata(
    db: &mongodb::Database,
) -> AppResult<HashMap<String, FeatureFlagMetadata>> {
    let rows: Vec<FeatureFlagMetadata> = db
        .collection::<FeatureFlagMetadata>(METADATA_COLLECTION)
        .find(doc! {})
        .await?
        .try_collect()
        .await?;
    let keys: HashMap<String, Option<String>> = list_definitions(db)
        .await?
        .into_iter()
        .map(|def| (def.key, def.id))
        .collect();
    Ok(rows
        .into_iter()
        .filter(|row| {
            keys.get(&row.flag_key)
                .is_some_and(|id| id == &row.definition_id)
                && has_metadata(row)
        })
        .map(|row| (row.flag_key.clone(), row))
        .collect())
}

/// Replace the admin-authored description and owner for one flag.
///
/// Full-replace semantics: whatever is passed becomes the stored state, and a
/// blank or absent value clears that field. Clearing both fields deletes the
/// row entirely (the flag falls back to its code-declared description with no
/// owner) and returns `None`.
#[cfg(test)]
pub async fn set_metadata(
    db: &mongodb::Database,
    flag_key: &str,
    description: Option<&str>,
    owner: Option<&str>,
    actor_id: &str,
) -> AppResult<Option<FeatureFlagMetadata>> {
    let definition = get_definition(db, flag_key).await?;
    let description =
        normalize_metadata_field(description, MAX_FLAG_DESCRIPTION_LEN, "description")?;
    let owner = normalize_metadata_field(owner, MAX_FLAG_OWNER_LEN, "owner")?;

    let collection = db.collection::<FeatureFlagMetadata>(METADATA_COLLECTION);
    if description.is_none() && owner.is_none() {
        collection
            .find_one_and_delete(
                doc! { "flag_key": flag_key, "definition_id": definition.id.clone() },
            )
            .await?;
        return Ok(None);
    }

    let now = bson::DateTime::from_chrono(Utc::now());
    let row = collection
        .find_one_and_update(
            doc! { "flag_key": flag_key, "definition_id": definition.id.clone() },
            doc! {
                "$set": {
                    "description": description.clone().map(bson::Bson::String).unwrap_or(bson::Bson::Null),
                    "owner": owner.clone().map(bson::Bson::String).unwrap_or(bson::Bson::Null),
                    "updated_at": now,
                    "updated_by": actor_id,
                },
                "$setOnInsert": {
                    "_id": Uuid::new_v4().to_string(),
                    "flag_key": flag_key,
                    "definition_id": definition.id.clone(),
                    "created_at": now,
                },
            },
        )
        .with_options(
            FindOneAndUpdateOptions::builder()
                .upsert(true)
                .return_document(ReturnDocument::After)
                .build(),
        )
        .await?
        .ok_or_else(|| {
            AppError::Internal("feature flag metadata upsert did not return the row".to_string())
        })?;
    Ok(Some(row))
}

/// Sparse metadata update. Keep empty rows internally so a concurrent disjoint
/// write cannot be deleted by cleanup after the update.
#[cfg(test)]
pub async fn patch_metadata(
    db: &mongodb::Database,
    flag_key: &str,
    description: Option<Option<&str>>,
    owner: Option<Option<&str>>,
    actor_id: &str,
) -> AppResult<Option<FeatureFlagMetadata>> {
    let definition = get_definition(db, flag_key).await?;
    let collection = db.collection::<FeatureFlagMetadata>(METADATA_COLLECTION);
    let mut set = doc! {};
    for (field, value, limit) in [
        ("description", description, MAX_FLAG_DESCRIPTION_LEN),
        ("owner", owner, MAX_FLAG_OWNER_LEN),
    ] {
        if let Some(value) = value {
            let value = normalize_metadata_field(value, limit, field)?;
            set.insert(
                field,
                value.map(bson::Bson::String).unwrap_or(bson::Bson::Null),
            );
        }
    }
    let row = if set.is_empty() {
        collection
            .find_one(doc! { "flag_key": flag_key, "definition_id": definition.id.clone() })
            .await?
    } else {
        let now = bson::DateTime::from_chrono(Utc::now());
        let mut insert = doc! {
            "_id": Uuid::new_v4().to_string(), "flag_key": flag_key,
            "definition_id": definition.id.clone(), "created_at": now
        };
        for field in ["description", "owner"] {
            if !set.contains_key(field) {
                insert.insert(field, bson::Bson::Null);
            }
        }
        set.insert("updated_at", now);
        set.insert("updated_by", actor_id);
        collection
            .find_one_and_update(
                doc! { "flag_key": flag_key, "definition_id": definition.id.clone() },
                doc! { "$set": set, "$setOnInsert": insert },
            )
            .upsert(true)
            .return_document(ReturnDocument::After)
            .await?
    };
    Ok(row.filter(has_metadata))
}

/// Cascade helper: drop every override for an org (used when the org is deleted).
pub async fn delete_all_for_org(db: &mongodb::Database, org_user_id: &str) -> AppResult<()> {
    db.collection::<FeatureFlagOverride>(COLLECTION_NAME)
        .delete_many(doc! { "org_user_id": org_user_id })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::user::UserType;
    use crate::test_utils::{connect_test_database, test_user};

    fn override_row(
        org: Option<&str>,
        flag: &str,
        kind: FlagTargetKind,
        key: Option<&str>,
        enabled: bool,
    ) -> FeatureFlagOverride {
        FeatureFlagOverride {
            definition_id: None,
            id: Uuid::new_v4().to_string(),
            org_user_id: org.map(str::to_string),
            flag_key: flag.to_string(),
            target_kind: kind,
            target_key: key.map(str::to_string),
            enabled,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            updated_by: "actor".to_string(),
        }
    }

    #[tokio::test]
    async fn security_readiness_gates_admin_enable_for_global_user_and_org_overrides() {
        let db = connect_test_database("feature_flag_activation")
            .await
            .expect("configured Mongo required");
        let user = Uuid::new_v4().to_string();
        let org = Uuid::new_v4().to_string();
        for (id, kind) in [(&user, UserType::Person), (&org, UserType::Org)] {
            db.collection::<User>(USERS)
                .insert_one(test_user(id, kind))
                .await
                .unwrap();
        }
        // Ordinary flags retain enable/disable behavior without readiness.
        for enabled in [true, false] {
            for target in [FlagTarget::Global, FlagTarget::User(user.clone())] {
                assert_eq!(
                    set_platform_override(&db, "example_ui", &target, enabled, &user)
                        .await
                        .unwrap()
                        .enabled,
                    enabled
                );
            }
            assert_eq!(
                set_platform_org_override(&db, &org, "example_ui", enabled, &user)
                    .await
                    .unwrap()
                    .enabled,
                enabled
            );
        }
        for ready in [false, true] {
            if ready {
                super::super::security_readiness_service::ready_test_replica(&db).await;
            }
            for flag in FEATURE_FLAGS.iter().filter(|flag| {
                super::super::security_readiness_service::CAPABILITIES.contains(&flag.key)
            }) {
                for enabled in [true, false] {
                    let global =
                        set_platform_override(&db, flag.key, &FlagTarget::Global, enabled, &user)
                            .await;
                    let personal = set_platform_override(
                        &db,
                        flag.key,
                        &FlagTarget::User(user.clone()),
                        enabled,
                        &user,
                    )
                    .await;
                    let organization =
                        set_platform_org_override(&db, &org, flag.key, enabled, &user).await;
                    for (scoped, result) in
                        [(false, global), (true, personal), (true, organization)]
                    {
                        if scoped && is_global_only(flag.key) {
                            assert!(matches!(result, Err(AppError::BadRequest(message))
                                if message == format!("{} supports only a global override", flag.key)));
                        } else if enabled && !ready {
                            assert!(matches!(
                                result,
                                Err(AppError::SecurityReadinessUnavailable)
                            ));
                        } else {
                            assert_eq!(result.unwrap().enabled, enabled);
                        }
                    }
                }
            }
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn personal_flag_enabled_when_unready_throttles_per_flag_and_ignores_report_errors() {
        use super::super::security_readiness_service as readiness;
        use crate::models::audit_log::AuditLog;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tracing::instrument::WithSubscriber;
        use tracing_subscriber::prelude::*;

        struct CountDiagnostics {
            warnings: Arc<AtomicUsize>,
            errors: Arc<AtomicUsize>,
        }
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CountDiagnostics {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                if *event.metadata().level() == tracing::Level::WARN
                    && event.metadata().fields().field("blockers").is_some()
                {
                    self.warnings.fetch_add(1, Ordering::SeqCst);
                }
                if *event.metadata().level() == tracing::Level::DEBUG
                    && event.metadata().fields().field("flag_key").is_some()
                    && event.metadata().fields().field("error").is_some()
                {
                    self.errors.fetch_add(1, Ordering::SeqCst);
                }
            }
        }

        let db = connect_test_database("personal_flag_unready")
            .await
            .expect("configured Mongo required");
        reset_unready_flag_throttle();
        let flag = ASSISTANT_LIVE_TURN_GATE_FLAG_KEY;
        let user = Uuid::new_v4().to_string();
        let other_user = Uuid::new_v4().to_string();
        // Simulate an override enabled before PR #1976, with no local observation.
        db.collection::<FeatureFlagOverride>(COLLECTION_NAME)
            .insert_one(override_row(None, flag, FlagTargetKind::Global, None, true))
            .await
            .unwrap();
        // Stay within a single shared rate window even when this suite starts
        // near a minute boundary.
        crate::test_utils::ensure_rate_window_headroom(
            std::time::Duration::from_secs(60),
            std::time::Duration::from_secs(5),
        )
        .await;
        let heartbeat = readiness::controlled_ready_test_replica(&db).await;
        heartbeat.abort();
        let replicas =
            db.collection::<bson::Document>(crate::models::security_replica::COLLECTION_NAME);
        replicas.delete_many(doc! {}).await.unwrap();
        assert!(!readiness::report(&db, flag).await.unwrap().ready);
        let warnings = Arc::new(AtomicUsize::new(0));
        let errors = Arc::new(AtomicUsize::new(0));
        let subscriber =
            tracing::Dispatch::new(tracing_subscriber::registry().with(CountDiagnostics {
                warnings: warnings.clone(),
                errors: errors.clone(),
            }));
        let reads =
            futures::future::join_all((0..8).map(|_| personal_flag_enabled(&db, &user, flag)))
                .with_subscriber(subscriber.clone())
                .await;
        assert!(reads.into_iter().all(|result| matches!(result, Ok(true))));
        assert!(
            personal_flag_enabled(&db, &other_user, flag)
                .with_subscriber(subscriber.clone())
                .await
                .unwrap()
        );
        // Model a second replica by clearing only the local throttle. The
        // shared flag-keyed window must still suppress a different user.
        reset_unready_flag_throttle();
        assert!(
            personal_flag_enabled(&db, &other_user, flag)
                .with_subscriber(subscriber.clone())
                .await
                .unwrap()
        );
        assert_eq!(warnings.load(Ordering::SeqCst), 1);
        assert_eq!(errors.load(Ordering::SeqCst), 0);
        let audits = db.collection::<AuditLog>(crate::models::audit_log::COLLECTION_NAME);
        let events: Vec<_> = audits
            .find(doc! {"event_type": UNREADY_FLAG_EVENT})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(events.len(), 1, "all users share one flag-keyed window");
        assert_eq!(events[0].user_id.as_deref(), Some(user.as_str()));
        assert_eq!(events[0].event_data.as_ref().unwrap()["flag_key"], flag);
        assert_eq!(events[0].event_data.as_ref().unwrap()["user_id"], user);
        assert!(
            events[0].event_data.as_ref().unwrap()["serving_blockers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|blocker| blocker == "executing_process_not_observed")
        );
        // A malformed fresh observation makes report() fail independently of
        // flag resolution. Diagnostic failures must still preserve the flag.
        replicas
            .insert_one(doc! {"_id": "malformed", "observed_at": bson::DateTime::now()})
            .await
            .unwrap();
        assert!(readiness::report(&db, flag).await.is_err());
        let windows = db
            .collection::<bson::Document>(crate::models::coordination::RATE_WINDOW_COLLECTION_NAME);
        windows
            .update_one(
                doc! {"namespace": UNREADY_FLAG_EVENT},
                doc! {"$set": {"count": "malformed"}},
            )
            .await
            .unwrap();
        // The local throttle must skip both the malformed window and report.
        assert!(
            personal_flag_enabled(&db, &user, flag)
                .with_subscriber(subscriber.clone())
                .await
                .unwrap()
        );
        assert_eq!(errors.load(Ordering::SeqCst), 0);
        reset_unready_flag_throttle();
        assert!(
            personal_flag_enabled(&db, &user, flag)
                .with_subscriber(subscriber.clone())
                .await
                .unwrap()
        );
        assert_eq!(errors.load(Ordering::SeqCst), 1);
        reset_unready_flag_throttle();
        windows
            .delete_many(doc! {"namespace": UNREADY_FLAG_EVENT})
            .await
            .unwrap();
        assert!(
            personal_flag_enabled(&db, &user, flag)
                .with_subscriber(subscriber)
                .await
                .unwrap()
        );
        assert_eq!(errors.load(Ordering::SeqCst), 2);
        assert_eq!(warnings.load(Ordering::SeqCst), 1);
        assert_eq!(
            audits
                .count_documents(doc! {"event_type": UNREADY_FLAG_EVENT})
                .await
                .unwrap(),
            1
        );
        db.drop().await.unwrap();
    }

    async fn flag_serving_diagnostic_case(case: &str) {
        use super::super::security_readiness_service as readiness;
        use crate::models::{audit_log::AuditLog, security_capability_activation};
        let db = connect_test_database(&format!("flag_serving_{case}"))
            .await
            .unwrap();
        let heartbeat = readiness::controlled_ready_test_replica(&db).await;
        heartbeat.abort();
        let flag = ASSISTANT_LIVE_TURN_GATE_FLAG_KEY;
        db.collection::<FeatureFlagOverride>(COLLECTION_NAME)
            .insert_one(override_row(None, flag, FlagTargetKind::Global, None, true))
            .await
            .unwrap();
        let sibling = readiness::overlapping_test_replica(&db).await;
        match case {
            "unsupported" => readiness::remove_test_replica_capability(&db, &sibling, flag).await,
            "never_activated" => {
                db.collection::<bson::Document>(security_capability_activation::COLLECTION_NAME)
                    .delete_one(doc! {"record_kind": security_capability_activation::RECORD_KIND, "capability": flag})
                    .await.unwrap();
            }
            "roster" => {}
            _ => unreachable!(),
        }
        for _ in 0..8 {
            assert!(personal_flag_enabled(&db, "reader", flag).await.unwrap());
        }
        let audits = db.collection::<AuditLog>(crate::models::audit_log::COLLECTION_NAME);
        let roster_event = "security_readiness_serving_with_roster_warnings";
        if case == "roster" {
            tokio::time::timeout(Duration::from_secs(5), async {
                while audits
                    .count_documents(doc! {"event_type": roster_event})
                    .await
                    .unwrap()
                    == 0
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(
                audits
                    .count_documents(doc! {"event_type": roster_event})
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(
                audits
                    .count_documents(doc! {"event_type": UNREADY_FLAG_EVENT})
                    .await
                    .unwrap(),
                0
            );
        } else {
            let events: Vec<_> = audits
                .find(doc! {"event_type": UNREADY_FLAG_EVENT})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            assert_eq!(events.len(), 1);
            let payload = events[0].event_data.as_ref().unwrap();
            let blocker = if case == "unsupported" {
                "unsupported_replica:test-backend"
            } else {
                "capability_not_activated"
            };
            assert!(
                payload["serving_blockers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|value| value == blocker)
            );
            assert!(!payload["blockers"].as_array().unwrap().is_empty());
            assert_eq!(
                audits
                    .count_documents(doc! {"event_type": roster_event})
                    .await
                    .unwrap(),
                0
            );
        }
    }

    #[tokio::test]
    async fn enabled_flag_with_activated_overlap_emits_only_one_roster_diagnostic() {
        flag_serving_diagnostic_case("roster").await;
    }

    #[tokio::test]
    async fn enabled_flag_with_unsupported_replica_reports_serving_blockers() {
        flag_serving_diagnostic_case("unsupported").await;
    }

    #[tokio::test]
    async fn enabled_flag_without_activation_reports_capability_not_activated() {
        flag_serving_diagnostic_case("never_activated").await;
    }

    #[tokio::test]
    async fn healthy_flag_diagnostic_keeps_main_command_count_and_local_throttle() {
        use mongodb::event::{EventHandler, command::CommandEvent};
        use std::sync::Arc;
        let commands = Arc::new(Mutex::new(Vec::new()));
        let captured = commands.clone();
        let handler = EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event {
                captured.lock().unwrap().push(event.command_name);
            }
        });
        let db = crate::test_utils::connect_test_database_with_command_handler(
            "healthy_flag_diagnostic",
            handler,
        )
        .await
        .unwrap();
        let heartbeat =
            super::super::security_readiness_service::controlled_ready_test_replica(&db).await;
        heartbeat.abort();
        commands.lock().unwrap().clear();
        warn_if_flag_in_effect_unready(&db, "reader", ASSISTANT_LIVE_TURN_GATE_FLAG_KEY).await;
        // Main: one shared admission and the two readiness reads; no audit on ready.
        assert_eq!(*commands.lock().unwrap(), ["findAndModify", "find", "find"]);
        commands.lock().unwrap().clear();
        warn_if_flag_in_effect_unready(&db, "reader", ASSISTANT_LIVE_TURN_GATE_FLAG_KEY).await;
        assert!(commands.lock().unwrap().is_empty());
    }

    #[test]
    fn execution_permissions_are_default_off_and_readiness_gated() {
        let flag = FEATURE_FLAGS
            .iter()
            .find(|flag| flag.key == EXECUTION_PERMISSIONS_FLAG_KEY)
            .unwrap();
        assert!(!flag.default_enabled);
        assert!(
            super::super::security_readiness_service::CAPABILITIES
                .contains(&EXECUTION_PERMISSIONS_FLAG_KEY)
        );
    }

    #[test]
    fn mcp_programs_is_default_off_and_supports_scoped_overrides() {
        let key = "mcp:programs";
        assert!(!find_flag(key).unwrap().default_enabled);
        assert!(!is_global_only(key));
        assert!(
            super::super::security_readiness_service::CAPABILITIES.contains(&"mcp:programs-v1")
        );
        let memberships = [member("org", OrgRole::Member)];
        let allow = override_row(Some("org"), key, FlagTargetKind::Org, None, true);
        let enabled = resolve_personal_from_overrides(&[], &[allow], &memberships, "member");
        assert!(enabled.iter().any(|k| k == key));
    }

    #[test]
    fn registry_keys_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for def in FEATURE_FLAGS {
            assert!(seen.insert(def.key), "duplicate flag key {}", def.key);
        }
    }

    #[test]
    fn retired_remote_machines_flag_is_ignored_even_with_stored_overrides() {
        assert!(find_flag("experimental:remote-machines").is_none());
        let stale = [
            override_row(
                None,
                "experimental:remote-machines",
                FlagTargetKind::Global,
                None,
                true,
            ),
            override_row(
                None,
                "experimental:remote-machines",
                FlagTargetKind::User,
                Some("owner"),
                true,
            ),
        ];
        assert!(
            resolve_personal_from_overrides(&stale, &[], &[], "owner")
                .iter()
                .all(|key| key != "experimental:remote-machines")
        );
    }

    #[tokio::test]
    async fn invitation_code_gate_defaults_on_and_uses_only_global_override() {
        let Some(db) = connect_test_database("invitation_code_flag").await else {
            eprintln!("skipping invitation code flag test: no local MongoDB available");
            return;
        };

        assert!(invitation_code_required(&db).await.expect("default"));
        let user_target = FlagTarget::User(Uuid::new_v4().to_string());
        assert!(matches!(
            set_platform_override(&db, INVITATION_CODE_FLAG_KEY, &user_target, false, "actor")
                .await,
            Err(AppError::BadRequest(_))
        ));
        assert!(matches!(
            set_platform_org_override(
                &db,
                &Uuid::new_v4().to_string(),
                INVITATION_CODE_FLAG_KEY,
                false,
                "actor",
            )
            .await,
            Err(AppError::BadRequest(_))
        ));

        set_platform_override(
            &db,
            INVITATION_CODE_FLAG_KEY,
            &FlagTarget::Global,
            false,
            "actor",
        )
        .await
        .expect("disable");
        assert!(!invitation_code_required(&db).await.expect("disabled"));
        set_platform_override(
            &db,
            INVITATION_CODE_FLAG_KEY,
            &FlagTarget::Global,
            true,
            "actor",
        )
        .await
        .expect("re-enable");
        assert!(invitation_code_required(&db).await.expect("enabled"));
    }

    #[tokio::test]
    async fn mobile_new_domains_defaults_off_and_uses_only_global_override() {
        let Some(db) = connect_test_database("mobile_new_domains_flag").await else {
            eprintln!("skipping mobile domain flag test: no local MongoDB available");
            return;
        };

        assert!(!mobile_new_domains_enabled(&db).await.expect("default"));
        let user_target = FlagTarget::User(Uuid::new_v4().to_string());
        assert!(matches!(
            set_platform_override(
                &db,
                MOBILE_NEW_DOMAINS_FLAG_KEY,
                &user_target,
                true,
                "actor"
            )
            .await,
            Err(AppError::BadRequest(_))
        ));
        assert!(matches!(
            set_platform_org_override(
                &db,
                &Uuid::new_v4().to_string(),
                MOBILE_NEW_DOMAINS_FLAG_KEY,
                true,
                "actor",
            )
            .await,
            Err(AppError::BadRequest(_))
        ));

        set_platform_override(
            &db,
            MOBILE_NEW_DOMAINS_FLAG_KEY,
            &FlagTarget::Global,
            true,
            "actor",
        )
        .await
        .expect("enable");
        assert!(mobile_new_domains_enabled(&db).await.expect("enabled"));
        set_platform_override(
            &db,
            MOBILE_NEW_DOMAINS_FLAG_KEY,
            &FlagTarget::Global,
            false,
            "actor",
        )
        .await
        .expect("disable");
        assert!(!mobile_new_domains_enabled(&db).await.expect("disabled"));
    }

    #[tokio::test]
    async fn public_config_flags_matches_individual_global_reads_in_single_query() {
        use mongodb::event::{EventHandler, command::CommandEvent};
        use std::sync::{Arc, Mutex};

        let commands = Arc::new(Mutex::new(Vec::new()));
        let seen = commands.clone();
        let Some(db) = crate::test_utils::connect_test_database_with_command_handler(
            "public_config_flags_batch",
            EventHandler::callback(move |event| {
                if let CommandEvent::Started(event) = event {
                    seen.lock().unwrap().push(event.command);
                }
            }),
        )
        .await
        else {
            eprintln!("skipping public_config_flags test: no local MongoDB available");
            return;
        };

        let check_parity = |label: &'static str, expected: PublicConfigFlags| {
            let db = db.clone();
            let commands = commands.clone();
            async move {
                commands.lock().unwrap().clear();
                let batched = public_config_flags(&db).await.expect(label);
                let issued = commands.lock().unwrap().clone();
                assert_eq!(
                    issued.len(),
                    1,
                    "{label}: expected single MongoDB find command, got: {issued:?}"
                );
                assert_eq!(issued[0].get_str("find").unwrap(), COLLECTION_NAME);
                assert_eq!(batched, expected, "{label}");
                assert_eq!(
                    batched.invite_code_required,
                    invitation_code_required(&db).await.expect("invite parity"),
                    "{label}: invite parity"
                );
                assert_eq!(
                    batched.mobile_new_domains,
                    mobile_new_domains_enabled(&db)
                        .await
                        .expect("mobile parity"),
                    "{label}: mobile parity"
                );
            }
        };

        // Defaults: invite_code_required = true, mobile_new_domains = false.
        check_parity(
            "defaults",
            PublicConfigFlags {
                invite_code_required: true,
                mobile_new_domains: false,
            },
        )
        .await;

        // Flip only mobile_new_domains on.
        set_platform_override(
            &db,
            MOBILE_NEW_DOMAINS_FLAG_KEY,
            &FlagTarget::Global,
            true,
            "actor",
        )
        .await
        .expect("enable mobile");
        check_parity(
            "both enabled",
            PublicConfigFlags {
                invite_code_required: true,
                mobile_new_domains: true,
            },
        )
        .await;

        // Flip invitation_code off while mobile_new_domains remains on.
        set_platform_override(
            &db,
            INVITATION_CODE_FLAG_KEY,
            &FlagTarget::Global,
            false,
            "actor",
        )
        .await
        .expect("disable invite");
        check_parity(
            "invite disabled, mobile enabled",
            PublicConfigFlags {
                invite_code_required: false,
                mobile_new_domains: true,
            },
        )
        .await;

        // Clear mobile override back to default (false) while invite stays disabled.
        clear_platform_override(&db, MOBILE_NEW_DOMAINS_FLAG_KEY, &FlagTarget::Global)
            .await
            .expect("clear mobile");
        check_parity(
            "both disabled",
            PublicConfigFlags {
                invite_code_required: false,
                mobile_new_domains: false,
            },
        )
        .await;
    }

    #[test]
    fn default_applies_when_no_override() {
        // example_ui defaults to off.
        let enabled = resolve_from_overrides(&[], &[], "user-1", OrgRole::Member);
        assert!(!enabled.contains(&"example_ui".to_string()));
    }

    #[test]
    fn org_override_beats_default() {
        let org = vec![override_row(
            Some("org"),
            "example_ui",
            FlagTargetKind::Org,
            None,
            true,
        )];
        let enabled = resolve_from_overrides(&[], &org, "user-1", OrgRole::Member);
        assert!(enabled.contains(&"example_ui".to_string()));
    }

    #[test]
    fn global_beats_default_and_org_beats_global() {
        let global = vec![override_row(
            None,
            "example_ui",
            FlagTargetKind::Global,
            None,
            true,
        )];
        // Global (on) beats default (off) when there's no org override.
        assert!(
            resolve_from_overrides(&global, &[], "user-1", OrgRole::Member)
                .contains(&"example_ui".to_string())
        );
        // Org (off) wins over global (on) — most specific.
        let org = vec![override_row(
            Some("org"),
            "example_ui",
            FlagTargetKind::Org,
            None,
            false,
        )];
        assert!(
            !resolve_from_overrides(&global, &org, "user-1", OrgRole::Member)
                .contains(&"example_ui".to_string())
        );
    }

    #[test]
    fn role_override_beats_org() {
        let org = vec![
            override_row(Some("org"), "example_ui", FlagTargetKind::Org, None, true),
            override_row(
                Some("org"),
                "example_ui",
                FlagTargetKind::Role,
                Some("viewer"),
                false,
            ),
        ];
        // Viewer: role override (off) wins over org (on).
        let viewer = resolve_from_overrides(&[], &org, "user-1", OrgRole::Viewer);
        assert!(!viewer.contains(&"example_ui".to_string()));
        // Member: no role override, falls back to org (on).
        let member = resolve_from_overrides(&[], &org, "user-1", OrgRole::Member);
        assert!(member.contains(&"example_ui".to_string()));
    }

    #[test]
    fn user_override_beats_role_and_org() {
        let org = vec![
            override_row(Some("org"), "example_ui", FlagTargetKind::Org, None, false),
            override_row(
                Some("org"),
                "example_ui",
                FlagTargetKind::Role,
                Some("member"),
                false,
            ),
            override_row(
                Some("org"),
                "example_ui",
                FlagTargetKind::User,
                Some("user-1"),
                true,
            ),
        ];
        let target = resolve_from_overrides(&[], &org, "user-1", OrgRole::Member);
        assert!(target.contains(&"example_ui".to_string()));
        // A different user in the same role only sees the role/org result (off).
        let other = resolve_from_overrides(&[], &org, "user-2", OrgRole::Member);
        assert!(!other.contains(&"example_ui".to_string()));
    }

    // ── personal (non-org) resolution ─────────────────────────────────────
    fn personal_enabled(
        platform: &[FeatureFlagOverride],
        org_rows: &[FeatureFlagOverride],
        memberships: &[(String, OrgRole)],
        user_id: &str,
    ) -> bool {
        resolve_personal_from_overrides(platform, org_rows, memberships, user_id)
            .contains(&"example_ui".to_string())
    }

    fn member(org: &str, role: OrgRole) -> (String, OrgRole) {
        (org.to_string(), role)
    }

    #[test]
    fn precedence_matrix_matches_in_personal_and_org_contexts() {
        // Exercise absent, disabled, and enabled overrides over both defaults.
        for flag in ["example_ui", BILLING_FLAG_KEY] {
            for global in [None, Some(false), Some(true)] {
                for org in [None, Some(false), Some(true)] {
                    for user in [None, Some(false), Some(true)] {
                        let mut platform = Vec::new();
                        if let Some(value) = global {
                            platform.push(override_row(
                                None,
                                flag,
                                FlagTargetKind::Global,
                                None,
                                value,
                            ));
                        }
                        if let Some(value) = user {
                            platform.push(override_row(
                                None,
                                flag,
                                FlagTargetKind::User,
                                Some("user-1"),
                                value,
                            ));
                        }
                        let org_rows: Vec<_> = org
                            .map(|value| {
                                override_row(Some("org"), flag, FlagTargetKind::Org, None, value)
                            })
                            .into_iter()
                            .collect();
                        let expected = user
                            .or(org)
                            .or(global)
                            .unwrap_or(find_flag(flag).unwrap().default_enabled);
                        let personal = resolve_personal_from_overrides(
                            &platform,
                            &org_rows,
                            &[member("org", OrgRole::Member)],
                            "user-1",
                        );
                        let explicit_org =
                            resolve_from_overrides(&platform, &org_rows, "user-1", OrgRole::Member);
                        for resolved in [personal, explicit_org] {
                            assert_eq!(
                                resolved.iter().any(|key| key == flag),
                                expected,
                                "{flag}: global={global:?}, org={org:?}, user={user:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn guild_is_personal_default_off_with_organization_and_personal_overrides() {
        let key = ASSISTANT_GUILD_FLAG_KEY;
        let memberships = [member("a", OrgRole::Member), member("b", OrgRole::Member)];
        let enabled = |personal: &[FeatureFlagOverride], orgs: &[FeatureFlagOverride]| {
            resolve_personal_from_overrides(personal, orgs, &memberships, "owner")
                .iter()
                .any(|k| k == key)
        };
        let allow = override_row(Some("a"), key, FlagTargetKind::Org, None, true);
        let deny = override_row(Some("b"), key, FlagTargetKind::Org, None, false);
        let personal = override_row(None, key, FlagTargetKind::User, Some("owner"), false);
        assert!(!enabled(&[], &[]));
        assert!(enabled(&[], std::slice::from_ref(&allow)));
        assert!(!enabled(&[personal], std::slice::from_ref(&allow)));
        assert!(!enabled(&[], &[allow, deny]));
    }

    #[test]
    fn five_flags_are_independent_and_the_rest_follow_guild_without_chains() {
        assert_eq!(
            followed_flag("assistant:workspace-requests"),
            Some(ASSISTANT_GUILD_FLAG_KEY)
        );
        // Guild is the root. Preview, templates, workflows and CMA each roll out separately.
        let others = [
            ASSISTANT_GUILD_FLAG_KEY,
            ASSISTANT_WORKSPACE_PREVIEW_FLAG_KEY,
            WORKSPACE_TEMPLATES_FLAG_KEY,
            WORKSPACE_CONTRACTS_FLAG_KEY,
            WORKSPACE_CMA_FLAG_KEY,
        ];
        assert!(!find_flag(WORKSPACE_CMA_FLAG_KEY).unwrap().default_enabled);
        assert_eq!(
            with_followed(&[WORKSPACE_CMA_FLAG_KEY]),
            [WORKSPACE_CMA_FLAG_KEY]
        );
        for flag in FEATURE_FLAGS.iter().filter(|flag| {
            flag.key.starts_with("assistant:workspace") || flag.key.starts_with("assistant:guild")
        }) {
            let follows = (!others.contains(&flag.key)).then_some(ASSISTANT_GUILD_FLAG_KEY);
            assert_eq!(followed_flag(flag.key), follows, "{}", flag.key);
        }
        for (follower, followed) in FOLLOWED_FLAGS {
            assert!(!find_flag(follower).unwrap().default_enabled);
            assert!(find_flag(followed).is_some() && followed_flag(followed).is_none());
        }
        assert_eq!(
            with_followed(&[WORKSPACES_FLAG_KEY, "example_ui", WORKSPACE_SETUP_FLAG_KEY]),
            [
                WORKSPACES_FLAG_KEY,
                "example_ui",
                WORKSPACE_SETUP_FLAG_KEY,
                ASSISTANT_GUILD_FLAG_KEY
            ]
        );
    }

    #[test]
    fn a_following_flag_takes_the_value_of_the_other_until_it_has_its_own() {
        use FlagTargetKind::{Global, Org, User};
        let (guild, pages) = (ASSISTANT_GUILD_FLAG_KEY, WORKSPACES_FLAG_KEY);
        let contracts = WORKSPACE_CONTRACTS_FLAG_KEY;
        let me = Some("user-1");
        let row = |org, flag, kind, key, on| override_row(org, flag, kind, key, on);
        // The rows, and whether the page is on.
        for (case, (rows, on)) in [
            (vec![], false),
            (vec![row(None, guild, User, me, true)], true),
            (vec![row(None, guild, User, Some("other"), true)], false),
            (vec![row(None, guild, Global, None, true)], true),
            (vec![row(Some("org"), guild, Org, None, true)], true),
            (
                vec![
                    row(None, guild, Global, None, true),
                    row(None, guild, User, me, false),
                ],
                false,
            ),
            // Its own value wins, also one that is less specific.
            (
                vec![
                    row(None, guild, User, me, true),
                    row(None, pages, Global, None, false),
                ],
                false,
            ),
            (
                vec![
                    row(None, guild, User, me, true),
                    row(None, pages, Global, None, false),
                    row(None, pages, User, me, true),
                ],
                true,
            ),
            (
                vec![
                    row(None, guild, User, me, true),
                    row(None, pages, User, me, false),
                ],
                false,
            ),
            (vec![row(None, pages, User, me, true)], true),
        ]
        .into_iter()
        .enumerate()
        {
            let (org, platform): (Vec<_>, Vec<_>) =
                rows.into_iter().partition(|row| row.org_user_id.is_some());
            let member = [("org".to_owned(), OrgRole::Member)];
            let personal = resolve_personal_from_overrides(&platform, &org, &member, "user-1");
            let in_org = resolve_from_overrides(&platform, &org, "user-1", OrgRole::Member);
            for enabled in [personal, in_org] {
                assert_eq!(enabled.iter().any(|key| key == pages), on, "case {case}");
                assert!(!enabled.iter().any(|key| key == contracts), "case {case}");
            }
        }
        // A runtime definition of the same name follows nothing.
        let platform = [row(None, guild, User, me, true)];
        assert!(
            resolve_personal_definitions(
                [(pages, false, Some("runtime"))],
                &platform,
                &[],
                &[],
                "user-1",
            )
            .is_empty()
        );
    }

    #[tokio::test]
    async fn every_reader_sees_the_followed_flag() {
        let db = connect_test_database("feature_flag_followed")
            .await
            .unwrap();
        let rows = db.collection::<FeatureFlagOverride>(COLLECTION_NAME);
        let (guild, setup) = (ASSISTANT_GUILD_FLAG_KEY, WORKSPACE_SETUP_FLAG_KEY);
        let user = |flag, id, on| override_row(None, flag, FlagTargetKind::User, Some(id), on);
        rows.insert_many([
            user(guild, "both", true),
            user(guild, "denied", true),
            user(setup, "denied", false),
            user(setup, "own", true),
        ])
        .await
        .unwrap();
        for (person, on) in [
            ("both", true),
            ("denied", false),
            ("own", true),
            ("none", false),
        ] {
            assert_eq!(
                personal_flag_enabled(&db, person, setup).await.unwrap(),
                on,
                "{person}"
            );
            let shared = personal_flags_enabled(&db, person, &[setup]).await.unwrap();
            assert_eq!(shared.len(), usize::from(on), "{person}");
            let batch = personal_batch(&db, &[person], &[setup]).await.unwrap();
            assert_eq!(batch.contains(person), on, "{person}");
        }
        let mut people = flag_enabled_people(&db, setup).await.unwrap().unwrap();
        people.sort();
        assert_eq!(
            people,
            ["both", "denied", "own"],
            "everyone it can be on for"
        );
        rows.insert_one(override_row(
            None,
            guild,
            FlagTargetKind::Global,
            None,
            true,
        ))
        .await
        .unwrap();
        assert_eq!(flag_enabled_people(&db, setup).await.unwrap(), None);
        assert!(personal_flag_enabled(&db, "none", setup).await.unwrap());
        db.drop().await.unwrap();
    }

    #[test]
    fn personal_default_off() {
        assert!(!personal_enabled(&[], &[], &[], "user-1"));
    }

    #[test]
    fn personal_global_then_user_precedence() {
        let platform = vec![
            override_row(None, "example_ui", FlagTargetKind::Global, None, true),
            override_row(
                None,
                "example_ui",
                FlagTargetKind::User,
                Some("user-1"),
                false,
            ),
        ];
        // user-1: personal override (off) wins over global (on).
        assert!(!personal_enabled(&platform, &[], &[], "user-1"));
        // user-2: no personal override, sees global (on).
        assert!(personal_enabled(&platform, &[], &[], "user-2"));
    }

    #[test]
    fn org_grant_lights_personal_surface() {
        // The prod scenario: org-wide enable must reach the member's personal
        // resolution (sidebar + /assistant read /users/me).
        let org_rows = vec![override_row(
            Some("chronoai"),
            "example_ui",
            FlagTargetKind::Org,
            None,
            true,
        )];
        assert!(personal_enabled(
            &[],
            &org_rows,
            &[member("chronoai", OrgRole::Member)],
            "user-1"
        ));
        // Same rows, but the user is not a member: no grant.
        assert!(!personal_enabled(&[], &org_rows, &[], "user-1"));
    }

    #[test]
    fn org_disable_overrides_global_and_same_scope_grants() {
        let global_on = vec![override_row(
            None,
            "example_ui",
            FlagTargetKind::Global,
            None,
            true,
        )];
        let org_off = vec![override_row(
            Some("org-a"),
            "example_ui",
            FlagTargetKind::Org,
            None,
            false,
        )];
        // An org disable is more specific than the platform-global enable,
        // including on personal surfaces such as /users/me and the sidebar.
        assert!(!personal_enabled(
            &global_on,
            &org_off,
            &[member("org-a", OrgRole::Member)],
            "user-1"
        ));
        // When multiple memberships have the same specificity, a disable
        // wins the tie so another org cannot bypass the kill switch.
        let mixed = vec![
            override_row(
                Some("org-a"),
                "example_ui",
                FlagTargetKind::Org,
                None,
                false,
            ),
            override_row(Some("org-b"), "example_ui", FlagTargetKind::Org, None, true),
        ];
        assert!(!personal_enabled(
            &[],
            &mixed,
            &[
                member("org-a", OrgRole::Member),
                member("org-b", OrgRole::Member)
            ],
            "user-1"
        ));
        assert!(!personal_enabled(
            &global_on,
            &mixed.iter().rev().cloned().collect::<Vec<_>>(),
            &[
                member("org-b", OrgRole::Member),
                member("org-a", OrgRole::Member)
            ],
            "user-1"
        ));
        let user_on = [override_row(
            None,
            "example_ui",
            FlagTargetKind::User,
            Some("user-1"),
            true,
        )];
        assert!(personal_enabled(
            &user_on,
            &mixed,
            &[
                member("org-a", OrgRole::Member),
                member("org-b", OrgRole::Member)
            ],
            "user-1"
        ));
        // With only the disabling org, the flag remains off.
        assert!(!personal_enabled(
            &[],
            &org_off,
            &[member("org-a", OrgRole::Member)],
            "user-1"
        ));
    }

    #[test]
    fn personal_resolution_uses_each_specificity_level_in_order() {
        let global_on = vec![override_row(
            None,
            "example_ui",
            FlagTargetKind::Global,
            None,
            true,
        )];
        let org_rows = vec![
            override_row(
                Some("org-a"),
                "example_ui",
                FlagTargetKind::Org,
                None,
                false,
            ),
            override_row(
                Some("org-a"),
                "example_ui",
                FlagTargetKind::Role,
                Some("member"),
                true,
            ),
            override_row(
                Some("org-a"),
                "example_ui",
                FlagTargetKind::User,
                Some("user-1"),
                false,
            ),
        ];
        let memberships = [member("org-a", OrgRole::Member)];

        // Org-scoped user (off) beats role (on), org (off), and global (on).
        assert!(!personal_enabled(
            &global_on,
            &org_rows,
            &memberships,
            "user-1"
        ));
        // Without the org-scoped user row, role (on) beats org (off).
        let without_org_user: Vec<_> = org_rows
            .iter()
            .filter(|row| row.target_kind != FlagTargetKind::User)
            .cloned()
            .collect();
        assert!(personal_enabled(
            &global_on,
            &without_org_user,
            &memberships,
            "user-1"
        ));
        // Without role or org rows, the global value beats the code default.
        assert!(personal_enabled(&global_on, &[], &memberships, "user-1"));
        // A platform user override is the final, most-specific value.
        let personal_off = vec![
            global_on[0].clone(),
            override_row(
                None,
                "example_ui",
                FlagTargetKind::User,
                Some("user-1"),
                false,
            ),
        ];
        assert!(!personal_enabled(
            &personal_off,
            &without_org_user,
            &memberships,
            "user-1"
        ));
        // Platform user overrides also win over legacy org user rows in org context.
        let personal_on = [override_row(
            None,
            "example_ui",
            FlagTargetKind::User,
            Some("user-1"),
            true,
        )];
        assert!(
            resolve_from_overrides(&personal_on, &org_rows, "user-1", OrgRole::Member)
                .contains(&"example_ui".to_string())
        );
    }

    #[test]
    fn org_grant_respects_role_and_member_specificity() {
        // Org-wide on, but this member's role is explicitly excluded.
        let rows = vec![
            override_row(Some("org-a"), "example_ui", FlagTargetKind::Org, None, true),
            override_row(
                Some("org-a"),
                "example_ui",
                FlagTargetKind::Role,
                Some("viewer"),
                false,
            ),
            override_row(
                Some("org-a"),
                "example_ui",
                FlagTargetKind::User,
                Some("user-2"),
                true,
            ),
        ];
        // Viewer role: role override withholds the org grant.
        assert!(!personal_enabled(
            &[],
            &rows,
            &[member("org-a", OrgRole::Viewer)],
            "user-1"
        ));
        // But a per-member enable inside the org beats the role exclusion.
        assert!(personal_enabled(
            &[],
            &rows,
            &[member("org-a", OrgRole::Viewer)],
            "user-2"
        ));
        // Member role: unaffected by the viewer exclusion.
        assert!(personal_enabled(
            &[],
            &rows,
            &[member("org-a", OrgRole::Member)],
            "user-1"
        ));
    }

    #[test]
    fn personal_user_override_is_final_over_org_grants() {
        let platform = vec![override_row(
            None,
            "example_ui",
            FlagTargetKind::User,
            Some("user-1"),
            false,
        )];
        let org_rows = vec![override_row(
            Some("org-a"),
            "example_ui",
            FlagTargetKind::Org,
            None,
            true,
        )];
        // Personal deny beats an org grant.
        assert!(!personal_enabled(
            &platform,
            &org_rows,
            &[member("org-a", OrgRole::Member)],
            "user-1"
        ));
    }

    #[test]
    fn from_parts_validates() {
        assert_eq!(
            FlagTarget::from_parts(FlagTargetKind::Org, None).unwrap(),
            FlagTarget::Org
        );
        assert_eq!(
            FlagTarget::from_parts(FlagTargetKind::Role, Some("admin")).unwrap(),
            FlagTarget::Role(OrgRole::Admin)
        );
        assert!(FlagTarget::from_parts(FlagTargetKind::Role, Some("owner")).is_err());
        assert!(FlagTarget::from_parts(FlagTargetKind::Role, None).is_err());
        assert!(FlagTarget::from_parts(FlagTargetKind::User, None).is_err());
        assert!(FlagTarget::from_parts(FlagTargetKind::User, Some("  ")).is_err());
    }

    #[test]
    fn runtime_flag_keys_are_bounded_and_path_safe() {
        for key in ["team:new-feature", "my_flag", "1-test", "x"] {
            validate_flag_key(key).unwrap();
        }
        for key in ["", ":oops", "two words", "a/b", "CAPS", "x?y", "x%2Fy", "é"] {
            assert!(validate_flag_key(key).is_err(), "{key}");
        }
        assert!(validate_flag_key(&"a".repeat(129)).is_err());
    }

    #[test]
    fn feature_flag_settings_never_cross_definition_identities() {
        let user = "member";
        let memberships = vec![("org".to_owned(), OrgRole::Member)];
        for (current, stale) in [
            (None, Some("runtime-id")),
            (Some("runtime-id"), None),
            (Some("runtime-id"), Some("older-runtime-id")),
        ] {
            for (org, kind, key) in [
                (None, FlagTargetKind::Global, None),
                (Some("org"), FlagTargetKind::Org, None),
                (Some("org"), FlagTargetKind::Role, Some("member")),
                (Some("org"), FlagTargetKind::User, Some(user)),
                (None, FlagTargetKind::User, Some(user)),
            ] {
                let mut row = override_row(org, "example_ui", kind, key, true);
                row.definition_id = stale.map(str::to_owned);
                let (platform, org_rows) = if org.is_some() {
                    (vec![], vec![row])
                } else {
                    (vec![row], vec![])
                };
                assert!(
                    resolve_definitions_from_overrides(
                        [("example_ui", false, current)],
                        &platform,
                        &org_rows,
                        user,
                        OrgRole::Member,
                    )
                    .is_empty(),
                    "stale {stale:?} must not enable {current:?} in {kind:?}"
                );
                assert!(
                    resolve_personal_definitions(
                        [("example_ui", false, current)],
                        &platform,
                        &org_rows,
                        &memberships,
                        user,
                    )
                    .is_empty()
                );

                let mut platform = platform;
                let mut org_rows = org_rows;
                let matching = platform
                    .first_mut()
                    .or_else(|| org_rows.first_mut())
                    .unwrap();
                matching.definition_id = current.map(str::to_owned);
                assert_eq!(
                    resolve_definitions_from_overrides(
                        [("example_ui", false, current)],
                        &platform,
                        &org_rows,
                        user,
                        OrgRole::Member,
                    ),
                    vec!["example_ui"]
                );
                assert_eq!(
                    resolve_personal_definitions(
                        [("example_ui", false, current)],
                        &platform,
                        &org_rows,
                        &memberships,
                        user,
                    ),
                    vec!["example_ui"]
                );
            }
        }
    }

    #[tokio::test]
    async fn feature_flag_runtime_and_builtin_settings_stay_separate_after_key_reuse() {
        let db = connect_test_database("flag_definition_identity")
            .await
            .expect("test database");
        let definitions = db.collection::<FeatureFlagDefinition>(DEFINITIONS);
        let overrides = db.collection::<FeatureFlagOverride>(COLLECTION_NAME);
        let metadata = db.collection::<FeatureFlagMetadata>(METADATA_COLLECTION);
        let actor = Uuid::new_v4().to_string();
        db.collection(USERS)
            .insert_one(test_user(&actor, UserType::Person))
            .await
            .unwrap();

        // Simulate a deployment introducing a built-in key previously created at runtime.
        let runtime_id = Uuid::new_v4().to_string();
        definitions
            .insert_one(FeatureFlagDefinition {
                id: runtime_id.clone(),
                flag_key: "example_ui".into(),
                description: "Runtime description".into(),
                default_enabled: true,
                created_by: actor.clone(),
                created_at: Utc::now(),
            })
            .await
            .unwrap();
        let mut stale = override_row(None, "example_ui", FlagTargetKind::Global, None, true);
        stale.definition_id = Some(runtime_id.clone());
        overrides.insert_one(stale).await.unwrap();
        metadata
            .insert_one(FeatureFlagMetadata {
                group: None,
                tags: vec![],
                sunset: false,
                id: Uuid::new_v4().to_string(),
                flag_key: "example_ui".into(),
                definition_id: Some(runtime_id.clone()),
                description: Some("Runtime metadata".into()),
                owner: Some(actor.clone()),
                created_at: Utc::now(),
                updated_at: Utc::now(),
                updated_by: actor.clone(),
            })
            .await
            .unwrap();
        assert!(
            get_definition(&db, "example_ui")
                .await
                .unwrap()
                .id
                .is_none()
        );
        assert!(
            !resolve_personal_features(&db, &actor)
                .await
                .unwrap()
                .contains(&"example_ui".into())
        );
        assert!(!list_metadata(&db).await.unwrap().contains_key("example_ui"));
        let row = set_platform_override(&db, "example_ui", &FlagTarget::Global, true, &actor)
            .await
            .unwrap();
        assert!(row.definition_id.is_none());
        let row = patch_metadata(
            &db,
            "example_ui",
            Some(Some("Built-in metadata")),
            None,
            &actor,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(row.definition_id.is_none());
        assert_eq!(
            list_metadata(&db).await.unwrap()["example_ui"]
                .description
                .as_deref(),
            Some("Built-in metadata")
        );
        clear_platform_override(&db, "example_ui", &FlagTarget::Global)
            .await
            .unwrap();
        set_metadata(&db, "example_ui", None, None, &actor)
            .await
            .unwrap();
        assert_eq!(
            overrides
                .count_documents(doc! { "flag_key": "example_ui" })
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            metadata
                .count_documents(doc! { "flag_key": "example_ui" })
                .await
                .unwrap(),
            1
        );

        // A new runtime flag must ignore settings left behind by a retired built-in.
        let key = "retired:reused";
        overrides
            .insert_one(override_row(None, key, FlagTargetKind::Global, None, true))
            .await
            .unwrap();
        metadata
            .insert_one(FeatureFlagMetadata {
                group: None,
                tags: vec![],
                sunset: false,
                id: Uuid::new_v4().to_string(),
                flag_key: key.into(),
                definition_id: None,
                description: Some("Retired metadata".into()),
                owner: Some("Former owner".into()),
                created_at: Utc::now(),
                updated_at: Utc::now(),
                updated_by: actor.clone(),
            })
            .await
            .unwrap();
        let fresh = create_definition(&db, key, "Fresh description", false, &actor)
            .await
            .unwrap();
        assert!(
            !resolve_personal_features(&db, &actor)
                .await
                .unwrap()
                .contains(&key.into())
        );
        assert!(!list_metadata(&db).await.unwrap().contains_key(key));
        let row = set_platform_override(&db, key, &FlagTarget::Global, true, &actor)
            .await
            .unwrap();
        assert_eq!(row.definition_id, fresh.id);
        assert!(
            resolve_personal_features(&db, &actor)
                .await
                .unwrap()
                .contains(&key.into())
        );
        let row = set_metadata(&db, key, Some("Fresh metadata"), None, &actor)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.definition_id, fresh.id);
        clear_platform_override(&db, key, &FlagTarget::Global)
            .await
            .unwrap();
        set_metadata(&db, key, None, None, &actor).await.unwrap();
        assert_eq!(
            overrides
                .count_documents(doc! { "flag_key": key })
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            metadata
                .count_documents(doc! { "flag_key": key })
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn runtime_flags_resolve_defaults_and_scoped_overrides() {
        let db = connect_test_database("runtime_flag_resolution")
            .await
            .expect("MongoDB required");
        let user_id = Uuid::new_v4().to_string();
        let org_id = Uuid::new_v4().to_string();
        db.collection(USERS)
            .insert_many([
                crate::test_utils::test_user(&user_id, crate::models::user::UserType::Person),
                crate::test_utils::test_user(&org_id, crate::models::user::UserType::Org),
            ])
            .await
            .unwrap();
        create_definition(&db, "runtime:test", "Runtime default", true, &user_id)
            .await
            .unwrap();
        assert!(
            resolve_personal_features(&db, &user_id)
                .await
                .unwrap()
                .contains(&"runtime:test".into())
        );
        set_platform_override(&db, "runtime:test", &FlagTarget::Global, false, &user_id)
            .await
            .unwrap();
        assert!(
            !resolve_personal_features(&db, &user_id)
                .await
                .unwrap()
                .contains(&"runtime:test".into())
        );
        set_platform_org_override(&db, &org_id, "runtime:test", true, &user_id)
            .await
            .unwrap();
        assert!(
            resolve_enabled_features(&db, &org_id, &user_id, OrgRole::Member)
                .await
                .unwrap()
                .contains(&"runtime:test".into())
        );
        set_platform_override(
            &db,
            "runtime:test",
            &FlagTarget::User(user_id.clone()),
            false,
            &user_id,
        )
        .await
        .unwrap();
        assert!(
            !resolve_enabled_features(&db, &org_id, &user_id, OrgRole::Member)
                .await
                .unwrap()
                .contains(&"runtime:test".into())
        );
        patch_metadata(
            &db,
            "runtime:test",
            Some(Some("Edited")),
            Some(Some("Team")),
            &user_id,
        )
        .await
        .unwrap();
        assert_eq!(
            list_metadata(&db).await.unwrap()["runtime:test"]
                .description
                .as_deref(),
            Some("Edited")
        );
        set_metadata(&db, "runtime:test", None, None, &user_id)
            .await
            .unwrap();
        assert_eq!(
            get_definition(&db, "runtime:test")
                .await
                .unwrap()
                .created_by
                .as_deref(),
            Some(user_id.as_str())
        );
    }

    #[test]
    fn find_flag_resolves_registry_keys() {
        assert!(find_flag("does-not-exist").is_none());
        assert!(find_flag("experimental:ai-assistant").is_some());
        assert!(find_flag("example_ui").is_some());
    }

    /// Registry keys are a wire contract with `frontend/src/lib/feature-flags.ts`
    /// (`FEATURE_FLAG`). A key that drifts on one side silently disables the
    /// surface it gates instead of failing, so the literals are pinned on both
    /// sides and a rename must be a deliberate two-sided edit.
    #[test]
    fn shipped_registry_key_literals_are_pinned() {
        let shipped: Vec<&str> = FEATURE_FLAGS
            .iter()
            .map(|def| def.key)
            // Test-only placeholder; it has no frontend counterpart.
            .filter(|key| *key != "example_ui")
            .collect();
        assert_eq!(
            shipped,
            vec![
                "auth:oauth-refresh-client-auth-v1",
                "channels:messenger",
                "channels:instagram",
                "auth:invitation-code",
                "auth:oauth-exact-redirects-v1",
                "auth:app-token-management-v1",
                "mobile:new-domains",
                "nyxbot:guest-audience-v1",
                "auth:mobile-mfa",
                "auth:staging-qr-login",
                "assistant:nyxagent-engine",
                "assistant:avatars",
                "assistant:model-policy",
                "assistant:own-model-keys",
                "assistant:model-controls",
                "assistant:workspace-preview",
                "assistant:cma-sandboxes",
                "assistant:skill-pin-disable",
                "assistant:skill-runs",
                "assistant:system-skills",
                "nyxbot:thread-follow",
                "nyxbot:relay-response-recovery",
                "channel:discord-gateway",
                "nyxbot:service-adapters",
                "assistant:operation-scopes",
                "assistant:turn-handoff",
                "assistant:generated-artifacts",
                "assistant:guest-operation-scopes",
                "approval:org-service-named-approvers-v1",
                "assistant:channel-media",
                "assistant:pdf-vision",
                "assistant:channel-guest-media",
                "assistant:guest-handoff",
                "assistant:attachment-writes",
                "assistant:live-turn-gate",
                "assistant:owner-invocations",
                "assistant:machine-capabilities",
                "assistant:saved-login-creations",
                "connections:ownership-transfer",
                "assistant:machine-contexts",
                "assistant:org-instruction-v1",
                "permissions:execution-v1",
                "assistant:hosted-connect-intent-v1",
                "assistant:agent-learning",
                "assistant:notifications",
                "assistant:guild",
                "assistant:workspaces",
                "assistant:workspace-setup",
                "assistant:workspace-requests",
                "assistant:workspace-templates",
                "assistant:workspace-contracts",
                "assistant:workspace-cma-agents",
                "assistant:workspace-org-agents",
                "assistant:org-agents",
                "assistant:org-agent-access-lists-v1",
                "handovers:combined-offer",
                "handovers:admin-takeover",
                "automations:ownership-transfer",
                "assistant:specialist-transfer",
                "nyxbot:org-specialist-channels",
                "assistant:shared-agents",
                "assistant:voice",
                "assistant:voice-agent-key",
                "assistant:voice-openai-platform",
                "assistant:voice-grok",
                "assistant:voice-grok-platform",
                "experimental:ai-assistant",
                "experimental:billing",
                "billing:claims-refills",
                "experimental:org-credit-funding",
                "experimental:cma-sandbox-billing",
                "experimental:cma-sandbox-rate-sync",
                "services:monitoring",
                "diagnostics:crash-reports",
                "inference:platform-models",
                "experimental:direct-chat-engine",
                "mcp:programs",
                "nyxbot:gateway-lark",
                "nyxbot:gateway-feishu",
                "nyxbot:gateway-discord",
                "nyxbot:gateway-slack",
                "nyxbot:gateway-whatsapp",
                "nyxbot:gateway-x",
                "nyxbot:gateway-aurinko",
                "nyxbot:gateway-custom-event",
            ]
        );
        assert!(
            !find_flag(CRASH_REPORTS_FLAG_KEY)
                .expect("crash reporting flag is registered")
                .default_enabled,
            "crash reporting must default to off"
        );
        assert!(
            !find_flag(NYXBOT_RELAY_RESPONSE_RECOVERY_FLAG_KEY)
                .expect("relay response recovery flag is registered")
                .default_enabled,
            "relay response recovery must default to off"
        );
        assert!(
            !find_flag(ASSISTANT_MODEL_CONTROLS_FLAG_KEY)
                .expect("model controls flag is registered")
                .default_enabled,
            "advanced model controls must default to off"
        );
        assert!(
            !find_flag(ASSISTANT_CMA_SANDBOXES_FLAG_KEY)
                .expect("CMA Sandbox flag is registered")
                .default_enabled,
            "CMA Sandbox surfaces must default to off"
        );
        assert!(
            !find_flag(ASSISTANT_VOICE_FLAG_KEY)
                .expect("voice flag is registered")
                .default_enabled,
            "voice must default to off"
        );
    }

    #[tokio::test]
    async fn platform_org_override_crud() {
        let Some(db) = connect_test_database("feature_flag_crud").await else {
            eprintln!("skipping feature flag service test: no local MongoDB available");
            return;
        };
        let org_id = Uuid::new_v4().to_string();
        let actor = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&org_id, UserType::Org))
            .await
            .expect("insert org user");

        let stored = set_platform_org_override(&db, &org_id, "example_ui", true, &actor)
            .await
            .expect("set org override");
        assert_eq!(stored.org_user_id.as_deref(), Some(org_id.as_str()));
        assert_eq!(stored.flag_key, "example_ui");
        assert_eq!(stored.target_kind, FlagTargetKind::Org);
        assert!(stored.target_key.is_none());
        assert!(stored.enabled);
        assert_eq!(stored.updated_by, actor);

        // Resolution reflects the stored override (on).
        let resolved = resolve_enabled_features(&db, &org_id, &actor, OrgRole::Member)
            .await
            .expect("resolve");
        assert!(resolved.contains(&"example_ui".to_string()));

        // Idempotent upsert keeps the same row id, flips value.
        let updated = set_platform_org_override(&db, &org_id, "example_ui", false, &actor)
            .await
            .expect("update org override");
        assert_eq!(updated.id, stored.id);
        assert!(!updated.enabled);
        let resolved = resolve_enabled_features(&db, &org_id, &actor, OrgRole::Member)
            .await
            .expect("resolve after flip");
        assert!(!resolved.contains(&"example_ui".to_string()));

        // The row lands in the org's own override set and the cross-org admin
        // listing, with display enrichment.
        let org_rows = list_overrides(&db, &org_id).await.expect("org rows");
        assert_eq!(org_rows.len(), 1);
        let all = list_all_org_scope_overrides(&db)
            .await
            .expect("all org-scope rows");
        assert!(all.iter().any(|r| r.id == stored.id));
        let display = fetch_override_org_display(&db, &all)
            .await
            .expect("org display");
        assert_eq!(
            display.get(&org_id).and_then(|o| o.display_name.as_deref()),
            Some("Test Org")
        );

        // Clear removes it.
        let removed = clear_platform_org_override(&db, &org_id, "example_ui")
            .await
            .expect("clear");
        assert_eq!(removed.map(|r| r.id), Some(stored.id));
        let after = list_overrides(&db, &org_id)
            .await
            .expect("list after clear");
        assert!(after.is_empty());
    }

    #[tokio::test]
    async fn set_platform_org_override_rejects_unknown_flag_key() {
        let Some(db) = connect_test_database("feature_flag_unknown").await else {
            eprintln!("skipping feature flag service test: no local MongoDB available");
            return;
        };
        let err =
            set_platform_org_override(&db, &Uuid::new_v4().to_string(), "nope", true, "actor")
                .await
                .expect_err("unknown flag rejected");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn workspace_preview_defaults_off_and_supports_targeted_user_rollout() {
        let db = crate::test_utils::connect_transaction_test_database("workspace_preview_audience")
            .await;
        let actor = Uuid::new_v4().to_string();
        let selected_id = Uuid::new_v4().to_string();
        let ordinary_id = Uuid::new_v4().to_string();
        let org_id = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_many([
                test_user(&selected_id, UserType::Person),
                test_user(&ordinary_id, UserType::Person),
                test_user(&org_id, UserType::Org),
            ])
            .await
            .unwrap();
        for id in [&selected_id, &ordinary_id] {
            assert!(
                !resolve_personal_features(&db, id)
                    .await
                    .unwrap()
                    .iter()
                    .any(|key| key == ASSISTANT_WORKSPACE_PREVIEW_FLAG_KEY)
            );
        }
        set_platform_override(
            &db,
            ASSISTANT_WORKSPACE_PREVIEW_FLAG_KEY,
            &FlagTarget::User(selected_id.clone()),
            true,
            &actor,
        )
        .await
        .unwrap();
        for (id, expected) in [(&selected_id, true), (&ordinary_id, false)] {
            assert_eq!(
                resolve_personal_features(&db, id)
                    .await
                    .unwrap()
                    .iter()
                    .any(|key| key == ASSISTANT_WORKSPACE_PREVIEW_FLAG_KEY),
                expected
            );
            assert_eq!(
                resolve_enabled_features(&db, &org_id, id, OrgRole::Member)
                    .await
                    .unwrap()
                    .iter()
                    .any(|key| key == ASSISTANT_WORKSPACE_PREVIEW_FLAG_KEY),
                expected
            );
        }
        set_platform_override(
            &db,
            ASSISTANT_WORKSPACE_PREVIEW_FLAG_KEY,
            &FlagTarget::User(selected_id.clone()),
            false,
            &actor,
        )
        .await
        .unwrap();
        assert!(
            !resolve_personal_features(&db, &selected_id)
                .await
                .unwrap()
                .iter()
                .any(|key| key == ASSISTANT_WORKSPACE_PREVIEW_FLAG_KEY)
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn platform_override_resolves_for_non_org_user() {
        let Some(db) = connect_test_database("feature_flag_platform").await else {
            eprintln!("skipping feature flag service test: no local MongoDB available");
            return;
        };
        let user = Uuid::new_v4().to_string();
        let actor = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user, UserType::Person))
            .await
            .expect("insert target user");

        // A user with zero orgs starts with the code default (off).
        assert!(
            !resolve_personal_features(&db, &user)
                .await
                .expect("resolve personal")
                .contains(&"example_ui".to_string())
        );

        // Global rollout enables it for everyone, org or not.
        let g = set_platform_override(&db, "example_ui", &FlagTarget::Global, true, &actor)
            .await
            .expect("set global");
        assert!(g.org_user_id.is_none());
        assert!(
            resolve_personal_features(&db, &user)
                .await
                .expect("resolve personal")
                .contains(&"example_ui".to_string())
        );

        // A personal per-user override (off) wins over global (on).
        set_platform_override(
            &db,
            "example_ui",
            &FlagTarget::User(user.clone()),
            false,
            &actor,
        )
        .await
        .expect("set personal user");
        assert!(
            !resolve_personal_features(&db, &user)
                .await
                .expect("resolve personal")
                .contains(&"example_ui".to_string())
        );

        // org/role targets are rejected at the platform layer.
        assert!(matches!(
            set_platform_override(&db, "example_ui", &FlagTarget::Org, true, &actor).await,
            Err(AppError::BadRequest(_))
        ));

        // Clearing the global override removes it.
        assert!(
            clear_platform_override(&db, "example_ui", &FlagTarget::Global)
                .await
                .expect("clear global")
                .is_some()
        );
    }

    #[tokio::test]
    async fn set_platform_org_override_requires_existing_org() {
        let Some(db) = connect_test_database("feature_flag_org_validation").await else {
            eprintln!("skipping feature flag service test: no local MongoDB available");
            return;
        };
        let actor = Uuid::new_v4().to_string();
        let person = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&person, UserType::Person))
            .await
            .expect("insert person user");

        // Unknown id and a person account both 404 as "not an org".
        assert!(matches!(
            set_platform_org_override(&db, &Uuid::new_v4().to_string(), "example_ui", true, &actor)
                .await,
            Err(AppError::NotFound(_))
        ));
        assert!(matches!(
            set_platform_org_override(&db, &person, "example_ui", true, &actor).await,
            Err(AppError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn admin_org_override_reaches_member_personal_resolution() {
        use crate::models::org_membership::{
            COLLECTION_NAME as MEMBERSHIPS, MemberScopeSource, OrgMembership,
        };

        let Some(db) = connect_test_database("feature_flag_admin_org").await else {
            eprintln!("skipping feature flag service test: no local MongoDB available");
            return;
        };
        let org_id = Uuid::new_v4().to_string();
        let member_id = Uuid::new_v4().to_string();
        let outsider_id = Uuid::new_v4().to_string();
        let actor = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&org_id, UserType::Org))
            .await
            .expect("insert org user");
        db.collection::<OrgMembership>(MEMBERSHIPS)
            .insert_one(OrgMembership {
                eligibility_revision: 0,
                id: Uuid::new_v4().to_string(),
                org_user_id: org_id.clone(),
                member_user_id: member_id.clone(),
                role: OrgRole::Member,
                scope_source: MemberScopeSource::Inherit,
                allowed_service_ids: None,
                created_at: Utc::now(),
                revoked_at: None,
            })
            .await
            .expect("insert membership");

        // The prod scenario: platform admin enables the flag org-wide without
        // being an org member; the member's personal resolution picks it up.
        let row = set_platform_org_override(&db, &org_id, "example_ui", true, &actor)
            .await
            .expect("admin org enable");
        assert_eq!(row.org_user_id.as_deref(), Some(org_id.as_str()));
        assert_eq!(row.target_kind, FlagTargetKind::Org);
        assert!(
            resolve_personal_features(&db, &member_id)
                .await
                .expect("resolve member")
                .contains(&"example_ui".to_string())
        );
        // A non-member sees nothing from the org grant.
        assert!(
            !resolve_personal_features(&db, &outsider_id)
                .await
                .expect("resolve outsider")
                .contains(&"example_ui".to_string())
        );

        // Clear removes the grant; resolution falls back to default (off).
        assert!(
            clear_platform_org_override(&db, &org_id, "example_ui")
                .await
                .expect("admin org clear")
                .is_some()
        );
        assert!(
            !resolve_personal_features(&db, &member_id)
                .await
                .expect("resolve after clear")
                .contains(&"example_ui".to_string())
        );
    }

    #[tokio::test]
    async fn mobile_mfa_required_resolves_live_org_override_for_person() {
        let db =
            crate::test_utils::connect_transaction_test_database("mobile_mfa_org_override").await;
        let org = Uuid::new_v4().to_string();
        let person = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&org, UserType::Org))
            .await
            .unwrap();
        db.collection::<User>(USERS)
            .insert_one(test_user(&person, UserType::Person))
            .await
            .unwrap();
        db.collection::<crate::models::org_membership::OrgMembership>(
            crate::models::org_membership::COLLECTION_NAME,
        )
        .insert_one(crate::test_utils::test_membership(
            &org,
            &person,
            OrgRole::Member,
            None,
        ))
        .await
        .unwrap();
        assert!(!mobile_mfa_required(&db, &person).await.unwrap());
        set_platform_org_override(&db, &org, MOBILE_MFA_FLAG_KEY, true, &person)
            .await
            .unwrap();
        assert!(mobile_mfa_required(&db, &person).await.unwrap());
        db.collection::<bson::Document>(crate::models::org_membership::COLLECTION_NAME)
            .update_one(
                doc! {"org_user_id": &org, "member_user_id": &person},
                doc! {"$set": {"revoked_at": bson::DateTime::now()}},
            )
            .await
            .unwrap();
        assert!(!mobile_mfa_required(&db, &person).await.unwrap());
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn service_monitoring_is_default_off_and_follows_live_actor_overrides() {
        let db = crate::test_utils::connect_transaction_test_database("monitoring_flag").await;
        let flag = SERVICE_MONITORING_FLAG_KEY;
        assert!(!find_flag(flag).unwrap().default_enabled);
        let person = Uuid::new_v4().to_string();
        let org = Uuid::new_v4().to_string();
        for (id, kind) in [(&person, UserType::Person), (&org, UserType::Org)] {
            db.collection::<User>(USERS)
                .insert_one(test_user(id, kind))
                .await
                .unwrap();
        }
        db.collection(crate::models::org_membership::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_membership(
                &org,
                &person,
                OrgRole::Member,
                None,
            ))
            .await
            .unwrap();
        assert!(!personal_flag_enabled(&db, &person, flag).await.unwrap());
        set_platform_org_override(&db, &org, flag, true, &person)
            .await
            .unwrap();
        assert!(personal_flag_enabled(&db, &person, flag).await.unwrap());
        let other = Uuid::new_v4().to_string();
        assert!(!personal_flag_enabled(&db, &other, flag).await.unwrap());
        set_platform_override(&db, flag, &FlagTarget::User(person.clone()), false, &person)
            .await
            .unwrap();
        assert!(!personal_flag_enabled(&db, &person, flag).await.unwrap());
        clear_platform_override(&db, flag, &FlagTarget::User(person.clone()))
            .await
            .unwrap();
        assert!(personal_flag_enabled(&db, &person, flag).await.unwrap());
        db.collection::<bson::Document>(crate::models::org_membership::COLLECTION_NAME)
            .update_one(
                doc! {"org_user_id": &org, "member_user_id": &person},
                doc! {"$set": {"revoked_at": bson::DateTime::now()}},
            )
            .await
            .unwrap();
        assert!(!personal_flag_enabled(&db, &person, flag).await.unwrap());
        db.drop().await.unwrap();
    }

    #[test]
    fn metadata_fields_normalize_and_bound() {
        assert_eq!(normalize_metadata_field(None, 10, "owner").unwrap(), None);
        assert_eq!(
            normalize_metadata_field(Some("   "), 10, "owner").unwrap(),
            None
        );
        assert_eq!(
            normalize_metadata_field(Some("  team  "), 10, "owner").unwrap(),
            Some("team".to_string())
        );
        // The budget counts characters, not bytes, so multi-byte owners get
        // the same allowance as ASCII ones.
        assert_eq!(
            normalize_metadata_field(Some("平台团队"), 4, "owner").unwrap(),
            Some("平台团队".to_string())
        );
        assert!(matches!(
            normalize_metadata_field(Some("平台团队五"), 4, "owner"),
            Err(AppError::BadRequest(_))
        ));
    }

    #[tokio::test]
    async fn metadata_crud_round_trip() {
        let Some(db) = connect_test_database("feature_flag_metadata").await else {
            eprintln!("skipping feature flag metadata test: no local MongoDB available");
            return;
        };
        let actor = Uuid::new_v4().to_string();

        // No row until an admin writes one.
        assert!(list_metadata(&db).await.expect("empty list").is_empty());

        let stored = set_metadata(
            &db,
            "example_ui",
            Some("  Gates the redesigned panel.  "),
            Some("  Platform team  "),
            &actor,
        )
        .await
        .expect("set metadata")
        .expect("row present");
        assert_eq!(
            stored.description.as_deref(),
            Some("Gates the redesigned panel.")
        );
        assert_eq!(stored.owner.as_deref(), Some("Platform team"));
        assert_eq!(stored.updated_by, actor);

        // Full-replace: an omitted field is cleared, and the row keeps its id.
        let updated = set_metadata(&db, "example_ui", None, Some("Growth team"), &actor)
            .await
            .expect("update metadata")
            .expect("row present");
        assert_eq!(updated.id, stored.id);
        assert!(updated.description.is_none());
        assert_eq!(updated.owner.as_deref(), Some("Growth team"));

        let listed = list_metadata(&db).await.expect("list metadata");
        assert_eq!(
            listed
                .get("example_ui")
                .and_then(|row| row.owner.as_deref()),
            Some("Growth team")
        );

        // Clearing every field deletes the row rather than leaving a husk.
        assert!(
            set_metadata(&db, "example_ui", Some("  "), None, &actor)
                .await
                .expect("clear metadata")
                .is_none()
        );
        assert!(
            list_metadata(&db)
                .await
                .expect("list after clear")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn metadata_rejects_unknown_flag_and_overlong_fields() {
        let Some(db) = connect_test_database("feature_flag_metadata_validation").await else {
            eprintln!("skipping feature flag metadata validation test: no local MongoDB available");
            return;
        };
        let actor = Uuid::new_v4().to_string();

        assert!(matches!(
            set_metadata(&db, "nope", Some("x"), None, &actor).await,
            Err(AppError::BadRequest(_))
        ));
        assert!(matches!(
            set_metadata(
                &db,
                "example_ui",
                Some(&"x".repeat(MAX_FLAG_DESCRIPTION_LEN + 1)),
                None,
                &actor,
            )
            .await,
            Err(AppError::BadRequest(_))
        ));
        assert!(matches!(
            set_metadata(
                &db,
                "example_ui",
                None,
                Some(&"x".repeat(MAX_FLAG_OWNER_LEN + 1)),
                &actor,
            )
            .await,
            Err(AppError::BadRequest(_))
        ));
    }

    #[tokio::test]
    async fn metadata_for_retired_flags_is_not_listed() {
        let Some(db) = connect_test_database("feature_flag_metadata_retired").await else {
            eprintln!("skipping feature flag retired metadata test: no local MongoDB available");
            return;
        };
        // A row left behind by a flag that has since been deleted from the
        // registry must never surface as if the flag still existed.
        db.collection::<FeatureFlagMetadata>(METADATA_COLLECTION)
            .insert_one(FeatureFlagMetadata {
                group: None,
                tags: vec![],
                sunset: false,
                definition_id: None,
                id: Uuid::new_v4().to_string(),
                flag_key: "retired_flag".to_string(),
                description: Some("Long gone.".to_string()),
                owner: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
                updated_by: "actor".to_string(),
            })
            .await
            .expect("insert stale row");
        assert!(
            !list_metadata(&db)
                .await
                .expect("list metadata")
                .contains_key("retired_flag")
        );
    }

    #[tokio::test]
    async fn revoked_membership_does_not_grant() {
        use crate::models::org_membership::{
            COLLECTION_NAME as MEMBERSHIPS, MemberScopeSource, OrgMembership,
        };

        let Some(db) = connect_test_database("feature_flag_revoked_member").await else {
            eprintln!("skipping feature flag service test: no local MongoDB available");
            return;
        };
        let org_id = Uuid::new_v4().to_string();
        let member_id = Uuid::new_v4().to_string();
        let actor = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&org_id, UserType::Org))
            .await
            .expect("insert org user");
        db.collection::<OrgMembership>(MEMBERSHIPS)
            .insert_one(OrgMembership {
                eligibility_revision: 0,
                id: Uuid::new_v4().to_string(),
                org_user_id: org_id.clone(),
                member_user_id: member_id.clone(),
                role: OrgRole::Member,
                scope_source: MemberScopeSource::Inherit,
                allowed_service_ids: None,
                created_at: Utc::now(),
                revoked_at: Some(Utc::now()),
            })
            .await
            .expect("insert revoked membership");

        set_platform_org_override(&db, &org_id, "example_ui", true, &actor)
            .await
            .expect("admin org enable");
        assert!(
            !resolve_personal_features(&db, &member_id)
                .await
                .expect("resolve revoked member")
                .contains(&"example_ui".to_string())
        );
    }

    #[tokio::test]
    async fn admin_form_metadata_patch_preserves_disjoint_writes_and_clears() {
        let db = connect_test_database("admin_form_metadata_patch")
            .await
            .expect("Mongo required");
        set_metadata(&db, "example_ui", Some("Old"), Some("Original owner"), "a")
            .await
            .unwrap();
        patch_metadata(&db, "example_ui", None, Some(Some("New owner")), "b")
            .await
            .unwrap();
        let saved = patch_metadata(&db, "example_ui", Some(Some("New description")), None, "a")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.owner.as_deref(), Some("New owner"));
        let saved = patch_metadata(&db, "example_ui", Some(None), None, "a")
            .await
            .unwrap()
            .unwrap();
        assert!(saved.description.is_none());
        assert_eq!(saved.owner.as_deref(), Some("New owner"));
        assert!(
            patch_metadata(&db, "example_ui", None, Some(Some("  ")), "a")
                .await
                .unwrap()
                .is_none()
        );
        assert!(!list_metadata(&db).await.unwrap().contains_key("example_ui"));
        let saved = patch_metadata(&db, "example_ui", None, Some(Some("Restored")), "b")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.owner.as_deref(), Some("Restored"));
        let unchanged = patch_metadata(&db, "example_ui", None, None, "a")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.updated_at, saved.updated_at);
        // PUT remains a full replacement.
        let replaced = set_metadata(&db, "example_ui", Some("PUT"), None, "a")
            .await
            .unwrap()
            .unwrap();
        assert!(replaced.owner.is_none());
    }

    #[test]
    fn channel_media_attachment_writes_and_generated_artifacts_are_registered_default_off() {
        for key in [
            TURN_HANDOFF_FLAG_KEY,
            ASSISTANT_GENERATED_ARTIFACTS_FLAG_KEY,
            ASSISTANT_CHANNEL_MEDIA_FLAG_KEY,
            ASSISTANT_CHANNEL_GUEST_MEDIA_FLAG_KEY,
            GUEST_HANDOFF,
            ASSISTANT_ATTACHMENT_WRITES_FLAG_KEY,
        ] {
            let flag = FEATURE_FLAGS.iter().find(|flag| flag.key == key).unwrap();
            assert!(!flag.default_enabled);
        }
    }

    #[tokio::test]
    async fn targeted_personal_flags_bound_commands_for_unrelated_org_and_personal_disable() {
        use mongodb::event::{EventHandler, command::CommandEvent};
        use std::sync::{Arc, Mutex};
        let commands = Arc::new(Mutex::new(Vec::<bson::Document>::new()));
        let recorded = commands.clone();
        let db = crate::test_utils::connect_test_database_with_command_handler(
            "feature_flag_targeted_counts",
            EventHandler::callback(move |event| {
                if let CommandEvent::Started(event) = event {
                    recorded.lock().unwrap().push(event.command);
                }
            }),
        )
        .await
        .unwrap();
        let person = Uuid::new_v4().to_string();
        let keys = [AGENT_LEARNING_FLAG_KEY, SYSTEM_SKILLS_FLAG_KEY];
        let overrides = db.collection::<FeatureFlagOverride>(COLLECTION_NAME);
        for rows in [
            vec![],
            vec![override_row(
                Some("unrelated-org"),
                keys[1],
                FlagTargetKind::Org,
                None,
                true,
            )],
            (0..1500)
                .map(|i| {
                    override_row(
                        Some(&format!("unrelated-org-{i}")),
                        keys[1],
                        FlagTargetKind::Role,
                        Some("member"),
                        true,
                    )
                })
                .collect(),
            vec![
                override_row(None, keys[1], FlagTargetKind::Global, None, true),
                override_row(None, keys[1], FlagTargetKind::User, Some(&person), false),
            ],
        ] {
            overrides.delete_many(doc! {}).await.unwrap();
            if !rows.is_empty() {
                overrides.insert_many(rows).await.unwrap();
            }
            commands.lock().unwrap().clear();
            assert!(
                personal_flags_enabled(&db, &person, &keys)
                    .await
                    .unwrap()
                    .is_empty()
            );
            let observed = commands.lock().unwrap().clone();
            assert_eq!(
                observed.len(),
                1,
                "no membership read or getMore: {observed:?}"
            );
            assert_eq!(observed[0].get_str("aggregate"), Ok(COLLECTION_NAME));
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn live_turn_gate_targets_current_overrides_on_each_check() {
        use mongodb::event::{EventHandler, command::CommandEvent};
        use std::sync::{Arc, Mutex};
        let commands = Arc::new(Mutex::new(Vec::new()));
        let observed = commands.clone();
        let db = crate::test_utils::connect_test_database_with_command_handler(
            "live_turn_gate_reads",
            EventHandler::callback(move |event| {
                if let CommandEvent::Started(event) = event {
                    observed.lock().unwrap().push(event.command);
                }
            }),
        )
        .await
        .unwrap();
        let person = Uuid::new_v4().to_string();
        let key = ASSISTANT_LIVE_TURN_GATE_FLAG_KEY;
        let overrides = db.collection::<FeatureFlagOverride>(COLLECTION_NAME);
        overrides
            .insert_one(override_row(None, key, FlagTargetKind::Global, None, true))
            .await
            .unwrap();
        assert!(personal_flag_enabled(&db, &person, key).await.unwrap());
        overrides
            .insert_one(override_row(
                None,
                key,
                FlagTargetKind::User,
                Some(&person),
                false,
            ))
            .await
            .unwrap();
        for _ in 0..2 {
            commands.lock().unwrap().clear();
            assert!(!personal_flag_enabled(&db, &person, key).await.unwrap());
            let reads = std::mem::take(&mut *commands.lock().unwrap());
            assert_eq!(reads.len(), 1);
            assert_eq!(reads[0].get_str("aggregate"), Ok(COLLECTION_NAME));
        }
        overrides
            .delete_many(doc! {"target_key":&person})
            .await
            .unwrap();
        assert!(personal_flag_enabled(&db, &person, key).await.unwrap());
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn shared_personal_flags_match_live_personal_precedence() {
        use crate::models::org_membership::{
            COLLECTION_NAME as MEMBERSHIPS, MemberScopeSource, OrgMembership,
        };
        let db = connect_test_database("feature_flag_shared_personal")
            .await
            .unwrap();
        let person = Uuid::new_v4().to_string();
        let outsider = Uuid::new_v4().to_string();
        let org = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&org, UserType::Org))
            .await
            .unwrap();
        db.collection::<OrgMembership>(MEMBERSHIPS)
            .insert_one(OrgMembership {
                eligibility_revision: 0,
                id: Uuid::new_v4().to_string(),
                org_user_id: org.clone(),
                member_user_id: person.clone(),
                role: OrgRole::Member,
                scope_source: MemberScopeSource::Inherit,
                allowed_service_ids: None,
                created_at: Utc::now(),
                revoked_at: None,
            })
            .await
            .unwrap();
        // A revoked membership must behave exactly like a non-member, even
        // for role-targeted overrides in an otherwise matching organization.
        db.collection::<OrgMembership>(MEMBERSHIPS)
            .insert_one(OrgMembership {
                eligibility_revision: 0,
                id: Uuid::new_v4().to_string(),
                org_user_id: org.clone(),
                member_user_id: outsider.clone(),
                role: OrgRole::Admin,
                scope_source: MemberScopeSource::Inherit,
                allowed_service_ids: None,
                created_at: Utc::now(),
                revoked_at: Some(Utc::now()),
            })
            .await
            .unwrap();
        let keys = [AGENT_LEARNING_FLAG_KEY, SYSTEM_SKILLS_FLAG_KEY];
        let overrides = db.collection::<FeatureFlagOverride>(COLLECTION_NAME);
        for rows in [
            vec![],
            vec![
                override_row(None, keys[0], FlagTargetKind::User, Some(&person), true),
                override_row(None, keys[1], FlagTargetKind::User, Some(&outsider), true),
            ],
            vec![
                override_row(None, keys[0], FlagTargetKind::Global, None, true),
                override_row(None, keys[0], FlagTargetKind::User, Some(&person), false),
            ],
            vec![
                override_row(Some(&org), keys[1], FlagTargetKind::Org, None, true),
                override_row(None, keys[1], FlagTargetKind::User, Some(&person), false),
            ],
            vec![
                override_row(None, keys[1], FlagTargetKind::Global, None, true),
                override_row(Some(&org), keys[1], FlagTargetKind::Org, None, false),
            ],
            vec![override_row(
                Some(&org),
                keys[1],
                FlagTargetKind::Role,
                Some("admin"),
                true,
            )],
            vec![
                override_row(
                    Some(&org),
                    keys[1],
                    FlagTargetKind::Role,
                    Some("member"),
                    true,
                ),
                override_row(
                    Some(&org),
                    keys[1],
                    FlagTargetKind::Role,
                    Some("admin"),
                    false,
                ),
            ],
        ] {
            overrides.delete_many(doc! {}).await.unwrap();
            if !rows.is_empty() {
                overrides.insert_many(rows).await.unwrap();
            }
            for actor in [&person, &outsider] {
                let mut shared = personal_flags_enabled(&db, actor, &keys).await.unwrap();
                let mut full: Vec<_> = resolve_personal_features(&db, actor)
                    .await
                    .unwrap()
                    .into_iter()
                    .filter(|key| keys.contains(&key.as_str()))
                    .collect();
                shared.sort();
                full.sort();
                assert_eq!(shared, full);
            }
        }
        // Every absent/on/off combination at each precedence level, with an
        // unrelated org enable and another person's override always present.
        for shape in 0_u32..3_u32.pow(5) {
            let mut rows = vec![
                override_row(Some("other-org"), keys[1], FlagTargetKind::Org, None, true),
                override_row(None, keys[1], FlagTargetKind::User, Some(&outsider), true),
            ];
            for (level, (scope, kind, target)) in [
                (None, FlagTargetKind::Global, None),
                (Some(org.as_str()), FlagTargetKind::Org, None),
                (Some(org.as_str()), FlagTargetKind::Role, Some("member")),
                (
                    Some(org.as_str()),
                    FlagTargetKind::User,
                    Some(person.as_str()),
                ),
                (None, FlagTargetKind::User, Some(person.as_str())),
            ]
            .into_iter()
            .enumerate()
            {
                let state = (shape / 3_u32.pow(level as u32)) % 3;
                if state != 0 {
                    rows.push(override_row(scope, keys[1], kind, target, state == 1));
                }
            }
            overrides.delete_many(doc! {}).await.unwrap();
            overrides.insert_many(rows).await.unwrap();
            for actor in [&person, &outsider] {
                let targeted = personal_flags_enabled(&db, actor, &keys).await.unwrap();
                let full: Vec<_> = resolve_personal_features(&db, actor)
                    .await
                    .unwrap()
                    .into_iter()
                    .filter(|key| keys.contains(&key.as_str()))
                    .collect();
                assert_eq!(targeted, full, "shape {shape}, actor {actor}");
            }
        }
        assert!(
            personal_flags_enabled(&db, &person, &["unknown"])
                .await
                .is_err()
        );
        assert!(
            personal_flags_enabled(&db, &person, &[INVITATION_CODE_FLAG_KEY])
                .await
                .is_err()
        );
        db.drop().await.unwrap();
    }
}
