//! JSON projections and wire types from crates with no OpenAPI dependency.
#![allow(dead_code)]

use crate::models::downstream_service::ProxyOperationRule;
use serde::Serialize;
use std::collections::BTreeMap;
use utoipa::ToSchema;

#[derive(ToSchema, Serialize)]
pub(crate) struct OperationRevision {
    api_key_id: String,
    service_id: String,
    revision: i64,
    all_operations: bool,
}

#[derive(ToSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OperationSelection {
    expected_revision: i64,
    #[schema(required = false)]
    all_operations: bool,
    #[schema(required = false)]
    endpoint_ids: Vec<String>,
    #[schema(required = false)]
    rules: Vec<ProxyOperationRule>,
    contract_digest: Option<String>,
    #[schema(required = false)]
    inputs: BTreeMap<String, OperationInputs>,
}

#[derive(ToSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OperationInputs {
    #[schema(required = false)]
    path: BTreeMap<String, OperationValueRule>,
    query: Option<BTreeMap<String, OperationQueryRule>>,
    body: Option<OperationJsonShape>,
}

#[derive(ToSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct OperationQueryRule {
    #[schema(required = false)]
    required: bool,
    rule: OperationValueRule,
}

#[derive(ToSchema, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum OperationValueRule {
    Exact { value: serde_json::Value },
    OneOf { values: Vec<serde_json::Value> },
    MaxInteger { value: u64 },
    MaxLength { value: usize },
}

#[derive(ToSchema, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum OperationJsonShape {
    Object {
        #[schema(no_recursion)]
        properties: BTreeMap<String, OperationJsonShape>,
        #[schema(required = false)]
        required: Vec<String>,
    },
    Array {
        #[schema(no_recursion)]
        items: Box<OperationJsonShape>,
        max_items: usize,
    },
    String {
        max_length: usize,
    },
    Integer {
        minimum: i64,
        maximum: i64,
    },
    Number {
        minimum: i64,
        maximum: i64,
        max_fraction_digits: u8,
    },
    Boolean,
    Exact {
        value: serde_json::Value,
    },
    OneOf {
        values: Vec<serde_json::Value>,
    },
}

#[derive(ToSchema, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct MachineCapabilities {
    shell: bool,
    files: bool,
    browser: bool,
    computer: bool,
    developer_browser: bool,
}

// Public node metadata from nyxid-machine. No OpenAPI dependency in the wire crate.

#[derive(ToSchema, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MachineConfirmation {
    None,
    Changes,
    All,
}

#[derive(ToSchema, Serialize)]
#[serde(rename_all = "snake_case")]
enum MachineComputerMode {
    Standard,
    Unrestricted,
}

#[derive(ToSchema, Serialize)]
struct MachineBrowserPolicyMismatch {
    reason: String,
    setup_command: String,
}

#[derive(ToSchema, Serialize)]
struct MachineComputerPermissions {
    #[schema(required)]
    screen_recording: Option<bool>,
    #[schema(required)]
    accessibility: Option<bool>,
}

#[derive(ToSchema, Serialize)]
pub(crate) struct MachineProfile {
    version: u32,
    runtime_id: String,
    shell: bool,
    files: bool,
    computer: bool,
    #[schema(required)]
    browser: Option<bool>,
    authority_versions: Vec<u32>,
    authority_timing_v1: bool,
    exact_cancel: bool,
    owner_paste_chunks: bool,
    takeover_correlation: bool,
    guest_handoff_v1: bool,
    #[schema(required)]
    separated: Option<MachineSupport>,
    #[schema(required)]
    separation_evidence: Option<MachineEvidence>,
    #[schema(required)]
    separation_choice: Option<MachineChoice>,
    os: String,
    arch: String,
    roots: Vec<String>,
    computer_mode: MachineComputerMode,
    #[schema(required)]
    cua_version: Option<String>,
    computer_tools: Vec<String>,
    computer_ready: bool,
    #[schema(required)]
    computer_permissions: Option<MachineComputerPermissions>,
    browser_isolated: bool,
    #[schema(required)]
    commands_isolated: Option<bool>,
    saved_login_ready: bool,
    browser_tools: bool,
    #[schema(nullable = false)]
    browser_policy_mismatch: Option<MachineBrowserPolicyMismatch>,
    #[schema(required)]
    installation: Option<MachineInstallation>,
    updater_ready: bool,
    #[schema(required)]
    updater: Option<MachineCompanionStatus>,
}

#[derive(ToSchema, Serialize)]
struct MachineSupport {
    available: bool,
    #[schema(required)]
    landlock_abi: Option<u32>,
    #[schema(required)]
    reason: Option<String>,
}

#[derive(ToSchema, Serialize)]
struct MachineEvidence {
    version: u32,
    os: String,
    #[schema(required)]
    landlock_abi: Option<u32>,
    #[schema(required)]
    separate_users: Option<bool>,
    #[schema(required)]
    credential_custody: Option<bool>,
    #[schema(required)]
    managed_browser_configured: Option<bool>,
    #[schema(required)]
    command_seccomp: Option<bool>,
    #[schema(required)]
    landlock_enforced: Option<bool>,
    #[schema(required)]
    managed_browser_sandbox: Option<bool>,
    #[schema(required)]
    managed_browser_policy: Option<bool>,
    #[schema(required)]
    apparmor_userns_restricted: Option<bool>,
    probe_timed_out: bool,
    browser_sandbox_unobservable_in_container: bool,
}

#[derive(ToSchema, Serialize)]
#[serde(rename_all = "snake_case")]
enum MachineChoice {
    Automatic,
    RequireSeparated,
    SharedLegacy,
}

#[derive(ToSchema, Serialize)]
#[serde(rename_all = "snake_case")]
enum MachineInstallation {
    Container,
    Native,
}

#[derive(ToSchema, Serialize)]
struct MachineCompanionStatus {
    version: String,
    #[schema(required)]
    digest: Option<String>,
    #[schema(required)]
    target_version: Option<String>,
    phase: String,
    #[schema(required)]
    code: Option<String>,
}

// Serde fills these defaults on input and always writes them on output.
#[derive(ToSchema, Serialize)]
pub(crate) struct TriggerScheduleOutput {
    #[serde(flatten)]
    timing: crate::handlers::trigger_schedule_dto::ScheduleTimingDto,
    #[schema(required)]
    start: Option<chrono::DateTime<chrono::Utc>>,
    #[schema(required)]
    end: Option<chrono::DateTime<chrono::Utc>>,
    #[schema(required)]
    max_runs: Option<u32>,
    #[schema(required)]
    grace_seconds: Option<u32>,
}

#[derive(ToSchema, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum TriggerDeliveryOutput {
    Webhook {
        url: String,
    },
    Agent {
        conversation_id: String,
    },
    Notification,
    Assistant {
        confirmation_policy: crate::models::trigger_schedule::ConfirmationPolicy,
        agent_id: String,
        #[schema(required)]
        thread_policy: Option<crate::models::trigger_schedule::ThreadPolicy>,
        instruction: String,
        deliver_to: crate::models::trigger_schedule::DeliverTo,
    },
}
