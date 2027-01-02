//! Fleet capability support, separate from flag precedence and node OS support.
//! Optional roster/drain declarations are diagnostic. Observations cannot discover
//! binaries predating this observation protocol behind a load balancer.
use chrono::{DateTime, Duration, Utc};
use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database,
    bson::{self, doc},
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, OnceLock},
    time::Instant,
};

#[derive(Clone, Debug)]
pub struct Runtime {
    pub(crate) retirement_cohort: Option<String>,
    admission_readiness: Arc<Mutex<AdmissionReadiness>>,
    pub identity: ReplicaIdentity,
    pub config: RolloutConfig,
    pub platform_policy_required: bool,
    activation_progress: Arc<Mutex<BTreeMap<String, ActivationProgress>>>,
}

#[derive(Debug, Default)]
struct AdmissionReadiness {
    handoffs: [bool; 3],
    accepted_answers: bool,
    valid_until: Option<Instant>,
}

#[derive(Debug)]
struct ActivationProgress {
    since: Instant,
    last_observed: Instant,
}

impl Runtime {
    pub fn new(
        identity: ReplicaIdentity,
        config: RolloutConfig,
        platform_policy_required: bool,
    ) -> Self {
        Self {
            retirement_cohort: None,
            admission_readiness: Default::default(),
            identity,
            config,
            platform_policy_required,
            activation_progress: Default::default(),
        }
    }

    fn reset_activation(&self, capability: Option<&str>) {
        let mut pending = self
            .activation_progress
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(capability) = capability {
            pending.remove(capability);
        } else {
            pending.clear();
        }
    }

    fn settled(&self, capability: &str, now: Instant) -> bool {
        let mut pending = self
            .activation_progress
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let progress = pending
            .entry(capability.to_owned())
            .or_insert(ActivationProgress {
                since: now,
                last_observed: now,
            });
        // A longer gap could hide an unsupported generation's entire live observation.
        if now.saturating_duration_since(progress.last_observed)
            > std::time::Duration::from_secs(MAX_AGE_SECS as u64)
        {
            progress.since = now;
        }
        progress.last_observed = now;
        now.saturating_duration_since(progress.since) >= ACTIVATION_SETTLE_WINDOW
    }

    fn pending_seconds(&self, capability: &str, now: Instant) -> Option<u64> {
        self.activation_progress
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(capability)
            .map(|progress| {
                let remaining = ACTIVATION_SETTLE_WINDOW
                    .saturating_sub(now.saturating_duration_since(progress.since));
                remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
            })
    }
}
static RUNTIME: OnceLock<Runtime> = OnceLock::new();

pub fn initialize(runtime: Runtime) {
    RUNTIME
        .set(runtime)
        .expect("security rollout runtime initialized twice");
}
pub(crate) fn local_generation() -> Option<&'static str> {
    RUNTIME
        .get()
        .map(|runtime| runtime.identity.generation_id.as_str())
}

pub(crate) const TURN_HANDOFF: &str = "assistant:turn-handoff-v2";
pub(crate) const TEAM_HANDOFF: &str = "assistant:turn-handoff-v3";
pub(crate) const CHAT_HANDOFF: &str = "assistant:turn-handoff-v4";

pub(crate) fn turn_restart_enrollment_ready() -> bool {
    admission_ready(|snapshot| snapshot.handoffs[0])
}

pub(crate) fn team_restart_enrollment_ready() -> bool {
    admission_ready(|snapshot| snapshot.handoffs[1])
}

pub(crate) fn chat_restart_enrollment_ready() -> bool {
    admission_ready(|snapshot| snapshot.handoffs[2])
}

pub(crate) fn accepted_answer_enrollment_ready() -> bool {
    admission_ready(|snapshot| snapshot.accepted_answers)
}

fn admission_ready(supports: impl FnOnce(&AdmissionReadiness) -> bool) -> bool {
    RUNTIME
        .get()
        .and_then(|local| local.admission_readiness.lock().ok())
        .is_some_and(|snapshot| {
            snapshot
                .valid_until
                .is_some_and(|until| Instant::now() < until)
                && supports(&snapshot)
        })
}
fn runtime() -> AppResult<&'static Runtime> {
    RUNTIME.get().ok_or(AppError::SecurityReadinessUnavailable)
}
use crate::models::security_capability_activation::{
    COLLECTION_NAME as ROLLOUTS, RECORD_KIND, SecurityCapabilityActivation,
};
const PLATFORM_CUTOVER: &str = "platform-policy-v1";

use super::node_owner_service::ReplicaIdentity;
use crate::{
    errors::{AppError, AppResult},
    models::security_replica::{COLLECTION_NAME, SecurityReplica},
};

pub const PLATFORM_POLICY: &str = "platform:operation-policy";
pub(crate) const MCP_PROGRAMS: &str = "mcp:programs-v1";
pub(crate) const CLIENT_KEY_RENEWAL: &str = "oauth:client-key-renewal-v1";
pub(crate) const CALLER_BINDINGS: &str = "oauth:caller-bindings-v1";
pub(crate) const APP_CONSENT: &str = "oauth:app-consent-v1";
pub const CAPABILITIES: &[&str] = &[
    APP_CONSENT,
    CALLER_BINDINGS,
    CLIENT_KEY_RENEWAL,
    MCP_PROGRAMS,
    super::catalog_spec_sync::GITHUB_FILE_WRITE,
    super::catalog_spec_sync::GITHUB_PR_WRITE,
    super::catalog_spec_sync::GITHUB_ACTIONS_WRITE,
    super::catalog_spec_sync::GITHUB_GIT_WRITE,
    super::ownership_transfer_service::consent::READINESS,
    super::ownership_transfer_service::connection::FLAG,
    super::saved_login_service::receipt_create::READINESS,
    super::agent_skillset_service::READINESS,
    super::skill_template_catalog_service::READINESS,
    super::execution_permission_dispatch::proposals::continuation::READINESS,
    super::approval_service::RULES_READINESS,
    super::device_code_service::USER_CODE_READINESS,
    super::billing::offers::READINESS,
    super::billing::schedules::recipients::READINESS,
    super::assistant_wake_service::READINESS,
    super::guild::READINESS,
    super::guild::VALUES_READINESS,
    super::guild::PART_OPTIONS_READINESS,
    super::guild::PART_REVISIONS_READINESS,
    super::guild::RESULT_CORRECTION_READINESS,
    super::guild::TOOL_CHECK_READINESS,
    super::guild::SERVICE_JOBS_READINESS,
    super::guild::JOB_CONTINUATION_READINESS,
    super::guild::CARD_READINESS,
    super::guild::REPLAY_READINESS,
    super::guild::MULTI_SHARE_READINESS,
    super::assistant_workspaces::setup::READINESS,
    super::assistant_workspaces::setup::COMPUTER_READY,
    super::assistant_workspaces::setup::plans::READY,
    super::assistant_workspaces::setup::requests::READY,
    super::assistant_workspaces::setup::requests::EXPANDED_READY,
    super::assistant_workspaces::setup::requests::sharing::SHARE_READY,
    super::assistant_workspaces::setup::requests::sharing::TOOLS_READY,
    super::assistant_workspaces::setup::plans::AGENT_NAMES_READY,
    super::assistant_workspaces::setup::plans::HIRE_READY,
    super::assistant_workspaces::setup::plans::HIRE_ACCESS_READY,
    super::assistant_workspaces::setup::plans::COORDINATOR_READY,
    super::assistant_workspaces::setup::plans::INSTRUCTIONS_READY,
    super::assistant_workspaces::setup::plans::ANY_COORDINATOR_READY,
    super::assistant_workspaces::setup::SPEND_READY,
    super::assistant_workspaces::setup::CREATE_READY,
    super::assistant_workspaces::setup::templates::READY,
    super::assistant_workspaces::setup::templates::SKILLS_READY,
    super::assistant_workspaces::setup::SETUP_IDS_READY,
    super::assistant_workspaces::setup::templates::SHARE_READY,
    super::assistant_workspaces::setup::cma::create::READY,
    super::assistant_workspaces::setup::cma::READY,
    super::assistant_workspaces::setup::cma::planning::READY,
    super::assistant_workspaces::setup::reconnect::READY,
    super::guild::REQUESTER_READINESS,
    super::guild::PERSON_QUESTION_READINESS,
    super::guild::HOLDER_QUESTION_READINESS,
    super::guild::RECOVERY_READINESS,
    super::guild::OPEN_GOALS_READINESS,
    super::guild::MODES_READINESS,
    super::guild::ARGUMENTS_READINESS,
    super::guild::ANSWERS_READINESS,
    super::guild::ROUTING_RETRY_READINESS,
    super::guild::notices::READINESS,
    super::guild::GOALS_READINESS,
    super::guild::LIVE_READINESS,
    super::guild::ASSIGNMENT_READINESS,
    super::guild::ORG_STORAGE_READINESS,
    super::guild::ORG_EXECUTION_READINESS,
    super::guild::ORG_CONSENT_READINESS,
    TURN_HANDOFF,
    TEAM_HANDOFF,
    CHAT_HANDOFF,
    super::mcp_session_storage::READINESS,
    super::billing::transfers::READINESS,
    super::assistant_model_policy::FLAG,
    super::assistant_platform_model::own::FLAG,
    super::assistant_platform_model::READINESS,
    super::feature_flag_service::ASSISTANT_CHANNEL_GUEST_MEDIA_FLAG_KEY,
    super::feature_flag_service::GUEST_HANDOFF,
    super::platform_model_service::REGISTRY_READINESS,
    super::platform_model_service::EXECUTION_READINESS,
    super::platform_model_execution::images::READINESS,
    super::platform_model_execution::certification::READINESS,
    super::billing::model_resolution::READINESS,
    super::billing::model_resolution::REVIEW_READINESS,
    super::billing::model_tariffs::READINESS,
    "assistant:generated-artifacts",
    "assistant:org-agents",
    super::feature_flag_service::ORG_AGENT_ACCESS_FLAG_KEY,
    super::feature_flag_service::COMBINED_OFFER,
    super::ownership_transfer_service::takeover::READINESS,
    super::ownership_transfer_service::reconnect::READINESS,
    super::feature_flag_service::AUTOMATION_TRANSFER,
    super::feature_flag_service::SPECIALIST_TRANSFER,
    super::org_channel_service::FLAG,
    super::channel_guest_access::FLAG,
    super::org_channel_service::GUEST_GRANTS_READINESS,
    "assistant:shared-agents",
    super::collaboration_group_service::READINESS,
    super::shared_agent_transport::READINESS,
    "assistant:operation-scopes",
    "assistant:guest-operation-scopes",
    "assistant:machine-capabilities",
    "assistant:machine-contexts",
    "assistant:live-turn-gate",
    PLATFORM_POLICY,
    super::feature_flag_service::ORG_INSTRUCTION_FLAG_KEY,
    super::feature_flag_service::EXECUTION_PERMISSIONS_FLAG_KEY,
    "permissions:execution-dispatch-v1",
    "permissions:execution-authoring-v1",
    super::execution_permission_enrollment::READINESS,
    "permissions:execution-authoring-v2",
    super::execution_permission_dispatch::machine::READINESS,
    super::execution_permission_dispatch::proposals::v3::READINESS,
    super::supervisor_write::READINESS,
    super::execution_permission_channel::READINESS,
    super::feature_flag_service::HOSTED_CONNECT_INTENT_FLAG_KEY,
    "approval:required-web-v1",
    super::org_service_approvers::FLAG,
    // Older transport writers do not wait for relay sockets before remote setup.
    "channel:discord-gateway",
    super::nyxbot_gateway_source::READINESS,
    super::nyxbot_response_recovery::RELAY_READINESS,
    super::nyxbot_response_recovery::primary::READINESS,
    super::nyxbot_dispatch_identity::READINESS,
    super::telegram_media_notice::READINESS,
    super::channel_listening::READINESS,
    super::trigger_service::RECOVERY_CAPABILITY,
    super::channel_media_authority::READINESS,
    super::billing::usage_comparison::coverage::READINESS,
    super::billing::sandbox_usage::fleet::CAPABILITY,
    super::feature_flag_service::CRASH_REPORTS_FLAG_KEY,
];
pub const AUTOMATION_COMPLETION: &str = "automation:coordinator-completion-v2";
pub(crate) const MAX_AGE_SECS: i64 = 45;
const ACTIVATION_SETTLE_WINDOW: std::time::Duration =
    std::time::Duration::from_secs(2 * MAX_AGE_SECS as u64);

pub async fn ensure_indexes(db: &Database) -> AppResult<()> {
    db.collection::<SecurityReplica>(COLLECTION_NAME)
        .create_index(
            mongodb::IndexModel::builder()
                .keys(doc! {"observed_at": 1})
                .options(
                    mongodb::options::IndexOptions::builder()
                        .name("security_replica_observations".to_owned())
                        .expire_after(std::time::Duration::from_secs(7 * 24 * 3600))
                        .build(),
                )
                .build(),
        )
        .await?;
    db.collection::<SecurityCapabilityActivation>(ROLLOUTS)
        .create_index(
            mongodb::IndexModel::builder()
                .keys(doc! {"record_kind": 1, "capability": 1})
                .options(
                    mongodb::options::IndexOptions::builder()
                        .name("security_capability_activation_unique".to_owned())
                        .unique(true)
                        .partial_filter_expression(doc! {"record_kind": RECORD_KIND})
                        .build(),
                )
                .build(),
        )
        .await?;
    Ok(())
}

#[derive(Clone, Debug, Default)]
pub struct RolloutConfig {
    pub expected_replicas: Vec<String>,
    pub drained: bool,
}

impl RolloutConfig {
    pub fn parse(roster: &str, drained: bool) -> Result<Self, String> {
        let mut names = BTreeSet::new();
        if !roster.trim().is_empty() {
            for name in roster.split(',').map(str::trim) {
                if name.is_empty()
                    || name.len() > 128
                    || !name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                    || !names.insert(name.to_owned())
                {
                    return Err(
                        "SECURITY_ROLLOUT_REPLICAS must contain unique, nonempty instance names"
                            .into(),
                    );
                }
            }
        }
        if names.len() > 128 {
            return Err("Security rollout roster exceeds 128 replicas".into());
        }
        Ok(Self {
            expected_replicas: names.into_iter().collect(),
            drained,
        })
    }
}

#[cfg(test)]
pub async fn observe(
    db: &Database,
    identity: &ReplicaIdentity,
    config: &RolloutConfig,
    platform_policy_required: bool,
) -> AppResult<()> {
    observe_with_automation(
        db,
        &Runtime::new(identity.clone(), config.clone(), platform_policy_required),
        false,
    )
    .await
}

/// Optional writer capability: disabled replicas retain the main heartbeat payload.
pub async fn observe_with_automation(
    db: &Database,
    local: &Runtime,
    automation_enabled: bool,
) -> AppResult<()> {
    let mut capabilities = CAPABILITIES.to_vec();
    if automation_enabled {
        capabilities.push(AUTOMATION_COMPLETION);
    }
    if local.retirement_cohort.is_some() {
        capabilities.push(super::key_lifecycle::retirement::CAPABILITY);
    }
    let observed = observe_for(db, local, &capabilities).await;
    let mut snapshot = AdmissionReadiness::default();
    if observed.is_ok() {
        snapshot.valid_until = Some(Instant::now() + std::time::Duration::from_secs(15));
        for (ready, capability) in
            snapshot
                .handoffs
                .iter_mut()
                .zip([TURN_HANDOFF, TEAM_HANDOFF, CHAT_HANDOFF])
        {
            *ready = serving_report_for(db, local, capability)
                .await
                .is_ok_and(|report| report.serving_ready);
            if !*ready {
                break;
            }
        }
        snapshot.accepted_answers = report_for(
            db,
            local,
            super::nyxbot_response_recovery::primary::READINESS,
        )
        .await
        .is_ok_and(|report| report.serving_ready);
    }
    *local
        .admission_readiness
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = snapshot;
    observed
}

#[cfg(test)]
async fn observe_with_capabilities(
    db: &Database,
    identity: &ReplicaIdentity,
    config: &RolloutConfig,
    platform_policy_required: bool,
    capabilities: &[&str],
) -> AppResult<()> {
    observe_for(
        db,
        &Runtime::new(identity.clone(), config.clone(), platform_policy_required),
        capabilities,
    )
    .await
}

async fn observe_for(db: &Database, local: &Runtime, capabilities: &[&str]) -> AppResult<()> {
    let published = publish_observation(db, local, capabilities).await;
    if published.is_err() {
        local.reset_activation(None);
        return published;
    }
    if let Err(error) = record_activations_with_clock(db, local, capabilities, Instant::now).await {
        tracing::warn!(%error, "Security capability activation recording incomplete; next heartbeat will retry");
    }
    Ok(())
}

async fn publish_observation(
    db: &Database,
    local: &Runtime,
    capabilities: &[&str],
) -> AppResult<()> {
    let Runtime {
        identity,
        config,
        platform_policy_required,
        ..
    } = local;
    if *platform_policy_required {
        db.collection::<bson::Document>(ROLLOUTS)
            .update_one(
                doc! {"_id": PLATFORM_CUTOVER},
                doc! {"$setOnInsert": {"required": true, "created_at": bson::DateTime::now()}},
            )
            .upsert(true)
            .await?;
    }
    let row = SecurityReplica {
        id: identity.generation_id.clone(),
        instance_name: identity.instance_name.clone(),
        generation_id: identity.generation_id.clone(),
        protocol: 1,
        capabilities: capabilities.iter().map(|s| (*s).to_owned()).collect(),
        expected_replicas: config.expected_replicas.clone(),
        drained: config.drained,
        platform_policy_required: *platform_policy_required,
        observed_at: Utc::now(),
    };
    // Registration precedes serving. Preserve the database-time lower bound
    // on this generation's admission lifetime across every heartbeat. Old
    // generations without it remain unprovable for legacy usage recovery.
    let mut fields = bson::to_document(&row).map_err(|_| AppError::SecurityReadinessUnavailable)?;
    if let Some(cohort) = &local.retirement_cohort {
        fields.insert("retirement_cohort", cohort);
    }

    let mut set = bson::Document::new();
    for (key, value) in fields {
        if key != "_id" && key != "observed_at" {
            set.insert(key, doc! {"$literal": value});
        }
    }
    set.insert("observed_at", "$$NOW");
    set.insert("started_at", doc! {"$ifNull": ["$started_at", "$$NOW"]});
    db.collection::<SecurityReplica>(COLLECTION_NAME)
        .update_one(doc! {"_id": &row.id}, vec![doc! {"$set": set}])
        .upsert(true)
        .await?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct Readiness {
    /// Legacy clean-roster diagnostic and immediate-recording signal. Only raw
    /// Sandbox finance in a fleet that declares itself uses it as a gate.
    pub ready: bool,
    pub serving_ready: bool,
    pub serving_with_roster_warnings: bool,
    pub roster_warnings: Vec<String>,
    pub serving_blockers: Vec<String>,
    pub activated: bool,
    pub active_since: Option<DateTime<Utc>>,
    /// Replica-local advisory countdown; never used to authorize serving.
    pub activation_pending_seconds: Option<u64>,
    pub blockers: Vec<String>,
    pub expected_replicas: Vec<String>,
    pub live_generations: usize,
    pub platform_policy_required: bool,
    pub catalog_missing_policy: u64,
    pub catalog_explicit_empty_policy: u64,
    #[serde(skip)]
    declared: bool,
    #[serde(skip)]
    shared_name: bool,
}

/// Classify at construction, never by parsing the public diagnostic strings.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Blocker {
    MissingOrDuplicateReplica(String),
    UndeclaredReplica(String),
    InconsistentServingRoster,
    ServingRosterNotDeclared,
    ExecutingProcessNotObserved,
    OldReplicasNotDeclaredDrained,
    FutureObservation(String),
    UnsupportedReplica(String),
    PlatformPolicyConfigurationMismatch,
    ExecutingProcessPlatformPolicyDisabled,
    PlatformPolicyNotEnabled,
    CatalogMasterPolicyMissing,
    CapabilityNotActivated,
}
impl Blocker {
    fn roster_warning(&self) -> bool {
        match self {
            Self::MissingOrDuplicateReplica(_)
            | Self::UndeclaredReplica(_)
            | Self::InconsistentServingRoster
            | Self::ServingRosterNotDeclared
            | Self::OldReplicasNotDeclaredDrained => true,
            Self::ExecutingProcessNotObserved
            | Self::FutureObservation(_)
            | Self::UnsupportedReplica(_)
            | Self::PlatformPolicyConfigurationMismatch
            | Self::ExecutingProcessPlatformPolicyDisabled
            | Self::PlatformPolicyNotEnabled
            | Self::CatalogMasterPolicyMissing
            | Self::CapabilityNotActivated => false,
        }
    }
    fn code(&self) -> String {
        match self {
            Self::MissingOrDuplicateReplica(name) => {
                format!("missing_or_duplicate_replica:{name}")
            }
            Self::UndeclaredReplica(name) => format!("undeclared_replica:{name}"),
            Self::InconsistentServingRoster => "inconsistent_serving_roster".into(),
            Self::ServingRosterNotDeclared => "serving_roster_not_declared".into(),
            Self::ExecutingProcessNotObserved => "executing_process_not_observed".into(),
            Self::OldReplicasNotDeclaredDrained => "old_replicas_not_declared_drained".into(),
            Self::FutureObservation(name) => format!("future_observation:{name}"),
            Self::UnsupportedReplica(name) => format!("unsupported_replica:{name}"),
            Self::PlatformPolicyConfigurationMismatch => {
                "platform_policy_configuration_mismatch".into()
            }
            Self::ExecutingProcessPlatformPolicyDisabled => {
                "executing_process_platform_policy_disabled".into()
            }
            Self::PlatformPolicyNotEnabled => "platform_policy_not_enabled".into(),
            Self::CatalogMasterPolicyMissing => "catalog_master_policy_missing".into(),
            Self::CapabilityNotActivated => "capability_not_activated".into(),
        }
    }
}

impl Readiness {
    /// Money moves with recorded activation and support on every live server.
    /// A fleet that declares itself must also match its declaration in full.
    /// Any other fleet needs a separate name for each live server.
    pub(crate) fn raw_finance_ready(&self) -> bool {
        self.serving_ready
            && if self.declared {
                self.ready
            } else {
                !self.shared_name
            }
    }

    fn block(&mut self, blocker: Blocker) {
        let code = blocker.code();
        if blocker.roster_warning() {
            self.roster_warnings.push(code.clone());
        } else {
            self.serving_blockers.push(code.clone());
        }
        self.blockers.push(code);
        self.ready = false;
        self.serving_ready = false;
    }

    fn with_activation(mut self, active_since: Option<DateTime<Utc>>) -> Self {
        self.activated = active_since.is_some();
        self.active_since = active_since;
        self.serving_ready = self.activated && self.serving_blockers.is_empty();
        if !self.activated {
            self.serving_blockers
                .push(Blocker::CapabilityNotActivated.code());
        }
        self.serving_with_roster_warnings = self.serving_ready && !self.roster_warnings.is_empty();
        self.serving_blockers.sort();
        self.roster_warnings.sort();
        self
    }
}

/// One nonempty roster or drain assertion on any server declares the fleet.
fn declares_fleet<'a>(
    local: &Runtime,
    rows: impl IntoIterator<Item = &'a SecurityReplica>,
) -> bool {
    !local.config.expected_replicas.is_empty()
        || local.config.drained
        || rows
            .into_iter()
            .any(|row| !row.expected_replicas.is_empty() || row.drained)
}

fn assess(
    rows: &[SecurityReplica],
    local: &Runtime,
    capability: &str,
    cutover_required: bool,
    now: DateTime<Utc>,
) -> Readiness {
    let live: Vec<_> = rows
        .iter()
        .filter(|r| r.observed_at >= now - Duration::seconds(MAX_AGE_SECS))
        .collect();
    let expected: BTreeSet<_> = local.config.expected_replicas.iter().cloned().collect();
    let mut blockers = BTreeSet::new();
    if !live.iter().any(|row| {
        row.instance_name == local.identity.instance_name
            && row.generation_id == local.identity.generation_id
    }) {
        blockers.insert(Blocker::ExecutingProcessNotObserved);
    }
    if !local.config.drained {
        blockers.insert(Blocker::OldReplicasNotDeclaredDrained);
    }
    if expected.is_empty() {
        blockers.insert(Blocker::ServingRosterNotDeclared);
    }
    for name in &expected {
        if live.iter().filter(|r| &r.instance_name == name).count() != 1 {
            blockers.insert(Blocker::MissingOrDuplicateReplica(name.clone()));
        }
    }
    for row in &live {
        if row.observed_at > now + Duration::seconds(5) {
            blockers.insert(Blocker::FutureObservation(row.instance_name.clone()));
        }
        if !expected.contains(&row.instance_name) {
            blockers.insert(Blocker::UndeclaredReplica(row.instance_name.clone()));
        }
        if row
            .expected_replicas
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            != expected
        {
            blockers.insert(Blocker::InconsistentServingRoster);
        }
        if !row.drained {
            blockers.insert(Blocker::OldReplicasNotDeclaredDrained);
        }
        if row.protocol != 1 || !row.capabilities.iter().any(|c| c == capability) {
            blockers.insert(Blocker::UnsupportedReplica(row.instance_name.clone()));
        }
    }
    let declared = declares_fleet(local, live.iter().copied());
    let mut shared_name = false;
    if !declared && capability == super::billing::sandbox_usage::fleet::CAPABILITY {
        let mut names = BTreeSet::new();
        for row in &live {
            if !names.insert(&row.instance_name) {
                shared_name = true;
                blockers.insert(Blocker::MissingOrDuplicateReplica(
                    row.instance_name.clone(),
                ));
            }
        }
    }
    let platform_policy_required = cutover_required
        || local.platform_policy_required
        || live.iter().any(|r| r.platform_policy_required);
    if capability == PLATFORM_POLICY {
        if live
            .iter()
            .any(|r| r.platform_policy_required != platform_policy_required)
        {
            blockers.insert(Blocker::PlatformPolicyConfigurationMismatch);
        }
        if !local.platform_policy_required {
            blockers.insert(Blocker::ExecutingProcessPlatformPolicyDisabled);
        }
        if !platform_policy_required {
            blockers.insert(Blocker::PlatformPolicyNotEnabled);
        }
    }
    let mut report = Readiness {
        ready: true,
        serving_ready: true,
        serving_with_roster_warnings: false,
        roster_warnings: vec![],
        serving_blockers: vec![],
        activated: false,
        active_since: None,
        activation_pending_seconds: None,
        blockers: vec![],
        expected_replicas: expected.into_iter().collect(),
        live_generations: live.len(),
        platform_policy_required,
        catalog_missing_policy: 0,
        catalog_explicit_empty_policy: 0,
        declared,
        shared_name,
    };
    for blocker in blockers {
        report.block(blocker);
    }
    // Preserve the existing lexicographic public blocker order.
    report.blockers.sort();
    report.roster_warnings.sort();
    report.serving_blockers.sort();
    report
}

async fn rows(db: &Database) -> AppResult<Vec<SecurityReplica>> {
    read_rows(db, None).await
}

async fn read_rows(
    db: &Database,
    session: Option<&mut ClientSession>,
) -> AppResult<Vec<SecurityReplica>> {
    // Old observations remain diagnostic only; bounded reads fail closed if a
    // malicious/misconfigured fleet exceeds the supported maximum.
    let replicas = db.collection::<SecurityReplica>(COLLECTION_NAME);
    let query = replicas
        .find(doc! {"observed_at": {"$gte": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(MAX_AGE_SECS))}})
        .limit(257);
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
    if rows.len() > 256 {
        return Err(AppError::SecurityReadinessUnavailable);
    }
    Ok(rows)
}

#[cfg(test)]
tokio::task_local! { pub(crate) static TEST_REPORT_RUNTIME: Runtime; }

pub async fn report(db: &Database, capability: &str) -> AppResult<Readiness> {
    #[cfg(test)]
    if let Ok(local) = TEST_REPORT_RUNTIME.try_with(Runtime::clone) {
        return report_for(db, &local, capability).await;
    }
    report_for(db, runtime()?, capability).await
}

async fn platform_cutover_required(db: &Database) -> AppResult<bool> {
    Ok(db
        .collection::<bson::Document>(ROLLOUTS)
        .find_one(doc! {"_id": PLATFORM_CUTOVER})
        .await?
        .is_some())
}

/// The existing cutover read also fetches activation evidence. No extra
/// command or activation cache on the healthy request path.
async fn rollout_state(
    db: &Database,
    capabilities: &[&str],
) -> AppResult<(bool, BTreeMap<String, DateTime<Utc>>)> {
    read_rollout_state(db, capabilities, None).await
}

async fn read_rollout_state(
    db: &Database,
    capabilities: &[&str],
    session: Option<&mut ClientSession>,
) -> AppResult<(bool, BTreeMap<String, DateTime<Utc>>)> {
    let records = db.collection::<bson::Document>(ROLLOUTS);
    let query = records
        .find(doc! {"$or": [
            {"_id": PLATFORM_CUTOVER},
            {"record_kind": RECORD_KIND, "capability": {"$in": capabilities}},
        ]})
        // At most one row per capability, one cutover marker, and one sentinel
        // to detect duplicate activations even without the unique index.
        .limit((capabilities.len() + 2) as i64);
    let records: Vec<_> = match session {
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
    let mut cutover = false;
    let mut activations = BTreeMap::new();
    for record in records {
        if record.get_str("_id").ok() == Some(PLATFORM_CUTOVER) {
            cutover = true;
        } else {
            let activation: SecurityCapabilityActivation =
                bson::from_document(record).map_err(|_| AppError::SecurityReadinessUnavailable)?;
            if activations
                .insert(activation.capability, activation.active_since)
                .is_some()
            {
                return Err(AppError::SecurityReadinessUnavailable);
            }
        }
    }
    Ok((cutover, activations))
}

async fn report_for(db: &Database, local: &Runtime, capability: &str) -> AppResult<Readiness> {
    let evidence = FleetEvidence::read(db, &[capability], None).await?;
    evidence.report(db, local, capability).await
}

/// Restriction periods survive changes in live fleet membership.
pub(crate) async fn sandbox_finance_activated_in_session(
    db: &Database,
    session: &mut ClientSession,
) -> AppResult<bool> {
    Ok(sandbox_finance_active_since(db, Some(session))
        .await?
        .is_some())
}

pub(crate) async fn sandbox_finance_active_since(
    db: &Database,
    session: Option<&mut ClientSession>,
) -> AppResult<Option<DateTime<Utc>>> {
    let capability = super::billing::sandbox_usage::fleet::CAPABILITY;
    let (_, activations) = read_rollout_state(db, &[capability], session).await?;
    Ok(activations.get(capability).copied())
}

/// Use the wallet writer's snapshot for both live membership and activation.
pub(crate) async fn sandbox_finance_report_in_session(
    db: &Database,
    session: &mut ClientSession,
) -> AppResult<Readiness> {
    let capability = super::billing::sandbox_usage::fleet::CAPABILITY;
    let evidence = FleetEvidence::read(db, &[capability], Some(session)).await?;
    #[cfg(test)]
    if let Ok(local) = TEST_REPORT_RUNTIME.try_with(Runtime::clone) {
        return evidence.report(db, &local, capability).await;
    }
    evidence.report(db, runtime()?, capability).await
}

struct FleetEvidence {
    replicas: Vec<SecurityReplica>,
    cutover: bool,
    activations: BTreeMap<String, DateTime<Utc>>,
}

impl FleetEvidence {
    async fn read(
        db: &Database,
        capabilities: &[&str],
        mut session: Option<&mut ClientSession>,
    ) -> AppResult<Self> {
        let replicas = read_rows(db, session.as_deref_mut()).await?;
        let (cutover, activations) = read_rollout_state(db, capabilities, session).await?;
        Ok(Self {
            replicas,
            cutover,
            activations,
        })
    }

    async fn report(
        &self,
        db: &Database,
        local: &Runtime,
        capability: &str,
    ) -> AppResult<Readiness> {
        let mut report = assess(&self.replicas, local, capability, self.cutover, Utc::now());
        inventory(db, capability, &mut report).await?;
        let active = self.activations.get(capability).copied();
        if report.serving_blockers.is_empty() && active.is_none() {
            report.activation_pending_seconds = local.pending_seconds(capability, Instant::now());
        }
        Ok(report.with_activation(active))
    }

    async fn serving_report(
        &self,
        db: &Database,
        local: &Runtime,
        capability: &str,
    ) -> AppResult<Readiness> {
        let report = self.report(db, local, capability).await?;
        // An entirely undeclared fleet is a supported default.
        if declares_fleet(local, &self.replicas)
            && report.serving_with_roster_warnings
            && OBSERVATIONAL.try_with(|_| ()).is_err()
        {
            diagnostics::warn(db, capability, &report);
        }
        Ok(report)
    }
}

async fn inventory(db: &Database, capability: &str, report: &mut Readiness) -> AppResult<()> {
    if capability == PLATFORM_POLICY {
        // Include every active catalog row which can supply a master credential.
        // A conservative superset is intentional; never fetch credential bytes.
        let base = doc! {"is_active": true, "auth_method": {"$ne": "none"}, "$or": [{"platform_key": {"$ne": null}}, {"requires_user_credential": false}]};
        let collection =
            db.collection::<bson::Document>(crate::models::downstream_service::COLLECTION_NAME);
        let mut missing = base.clone();
        missing.insert("proxy_operation_policy", bson::Bson::Null);
        report.catalog_missing_policy = collection.count_documents(missing).await?;
        let mut empty = base;
        empty.insert("proxy_operation_policy.rules", doc! {"$size": 0});
        report.catalog_explicit_empty_policy = collection.count_documents(empty).await?;
        if report.catalog_missing_policy != 0 {
            report.block(Blocker::CatalogMasterPolicyMissing);
        }
    }
    Ok(())
}

#[cfg(test)]
async fn record_activations(
    db: &Database,
    local: &Runtime,
    capabilities: &[&str],
    now: Instant,
) -> AppResult<()> {
    record_activations_with_clock(db, local, capabilities, || now).await
}

async fn record_activations_with_clock(
    db: &Database,
    local: &Runtime,
    capabilities: &[&str],
    clock: impl Fn() -> Instant,
) -> AppResult<()> {
    let rows = match rows(db).await {
        Ok(rows) => rows,
        Err(error) => {
            local.reset_activation(None);
            return Err(error);
        }
    };
    let state = match rollout_state(db, capabilities).await {
        Ok(state) => Some(state),
        // Retry malformed/duplicate evidence per capability in this pass. Only
        // an incomplete individual assessment resets its window; resetting all
        // here would starve healthy capabilities while one record stays corrupt.
        Err(AppError::SecurityReadinessUnavailable) => None,
        Err(error) => {
            local.reset_activation(None);
            return Err(error);
        }
    };
    let mut failure = None;
    let mut inserted = Vec::new();
    let mut warnings = BTreeSet::new();
    let mut live_generations = 0;
    for &capability in capabilities {
        let isolated;
        let (cutover, active) = if let Some(state) = &state {
            state
        } else {
            match rollout_state(db, &[capability]).await {
                Ok(state) => {
                    isolated = state;
                    &isolated
                }
                Err(error) => {
                    local.reset_activation(Some(capability));
                    tracing::warn!(capability, %error, "Security capability activation evidence unavailable");
                    failure.get_or_insert(error);
                    continue;
                }
            }
        };
        if active.contains_key(capability) {
            local.reset_activation(Some(capability));
            continue;
        }
        let mut assessment = assess(&rows, local, capability, *cutover, Utc::now());
        if !assessment.serving_blockers.is_empty() {
            local.reset_activation(Some(capability));
            continue;
        }
        let result = async {
            inventory(db, capability, &mut assessment).await?;
            // Start/advance the debounce only after the complete assessment.
            // Database latency before observing support must not shorten it.
            if !assessment.serving_blockers.is_empty() {
                local.reset_activation(Some(capability));
            } else if assessment.ready || local.settled(capability, clock()) {
                if insert_activation(db, capability).await? {
                    inserted.push(capability.to_owned());
                    warnings.extend(assessment.roster_warnings);
                    live_generations = assessment.live_generations;
                }
                local.reset_activation(Some(capability));
            }
            Ok::<_, AppError>(())
        }
        .await;
        if let Err(error) = result {
            local.reset_activation(Some(capability));
            tracing::warn!(capability, %error, "Security capability activation recording failed");
            failure.get_or_insert(error);
        }
    }
    if !inserted.is_empty() {
        activation_audit(
            db,
            inserted,
            warnings.into_iter().collect(),
            live_generations,
            &local.config.expected_replicas,
        )
        .await;
    }
    failure.map_or(Ok(()), Err)
}

async fn activation_audit(
    db: &Database,
    mut capabilities: Vec<String>,
    roster_warnings: Vec<String>,
    live_generations: usize,
    expected_replicas: &[String],
) {
    capabilities.sort();
    let roster_clean = roster_warnings.is_empty();
    tracing::info!(
        ?capabilities,
        roster_clean,
        ?roster_warnings,
        live_generations,
        ?expected_replicas,
        "Security capabilities activated"
    );
    let work = super::audit_service::log_system_event(
        db.clone(),
        "security_capability_activated",
        Some(serde_json::json!({
            "capabilities": capabilities, "roster_clean": roster_clean, "roster_warnings": roster_warnings,
            "live_generations": live_generations, "expected_replicas": expected_replicas,
        })),
    );
    match tokio::time::timeout(std::time::Duration::from_secs(5), work).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::debug!(%error, "Security capability activation audit unavailable")
        }
        Err(_) => tracing::debug!("Security capability activation audit timed out"),
    }
}

/// First activation freezes the service set visible to Grants on existing Meta
/// bindings. Serialize it with legacy saves that could expand that set.
pub(crate) async fn fence_org_guest_grants_activation(
    db: &Database,
    session: &mut mongodb::ClientSession,
) -> AppResult<()> {
    db.collection::<bson::Document>(ROLLOUTS)
        .update_one(
            doc! {"_id":"nyxbot-org-guest-grants-activation-fence"},
            doc! {"$inc":{"revision":1_i64}},
        )
        .upsert(true)
        .session(session)
        .await?;
    Ok(())
}

/// A recorded activation is durable even while an incompatible replica returns.
/// Inspect the indexed marker under the same transaction as the legacy edit.
pub(crate) async fn org_guest_grants_activated_in_session(
    db: &Database,
    session: &mut mongodb::ClientSession,
) -> AppResult<bool> {
    Ok(db.collection::<bson::Document>(ROLLOUTS)
        .find_one(doc! {"record_kind":RECORD_KIND,"capability":super::org_channel_service::GUEST_GRANTS_READINESS})
        .projection(doc! {"_id":1})
        .session(session)
        .await?
        .is_some())
}

async fn insert_activation(db: &Database, capability: &str) -> AppResult<bool> {
    if capability == super::mcp_session_storage::READINESS {
        return super::transaction_service::run_db_only(db, &db, |tx, db| {
            Box::pin(async move {
                super::mcp_session_storage::fence_activation(db, tx).await?;
                publish_activation(db, super::mcp_session_storage::READINESS, Some(tx)).await
            })
        })
        .await;
    }
    if capability != super::org_channel_service::GUEST_GRANTS_READINESS {
        return publish_activation(db, capability, None).await;
    }
    super::transaction_service::run_db_only(db, &db, |session, db| {
        Box::pin(async move {
            fence_org_guest_grants_activation(db, session).await?;
            publish_activation(
                db,
                super::org_channel_service::GUEST_GRANTS_READINESS,
                Some(session),
            )
            .await
        })
    })
    .await
}

async fn publish_activation(
    db: &Database,
    capability: &str,
    session: Option<&mut mongodb::ClientSession>,
) -> AppResult<bool> {
    let record = SecurityCapabilityActivation {
        id: uuid::Uuid::new_v4().to_string(),
        record_kind: RECORD_KIND.into(),
        capability: capability.into(),
        active_since: Utc::now(),
    };
    // Equal unique-index predicates plus $setOnInsert make concurrent
    // heartbeats converge on one immutable first activation timestamp.
    let activations = db.collection::<SecurityCapabilityActivation>(ROLLOUTS);
    let update = activations
        .update_one(
            doc! {"record_kind": RECORD_KIND, "capability": capability},
            doc! {"$setOnInsert": bson::to_document(&record)
            .map_err(|_| AppError::SecurityReadinessUnavailable)?},
        )
        .upsert(true);
    let result = match session {
        Some(session) => update.session(session).await?,
        None => update.await?,
    };
    Ok(result.upserted_id.is_some())
}

tokio::task_local! { static OBSERVATIONAL: (); }

/// Read-only endpoints retain all readiness gates without publishing diagnostics.
pub(crate) async fn without_diagnostics<F: std::future::Future>(work: F) -> F::Output {
    OBSERVATIONAL.scope((), work).await
}

/// Serving decisions still read every live generation, including undeclared
/// and duplicate names. Only a recorded activation can tolerate roster churn.
pub async fn serving_report(db: &Database, capability: &str) -> AppResult<Readiness> {
    serving_report_for(db, runtime()?, capability).await
}

async fn serving_report_for(
    db: &Database,
    local: &Runtime,
    capability: &str,
) -> AppResult<Readiness> {
    let evidence = FleetEvidence::read(db, &[capability], None).await?;
    evidence.serving_report(db, local, capability).await
}

fn known_capability(capability: &str) -> bool {
    CAPABILITIES.contains(&capability)
        || matches!(
            capability,
            AUTOMATION_COMPLETION | super::key_lifecycle::retirement::CAPABILITY
        )
}

/// Execution requires a known capability; unknown contracts fail closed.
/// Flag enables have the deliberate asymmetry documented in require_flag_enable.
pub async fn require_serving(db: &Database, capability: &str) -> AppResult<()> {
    require_serving_all(db, &[capability]).await
}

/// A compatible reader can use the old behavior when only the optional
/// capability is missing. Both decisions use the same two fleet reads.
pub(crate) async fn require_with_optional(
    db: &Database,
    required: &str,
    optional: &str,
) -> AppResult<bool> {
    if !known_capability(required) || !known_capability(optional) {
        return Err(AppError::SecurityReadinessUnavailable);
    }
    let local = runtime()?;
    let evidence = FleetEvidence::read(db, &[required, optional], None).await?;
    if !evidence
        .serving_report(db, local, required)
        .await?
        .serving_ready
    {
        return Err(AppError::SecurityReadinessUnavailable);
    }
    Ok(evidence
        .serving_report(db, local, optional)
        .await?
        .serving_ready)
}

/// Share the two fleet reads only within one decision. Later checks must
/// observe replicas that joined since the previous decision.
pub(crate) async fn require_serving_all(db: &Database, capabilities: &[&str]) -> AppResult<()> {
    if capabilities.is_empty() || capabilities.iter().any(|key| !known_capability(key)) {
        return Err(AppError::SecurityReadinessUnavailable);
    }
    let local = runtime()?;
    let evidence = FleetEvidence::read(db, capabilities, None).await?;
    for capability in capabilities {
        if !evidence
            .serving_report(db, local, capability)
            .await?
            .serving_ready
        {
            return Err(AppError::SecurityReadinessUnavailable);
        }
    }
    Ok(())
}

/// Gated flag enables require recorded activation and live serving support.
/// Unknown flag keys are ungated and do no readiness I/O: flag writers accept
/// arbitrary ordinary flags, whereas unknown execution contracts must refuse.
pub async fn require_flag_enable(db: &Database, key: &str) -> AppResult<()> {
    use super::platform_model_service as models;
    let individual = [key];
    let model_capabilities = [
        models::REGISTRY_READINESS,
        models::EXECUTION_READINESS,
        models::BILLING_READINESS,
    ];
    let required = if key == super::assistant_platform_model::own::FLAG {
        return super::assistant_platform_model::own::require_ready(db).await;
    } else if key == super::feature_flag_service::ADMIN_TAKEOVER {
        &[
            super::ownership_transfer_service::takeover::READINESS,
            super::feature_flag_service::COMBINED_OFFER,
            super::ownership_transfer_service::reconnect::READINESS,
        ][..]
    } else if key == super::billing::offers::FLAG {
        &[super::billing::offers::READINESS][..]
    } else if key == super::billing::transfers::FLAG {
        &[super::billing::transfers::READINESS][..]
    } else if key == super::saved_login_service::receipt_create::FLAG {
        &[super::saved_login_service::receipt_create::READINESS][..]
    } else if key == models::FLAG {
        if model_capabilities
            .iter()
            .any(|capability| !CAPABILITIES.contains(capability))
        {
            return Err(AppError::SecurityReadinessUnavailable);
        }
        &model_capabilities[..]
    } else if key == super::feature_flag_service::MCP_PROGRAMS_FLAG_KEY {
        &[MCP_PROGRAMS][..]
    } else if key == super::feature_flag_service::TURN_HANDOFF_FLAG_KEY {
        &[TURN_HANDOFF][..]
    } else if key == super::feature_flag_service::WORKSPACE_ORG_AGENTS_FLAG_KEY {
        &[
            super::guild::ORG_STORAGE_READINESS,
            super::guild::ORG_EXECUTION_READINESS,
            super::guild::ORG_CONSENT_READINESS,
        ][..]
    } else if key == super::feature_flag_service::WORKSPACE_TEMPLATES_FLAG_KEY {
        &[
            super::assistant_workspaces::setup::templates::READY,
            super::assistant_workspaces::setup::templates::SHARE_READY,
        ][..]
    } else if key == super::feature_flag_service::WORKSPACE_SETUP_FLAG_KEY {
        &[super::assistant_workspaces::setup::READINESS][..]
    } else if key == super::feature_flag_service::WORKSPACE_REQUESTS_FLAG_KEY {
        &[super::assistant_workspaces::setup::requests::READY][..]
    } else if key == super::feature_flag_service::ASSISTANT_GUILD_FLAG_KEY {
        &[super::guild::READINESS][..]
    } else if known_capability(key) {
        &individual[..]
    } else {
        return Ok(());
    };
    for capability in required {
        require_serving(db, capability).await?;
    }
    Ok(())
}

/// A replica with the legacy env value must not bypass a sibling's enabled
/// policy during a mixed deployment. The cutover marker remains sticky.
pub async fn require_platform(db: &Database, local_required: bool) -> AppResult<()> {
    let rows = rows(db).await?;
    if local_required
        || platform_cutover_required(db).await?
        || rows.iter().any(|r| r.platform_policy_required)
    {
        require_serving(db, PLATFORM_POLICY).await?;
    }
    Ok(())
}

mod diagnostics;

#[cfg(test)]
pub(crate) async fn ready_test_replica(db: &Database) {
    drop(ready_test_replica_inner(db, false, None).await);
}

#[cfg(test)]
pub(crate) async fn ready_programs_test_replica(db: &Database) {
    db.collection::<SecurityReplica>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":"test-process"},
            doc! {"$addToSet":{"capabilities": MCP_PROGRAMS}},
        )
        .await
        .unwrap();
    insert_activation(db, MCP_PROGRAMS).await.unwrap();
}

#[cfg(test)]
pub(crate) async fn refresh_test_replica_heartbeat(db: &Database) {
    let result = db
        .collection::<SecurityReplica>(COLLECTION_NAME)
        .update_one(
            doc! {"_id": "test-process"},
            doc! {"$currentDate": {"observed_at": true}},
        )
        .await
        .expect("refresh the fixture replica heartbeat");
    assert_eq!(
        result.matched_count, 1,
        "fixture replica must be registered"
    );
}

#[cfg(test)]
pub(crate) async fn observe_test_admission_readiness(db: &Database) {
    observe_with_automation(db, runtime().unwrap(), false)
        .await
        .unwrap();
}

#[cfg(test)]
pub(crate) async fn observe_test_handoff_readiness(db: &Database, ready: bool) {
    ready_test_replica(db).await;
    stop_test_replica(db).await;
    if !ready {
        let legacy = overlapping_test_replica(db).await;
        remove_test_replica_capability(db, &legacy, TURN_HANDOFF).await;
    }
    observe_with_automation(db, runtime().unwrap(), false)
        .await
        .unwrap();
    assert_eq!(turn_restart_enrollment_ready(), ready);
}

#[cfg(test)]
pub(crate) async fn observe_v2_only_test_fleet(db: &Database) {
    let legacy = overlapping_test_replica(db).await;
    remove_test_replica_capability(db, &legacy, TEAM_HANDOFF).await;
    observe_with_automation(db, runtime().unwrap(), false)
        .await
        .unwrap();
    assert!(turn_restart_enrollment_ready());
    assert!(!team_restart_enrollment_ready());
    assert!(!chat_restart_enrollment_ready());
}

#[cfg(test)]
pub(crate) async fn observe_v3_only_test_fleet(db: &Database) {
    let legacy = overlapping_test_replica(db).await;
    remove_test_replica_capability(db, &legacy, CHAT_HANDOFF).await;
    observe_with_automation(db, runtime().unwrap(), false)
        .await
        .unwrap();
    assert!(team_restart_enrollment_ready());
    assert!(!chat_restart_enrollment_ready());
}

#[cfg(test)]
pub(crate) async fn ready_automation_test_replica(db: &Database) {
    drop(ready_test_replica_inner(db, true, None).await);
}

#[cfg(test)]
pub(crate) async fn observe_retirement_test_replica(db: &Database, cohort: String) {
    ready_test_replica(db).await;
    stop_test_replica(db).await;
    let mut local = runtime().unwrap().clone();
    local.retirement_cohort = Some(cohort);
    observe_with_automation(db, &local, false).await.unwrap();
}

#[cfg(test)]
pub(crate) async fn controlled_ready_test_replica(db: &Database) -> tokio::task::JoinHandle<()> {
    ready_test_replica_inner(db, false, None).await
}

#[cfg(test)]
pub(crate) async fn overlapping_test_replica(db: &Database) -> SecurityReplica {
    let replicas = db.collection::<SecurityReplica>(COLLECTION_NAME);
    let mut row = replicas
        .find_one(doc! {"_id":"test-process"})
        .await
        .unwrap()
        .unwrap();
    row.id = uuid::Uuid::new_v4().to_string();
    row.generation_id = row.id.clone();
    row.observed_at = Utc::now();
    replicas.insert_one(&row).await.unwrap();
    row
}

#[cfg(test)]
pub(crate) async fn remove_test_replica_capability(
    db: &Database,
    replica: &SecurityReplica,
    capability: &str,
) {
    db.collection::<SecurityReplica>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":&replica.id},
            doc! {"$pull":{"capabilities":capability}},
        )
        .await
        .unwrap();
}

#[cfg(test)]
struct TestHeartbeat {
    stop: tokio_util::sync::CancellationToken,
    finished: tokio::sync::watch::Receiver<()>,
}

#[cfg(test)]
static TEST_HEARTBEATS: OnceLock<std::sync::Mutex<BTreeMap<String, TestHeartbeat>>> =
    OnceLock::new();

/// Finish any in-flight publication before a fixture expires its observation.
#[cfg(test)]
pub(crate) async fn stop_test_replica(db: &Database) {
    let heartbeat = TEST_HEARTBEATS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .remove(db.name());
    if let Some(mut heartbeat) = heartbeat {
        heartbeat.stop.cancel();
        let _ = heartbeat.finished.changed().await;
    }
}

#[cfg(test)]
async fn ready_test_replica_inner(
    db: &Database,
    automation_enabled: bool,
    excluded: Option<&'static str>,
) -> tokio::task::JoinHandle<()> {
    stop_test_replica(db).await;
    let local = Runtime {
        retirement_cohort: None,
        admission_readiness: Default::default(),
        identity: ReplicaIdentity {
            instance_name: "test-backend".into(),
            generation_id: "test-process".into(),
            internal_base_url: "http://127.0.0.1:3002".into(),
        },
        config: RolloutConfig {
            expected_replicas: vec!["test-backend".into()],
            drained: true,
        },
        platform_policy_required: false,
        activation_progress: Default::default(),
    };
    RUNTIME.get_or_init(|| local.clone());
    let db = db.clone();
    let mut capabilities: Vec<_> = CAPABILITIES
        .iter()
        .copied()
        .filter(|c| Some(*c) != excluded)
        .collect();
    if automation_enabled {
        capabilities.push(AUTOMATION_COMPLETION);
    }
    ensure_indexes(&db).await.expect("test readiness indexes");
    let row = SecurityReplica {
        id: local.identity.generation_id.clone(),
        instance_name: local.identity.instance_name.clone(),
        generation_id: local.identity.generation_id.clone(),
        protocol: 1,
        capabilities: capabilities
            .iter()
            .map(|capability| (*capability).to_owned())
            .collect(),
        expected_replicas: local.config.expected_replicas.clone(),
        drained: true,
        platform_policy_required: false,
        observed_at: Utc::now(),
    };
    let replicas = db.collection::<SecurityReplica>(COLLECTION_NAME);
    replicas
        .replace_one(doc! {"_id": &row.id}, &row)
        .upsert(true)
        .await
        .expect("test replica observation");
    // Fixtures seed the same clean evidence in one command. Production recording
    // and its failure/recovery tests retain the individual activation upserts.
    let live = rows(&db).await.expect("test live replicas");
    let (cutover, active) = rollout_state(&db, &capabilities)
        .await
        .expect("test rollout state");
    let mut updates = Vec::new();
    for capability in capabilities {
        let mut assessment = assess(&live, &local, capability, cutover, Utc::now());
        if active.contains_key(capability) || !assessment.ready {
            continue;
        }
        inventory(&db, capability, &mut assessment)
            .await
            .expect("test readiness inventory");
        if !assessment.ready {
            continue;
        }
        let record = SecurityCapabilityActivation {
            id: uuid::Uuid::new_v4().to_string(),
            record_kind: RECORD_KIND.into(),
            capability: capability.into(),
            active_since: Utc::now(),
        };
        updates.push(
            mongodb::options::UpdateOneModel::builder()
                .namespace(mongodb::Namespace::new(db.name(), ROLLOUTS))
                .filter(doc! {"record_kind": RECORD_KIND, "capability": capability})
                .update(doc! {"$setOnInsert": bson::to_document(&record).unwrap()})
                .upsert(true)
                .build(),
        );
    }
    if !updates.is_empty() {
        db.client()
            .bulk_write(updates)
            .await
            .expect("test activation evidence");
    }
    let stop = tokio_util::sync::CancellationToken::new();
    let (finished, receiver) = tokio::sync::watch::channel(());
    TEST_HEARTBEATS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .insert(
            db.name().to_owned(),
            TestHeartbeat {
                stop: stop.clone(),
                finished: receiver,
            },
        );
    tokio::spawn(async move {
        let _finished = finished;
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => {},
            }
            renew_test_replica(&replicas, &row).await;
        }
    })
}

#[cfg(test)]
async fn renew_test_replica(
    replicas: &mongodb::Collection<SecurityReplica>,
    row: &SecurityReplica,
) {
    let mut defaults = bson::to_document(row).expect("serialize test replica");
    defaults.remove("observed_at");
    replicas
        .update_one(
            doc! {"_id": &row.id},
            doc! {"$currentDate": {"observed_at": true}, "$setOnInsert": defaults},
        )
        .upsert(true)
        .await
        .expect("test replica heartbeat");
}

#[cfg(test)]
#[path = "security_readiness_tests.rs"]
mod tests;

#[cfg(test)]
pub(crate) async fn legacy_org_guest_test_replica(db: &Database) -> tokio::task::JoinHandle<()> {
    ready_test_replica_inner(
        db,
        false,
        Some(super::org_channel_service::GUEST_GRANTS_READINESS),
    )
    .await
}

#[cfg(test)]
mod activation_tests;

#[cfg(test)]
mod flag_enable_tests;

#[cfg(test)]
mod convergence_tests;
