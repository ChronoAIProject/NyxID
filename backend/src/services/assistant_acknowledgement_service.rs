//! Human decisions bound to one conversation and one credential generation.
use chrono::{DateTime, Duration, Utc};
use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database,
    bson::{self, doc},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    errors::{AppError, AppResult},
    models::{
        api_key::{ApiKey, COLLECTION_NAME as KEYS},
        assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME as ACKS},
        assistant_agent::GuestAccess,
        assistant_agent_credential::COLLECTION_NAME as CREDENTIALS,
        assistant_conversation::{
            AgentRole, AssistantConversation, COLLECTION_NAME as CONVERSATIONS,
        },
        assistant_message::{AssistantMessage, COLLECTION_NAME as MESSAGES},
    },
    mw::auth::ASSISTANT_ACCOUNT_SCOPE,
    services::{api_key_mutation_service as mutations, audit_service, key_service},
};

/// The request-time authority snapshot for a per-conversation assistant key.
/// It is populated while the conversation is loaded during authentication and
/// never contains key material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssistantTurnFence {
    pub(crate) guild: Option<super::guild::Authority>,
    pub channel_adapter_origin: Option<crate::models::channel_adapter::TurnAuthority>,
    pub invocation_id: Option<String>,
    pub invocation_controlled: bool,
    pub platform_thread: bool,
    pub platform_origin: Option<crate::models::assistant_conversation::PlatformTurnOrigin>,
    pub conversation_id: String,
    pub turn_id: Option<String>,
    pub turn_live: bool,
    pub turn_stopped: bool,
}

impl AssistantTurnFence {
    pub fn require_live(&self) -> AppResult<()> {
        if self.turn_live && !self.turn_stopped {
            return Ok(());
        }
        Err(AppError::AssistantTurnRequired)
    }

    pub fn refusal_reason(&self) -> &'static str {
        if self.turn_id.is_none() {
            "idle"
        } else if self.turn_stopped {
            "stopped"
        } else {
            "expired"
        }
    }
}

/// Apply the rollout-controlled request fence and emit a bounded, sampled
/// metadata-only audit record for refusals. The fence itself is always
/// computed by authentication; this function only controls enforcement.
#[allow(clippy::too_many_arguments)]
pub async fn enforce_turn_gate(
    db: &Database,
    fence: &AssistantTurnFence,
    user_id: &str,
    api_key_id: Option<&str>,
    api_key_name: Option<&str>,
    ip_address: Option<&str>,
    user_agent: Option<&str>,
    route: &str,
) -> AppResult<()> {
    if let Some(guild) = &fence.guild {
        fence.require_live()?;
        let super::guild::Authority::Worker(guild) = guild else {
            // Only model callbacks (including the turn-bound model bridge) and
            // workspace tools. Model egress checks the same live receipt again.
            if !matches!(
                route,
                "proxy.uuid"
                    | "proxy.slug"
                    | "assistant.platform_model"
                    | "assistant.model_resolution"
                    | "assistant.service_execution"
                    | "assistant.service_egress"
                    | "assistant.service_failure"
                    | "execution_permission.drain"
                    | "execution_permission.egress"
            ) && !(route == "mcp.tools.call" && super::guild::requester::live(db).await?)
            {
                return Err(AppError::AssistantTurnRequired);
            }
            let row = super::assistant_nyxagent::get(db, user_id, &fence.conversation_id).await?;
            if !super::guild::requester::report_only(&row)
                || row.active_turn.as_ref().map(|t| &t.turn_id) != fence.turn_id.as_ref()
                || Some(row.credential_api_key_id.as_str()) != api_key_id
            {
                return Err(AppError::AssistantTurnRequired);
            }
            return Box::pin(super::guild::requester::check_turn(db, &row)).await;
        };
        return Box::pin(super::guild::worker::authorize(
            db,
            guild,
            user_id,
            &fence.conversation_id,
            fence
                .turn_id
                .as_deref()
                .ok_or(AppError::AssistantTurnRequired)?,
        ))
        .await;
    }
    if super::channel_guest_access::is_hosted_conversation(&fence.conversation_id) {
        fence.require_live()?;
        super::channel_guest_access::require_live_request(
            db,
            user_id,
            &fence.conversation_id,
            fence
                .turn_id
                .as_deref()
                .ok_or(AppError::AssistantTurnRequired)?,
            api_key_id.ok_or(AppError::AssistantTurnRequired)?,
        )
        .await?;
        return Ok(());
    }
    if let Some(origin) = &fence.channel_adapter_origin {
        fence.require_live()?;
        super::call_channels::session::fence_tool(
            db,
            user_id,
            &fence.conversation_id,
            fence
                .turn_id
                .as_deref()
                .ok_or(AppError::AssistantTurnRequired)?,
            origin,
        )
        .await?;
    }
    if let Some(id) = fence.invocation_id.as_deref() {
        fence.require_live()?;
        if db.collection::<bson::Document>(crate::models::assistant_invocation::COLLECTION_NAME)
            .find_one(doc! {"_id":id,"user_id":user_id,"cancel_requested":false,"terminal_status":null,"conversation_deleted":false})
            .projection(doc! {"_id":1}).await?.is_none()
        {
            return Err(AppError::AssistantTurnRequired);
        }
    }
    // Platform execution is mandatory independently of the ordinary rollout.
    // A later app turn on this thread remains usable without old consent.
    if fence.platform_thread || fence.platform_origin.is_some() {
        fence.require_live()?;
        if let Some(origin) = &fence.platform_origin {
            if !fence.platform_thread {
                return Err(AppError::AssistantTurnRequired);
            }
            let expected = super::platform_personal_turn_service::contract_origin(origin)?;
            let turn = super::platform_manager_contract::TurnRef {
                conversation_id: fence.conversation_id.clone(),
                turn_id: fence
                    .turn_id
                    .clone()
                    .ok_or(AppError::AssistantTurnRequired)?,
            };
            let key_id = api_key_id.ok_or(AppError::AssistantTurnRequired)?;
            let mut session = db.client().start_session().await?;
            let fence_db = db.clone();
            let fence_user = user_id.to_owned();
            let key_id = key_id.to_owned();
            session
                .start_transaction()
                .and_run2(async move |session| {
                    let result: AppResult<()> = async {
                        let outcome =
                            super::platform_personal_turn_service::fence_execution_in_session(
                                &fence_db,
                                session,
                                &super::platform_personal_binding_service::IdentityProducer,
                                &fence_user,
                                &key_id,
                                &turn,
                                &expected,
                            )
                            .await?;
                        if !matches!(
                            outcome,
                            super::platform_manager_contract::FenceOutcome::Authorized
                        ) {
                            return Err(AppError::AssistantTurnRequired);
                        }
                        Ok(())
                    }
                    .await;
                    mutations::transaction_result(result)
                })
                .await
                .map_err(mutations::map_transaction_error)?;
        }
    }
    if !fence.invocation_controlled
        && !crate::services::feature_flag_service::personal_flag_enabled(
            db,
            user_id,
            crate::services::feature_flag_service::ASSISTANT_LIVE_TURN_GATE_FLAG_KEY,
        )
        .await?
    {
        return Ok(());
    }
    if let Err(error) = fence.require_live() {
        let sample_id = format!("{user_id}:{}", fence.conversation_id);
        if crate::telemetry::should_sample_event("assistant_turn_gate_refused", &sample_id, 10) {
            let _ = audit_service::log_actor_event(
                db.clone(),
                &audit_service::AuditActor {
                    user_id: user_id.to_owned(),
                    ip_address: ip_address.map(str::to_owned),
                    user_agent: user_agent.map(str::to_owned),
                    api_key_id: api_key_id.map(str::to_owned),
                    api_key_name: api_key_name.map(str::to_owned),
                },
                "assistant_turn_gate_refused",
                Some(json!({
                    "route": route,
                    "conversation_id": fence.conversation_id,
                    "turn_id": fence.turn_id,
                    "reason": fence.refusal_reason(),
                    "sample_percent": 10,
                })),
            )
            .await;
        }
        return Err(error);
    }
    Ok(())
}

pub const PENDING_SECONDS: i64 = 15 * 60;
pub const ACTION_SECONDS: i64 = 10 * 60;
pub(crate) fn allowed_card_continuation() -> &'static str {
    static INSTRUCTION: std::sync::LazyLock<&str> = std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../shared/allowed-card-continuation.json"
        ))
        .expect("allowed-card continuation is a JSON string")
    });
    &INSTRUCTION
}

pub(crate) fn decision_narration(allowed: bool) -> String {
    let guidance = "Report only what you actually did and observed. An allowed card is permission, not execution. A denied card means that action was not sent; it does not cancel work already running in an external service.";
    if allowed {
        format!("{guidance} {}", allowed_card_continuation())
    } else {
        guidance.to_owned()
    }
}

const ACTION_STATE_GUIDANCE: &str = " This confirmation authorizes only the exact requested action. While pending, that action has not been sent. Denying it sends nothing to the external service, including no native approval refusal or task cancellation. Do not claim work completed or stopped without an observed result. End this turn while waiting; never retry a denied action unless the user explicitly asks again.";

/// How risky an assistant action is. The owner's access mode decides which
/// classes need a single-use action card; policy floors (webhook automations,
/// machine and saved-login confirmation) apply in Auto and Ask every time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerActionClass {
    Read,
    Change,
    Sensitive,
    Destructive,
}

impl From<OwnerActionClass> for crate::models::assistant_conversation::ActivityClass {
    fn from(class: OwnerActionClass) -> Self {
        match class {
            OwnerActionClass::Read => Self::Read,
            OwnerActionClass::Change
            | OwnerActionClass::Sensitive
            | OwnerActionClass::Destructive => Self::Change,
        }
    }
}

impl OwnerActionClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Change => "change",
            Self::Sensitive => "sensitive",
            Self::Destructive => "destructive",
        }
    }
}

/// Whether the owner's access mode asks before an action of `class`.
/// Full access never asks; Auto asks for sensitive and destructive actions;
/// Ask every time asks for every action except reads.
pub fn owner_confirmation_required(
    mode: crate::models::assistant_settings::AccessMode,
    class: OwnerActionClass,
) -> bool {
    use crate::models::assistant_settings::AccessMode;
    match mode {
        AccessMode::AskEveryTime => class != OwnerActionClass::Read,
        AccessMode::Nyxmode => matches!(
            class,
            OwnerActionClass::Sensitive | OwnerActionClass::Destructive
        ),
        AccessMode::Autopilot => false,
    }
}

/// The access mode that governs `chat`'s agent: its owner-set override, else
/// the acting person's mode. `chat.agent_id` is resolved by the server from
/// the thread's credential binding, never from tool input, so the agent is
/// read by its ID; this also resolves organization-owned agents, whose rows
/// belong to the organization rather than the acting person.
pub async fn effective_access_mode(
    db: &Database,
    chat: &ChatAuthority,
) -> AppResult<crate::models::assistant_settings::AccessMode> {
    if let Some(access) = chat.org_agent_access.as_ref().and_then(|a| a.workspace()) {
        Box::pin(access.payer.validate(db, &chat.user_id, &chat.user_id)).await?;
        return access
            .agent
            .access_mode_override
            .ok_or(AppError::AssistantTurnRequired);
    }
    if chat
        .org_agent_access
        .as_ref()
        .is_some_and(|a| a.shared().is_some())
    {
        return Ok(super::assistant_settings_service::get(db, &chat.user_id)
            .await?
            .access_mode);
    }
    effective_mode_for_agent(db, &chat.user_id, &chat.agent_id).await
}

pub(super) async fn effective_mode_for_agent(
    db: &Database,
    user: &str,
    agent: &str,
) -> AppResult<crate::models::assistant_settings::AccessMode> {
    let override_mode = if agent.is_empty() {
        None
    } else {
        db.collection::<crate::models::assistant_agent::AssistantAgent>(
            crate::models::assistant_agent::COLLECTION_NAME,
        )
        .find_one(doc! {"_id": agent})
        .await?
        .and_then(|agent| agent.access_mode_override)
    };
    match override_mode {
        Some(mode) => Ok(mode),
        None => Ok(super::assistant_settings_service::get(db, user)
            .await?
            .access_mode),
    }
}

pub(super) type AccessModeCache =
    std::collections::HashMap<(String, String), crate::models::assistant_settings::AccessMode>;

pub(super) async fn cached_full_access(
    db: &Database,
    modes: &mut AccessModeCache,
    user: &str,
    agent: &str,
) -> AppResult<bool> {
    let identity = (user.to_owned(), agent.to_owned());
    let mode = match modes.get(&identity) {
        Some(mode) => *mode,
        None => {
            let mode = effective_mode_for_agent(db, user, agent).await?;
            modes.insert(identity, mode);
            mode
        }
    };
    Ok(mode == crate::models::assistant_settings::AccessMode::Autopilot)
}

/// Legacy archive cards retain the same mandatory owner floor as newly typed cards.
pub fn mandatory_confirmation(
    row: &AssistantAcknowledgement,
) -> Option<crate::models::assistant_acknowledgement::MandatoryConfirmation> {
    use crate::models::assistant_acknowledgement::MandatoryConfirmation;
    if row.kind != "action" {
        return None;
    }
    row.confirmation
        .as_ref()
        .and_then(|confirmation| confirmation.mandatory.clone())
        .or_else(|| {
            (row.tool_name.as_deref() == Some(super::zoho_lark_transfer::chat::TOOL))
                .then_some(MandatoryConfirmation::ZohoLarkArchive)
        })
}

/// Retire owner asks on policy writes and once at startup. Walk only pending
/// owner-action rows, in bounded batches, and resolve each governing mode once.
/// Retirement is expiry; the action has not run and has no success receipt yet.
pub async fn retire_full_access_confirmations(
    db: &Database,
    user: Option<&str>,
    agent: Option<&str>,
) -> AppResult<()> {
    let sweep_time = bson::DateTime::now();
    let ordinary = doc! {
        "kind": "action", "decider": "user", "status": "pending",
        "machine_context": bson::Bson::Null,
        // An outstanding server continuation still needs an explicit outcome.
        "continuation_receipt_id": bson::Bson::Null,
        "confirmation.reason": {"$nin":["org_connection","delegation"]},
        "tool_name": {"$ne": super::zoho_lark_transfer::chat::TOOL},
        "confirmation.mandatory": bson::Bson::Null,
    };
    let mut filter = ordinary.clone();
    filter.insert("created_at", doc! {"$lte": sweep_time});
    if let Some(user) = user {
        filter.insert("user_id", user);
    }
    if let Some(agent) = agent {
        // Legacy asks without a requester ID are resolved from their one thread.
        filter.insert(
            "requester_agent_id",
            doc! {"$in": [agent, bson::Bson::Null]},
        );
    }
    let collection = db.collection::<AssistantAcknowledgement>(ACKS);
    let mut modes = AccessModeCache::new();
    loop {
        let pending: Vec<_> = collection
            .find(filter.clone())
            .sort(doc! {"_id": 1})
            .limit(100)
            .await?
            .try_collect()
            .await?;
        let Some(last) = pending.last() else { break };
        filter.insert("_id", doc! {"$gt": &last.id});
        let mut ids = Vec::new();
        for ask in pending {
            let requester = match ask.requester_agent_id {
                Some(id) => id,
                None => {
                    let thread = db
                        .collection::<AssistantConversation>(CONVERSATIONS)
                        .find_one(doc! {"_id": &ask.conversation_id, "user_id": &ask.user_id})
                        .await?;
                    let Some(thread) = thread else { continue };
                    thread.agent_id.unwrap_or_default()
                }
            };
            if agent.is_some_and(|target| target != requester) {
                continue;
            }
            if cached_full_access(db, &mut modes, &ask.user_id, &requester).await? {
                ids.push(ask.id);
            }
        }
        if !ids.is_empty() {
            let mut update_filter = ordinary.clone();
            update_filter.insert("_id", doc! {"$in": ids.clone()});
            collection
                .update_many(
                    update_filter,
                    doc! {"$set": {"status": "expired", "expires_at": sweep_time}},
                )
                .await?;
            // Source first; a crash here leaves rows the list and summary
            // reconcile lazily from the card's state.
            super::assistant_notification_service::resolve_cards(
                db,
                super::assistant_notification_service::CardScope::Ids(&ids),
                "superseded",
                None,
            )
            .await?;
        }
    }
    // Proxy approvals can exist without an acknowledgement; their owning service
    // resolves the actual chat credential and applies its normal expiry lifecycle.
    super::approval_service::retire_full_access_chat_requests(
        db, user, agent, &mut modes, sweep_time,
    )
    .await?;
    Ok(())
}

/// The closed risk class of a native (`nyxid__`), meta (`nyx__`) or machine
/// tool, or `None` for a name outside those inventories. Service operations
/// are classified from their catalog/HTTP effects by [`service_action_class`].
pub fn known_action_class(tool: &str, args: &Value) -> Option<OwnerActionClass> {
    use OwnerActionClass::*;
    if let Some(operation) = crate::services::machine_tools::operation(tool) {
        // Work on a machine the owner granted is the agent's ordinary job;
        // each machine's own confirmation setting (`machine_confirm`) is the
        // owner's policy for its riskier changes. Ask every time still asks
        // for every change. Webhook policy keeps its destructive contract in
        // the machine adapter.
        return Some(
            if crate::services::machine_service::changing(operation, args) {
                Change
            } else {
                Read
            },
        );
    }
    if let Some(name) = tool.strip_prefix("nyx__") {
        return Some(match name {
            "search_tools"
            | "discover_services"
            | "list_connected_services"
            | "diagnose_invocation"
            | "wait_for_connection"
            | "ssh_list_services"
            | "oracle_pools"
            | "oracle_result"
            | "oracle_session"
            | "attachment_read"
            | "machine_list"
            | "saved_logins" => Read,
            "connect_service" | "oracle_ask" | "oracle_attach" | "oracle_extract" => Change,
            // A wrapped service call is classified from the operation it reaches.
            "call_tool" => Read,
            "ssh_exec" => Destructive,
            _ => return None,
        });
    }
    let name = tool.strip_prefix("nyxid__")?;
    if let Some(class) = super::assistant_everyday::class(name) {
        return Some(class);
    }
    if matches!(name, "read_tool_result" | "skillset_read") {
        return Some(Read);
    }
    use super::{assistant_account_tools as account, assistant_team_tools as team};
    if matches!(name, "cma_save_attachment" | "deny_cma_access_request") {
        return Some(Change);
    }
    if account::TOOL_NAMES.contains(&name) {
        return Some(if account::read_only(name) {
            Read
        } else if account::destructive(name) {
            Destructive
        } else if name == "set_service_enabled" {
            Change
        } else {
            // Agent keys, credential bindings, channel bots, routes and
            // approval policy carry authority.
            Sensitive
        });
    }
    if matches!(
        tool,
        super::assistant_workspaces::setup::ADD_COMPUTER
            | super::assistant_workspaces::setup::ROLE
            | super::assistant_workspaces::setup::SETTINGS
    ) {
        return Some(Change);
    }
    if tool == super::assistant_workspaces::setup::ACTION {
        return Some(if args["operation"] == "archive" {
            Destructive
        } else {
            Change
        });
    }
    if tool == super::assistant_workspaces::setup::LEAVE {
        return Some(Destructive);
    }
    if !team::TOOL_NAMES.contains(&name)
        && !team::AGENT_TOOL_NAMES.contains(&name)
        && !super::guild::requester::goals::TOOLS.contains(&name)
    {
        return None;
    }
    if super::trigger_schedule::reminder::requested(name, args) {
        return Some(Change);
    }
    let grants = |fields: &[&str]| {
        fields.iter().any(|field| match &args[*field] {
            Value::Array(items) => !items.is_empty(),
            Value::Bool(value) => *value,
            Value::Null => false,
            _ => true,
        })
    };
    if name == "settings_link" && !team::webhook_prefill(args) {
        return Some(Read);
    }
    Some(if team::read_only(name) {
        Read
    } else if team::destructive(name)
        || (name == "manage_collaboration_group"
            && matches!(
                args["change"]["action"].as_str(),
                Some("delete" | "leave" | "remove")
            ))
        || (name == "update_group"
            && (args["leave"].as_bool() == Some(true)
                || args.get("participant_user_ids").is_some()))
    {
        Destructive
    } else if matches!(
        name,
        "manage_collaboration_group"
            | "set_agent_sharing"
            | "grant_subagent"
            | "set_guest_access"
            | "set_agent_operations"
            | "set_agent_skills"
            | "connect_channel_bot"
            | "retry_channel_gateway"
            | "link_channel_bot"
            | "update_channel_access"
            | "update_channel_chat"
            | "create_schedule"
            | "update_schedule"
            | "machine_pair"
    ) || (name == "spawn_subagent"
        && grants(&["services", "account_read", "machines", "logins", "model"]))
        || (name == "update_subagent" && grants(&["model"]))
        || (name == "decide_permission" && args["decision"].as_str() == Some("allow"))
    {
        // Each widens what an agent, chat or automation may do.
        Sensitive
    } else {
        Change
    })
}

/// The risk class of a named tool; unknown names are treated as changes.
pub fn classify_owner_action(tool: &str, args: &Value) -> OwnerActionClass {
    known_action_class(tool, args).unwrap_or(OwnerActionClass::Change)
}

/// A service operation's risk class from its effects: reads, ordinary
/// changes, or destructive operations (DELETE, catalog-destructive, or any
/// call with a method override, whose real effect is unknown).
pub fn service_action_class(read_only: bool, destructive: bool) -> OwnerActionClass {
    if destructive {
        OwnerActionClass::Destructive
    } else if read_only {
        OwnerActionClass::Read
    } else {
        OwnerActionClass::Change
    }
}

/// Why an action needs the owner's card. A single card satisfies every
/// reason at once, and is consumed exactly once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfirmationNeed {
    pub org_instruction: OrgInstructionRequirement,
    pub class: OwnerActionClass,
    /// The owner's access mode asks for this class.
    pub mode: Option<crate::models::assistant_settings::AccessMode>,
    /// The webhook automation's confirmation policy asks.
    pub webhook: bool,
    /// Another policy floor (machine or saved-login confirmation) asks.
    pub policy: bool,
    /// Sharing an owner's services or agent access is always an owner decision,
    /// including Full access. This floor is narrower than general policy floors.
    pub delegation: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OrgInstructionRequirement {
    #[default]
    None,
    Required,
}

/// Effects of one action as seen by the webhook confirmation policy, which
/// predates access modes and keeps its own contract.
#[derive(Clone, Copy, Debug)]
pub struct ActionFacts {
    pub class: OwnerActionClass,
    pub read_only: bool,
    pub destructive: bool,
    pub delegation: bool,
}

impl ActionFacts {
    pub fn of(class: OwnerActionClass) -> Self {
        Self {
            class,
            read_only: class == OwnerActionClass::Read,
            destructive: class == OwnerActionClass::Destructive,
            delegation: false,
        }
    }

    pub fn delegation(class: OwnerActionClass) -> Self {
        Self {
            delegation: true,
            ..Self::of(class)
        }
    }
}

/// Decide whether an action needs a card: the webhook floor, a caller policy
/// floor, or the governing access mode. Guests never confirm cards and are
/// refused by their own gates, so only floors apply to their turns. Reads
/// are never asked by the access mode and cost no settings lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoAllowed {
    pub class: OwnerActionClass,
    pub mode: crate::models::assistant_settings::AccessMode,
    pub reason: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    Proceed,
    AutoAllowed(AutoAllowed),
    Ask(ConfirmationNeed),
}

impl Gate {
    pub fn ask(self) -> Option<ConfirmationNeed> {
        match self {
            Self::Ask(need) => Some(need),
            _ => None,
        }
    }
    pub fn auto_allowed(self) -> Option<AutoAllowed> {
        match self {
            Self::AutoAllowed(auto) => Some(auto),
            _ => None,
        }
    }
}

pub async fn confirmation_needed(
    db: &Database,
    chat: &ChatAuthority,
    facts: ActionFacts,
    policy_floor: bool,
) -> AppResult<Gate> {
    confirmation_needed_with_org(
        db,
        chat,
        facts,
        policy_floor,
        OrgInstructionRequirement::None,
    )
    .await
}

pub async fn confirmation_needed_with_org(
    db: &Database,
    chat: &ChatAuthority,
    facts: ActionFacts,
    policy_floor: bool,
    org_instruction: OrgInstructionRequirement,
) -> AppResult<Gate> {
    confirmation_gate(db, chat, facts, policy_floor, org_instruction, false, false).await
}

/// Preserve a Full access receipt for an ordinary change without making
/// Auto ask, or reading the governing mode a second time.
pub(super) async fn confirmation_for_recorded_change(
    db: &Database,
    chat: &ChatAuthority,
) -> AppResult<Gate> {
    confirmation_gate(
        db,
        chat,
        ActionFacts::of(OwnerActionClass::Change),
        false,
        OrgInstructionRequirement::None,
        true,
        false,
    )
    .await
}

/// Only the already prepared workspace operation can use normal mode on a
/// workspace return. External services and all other actions stay closed.
pub(crate) async fn workspace_confirmation(
    db: &Database,
    chat: &ChatAuthority,
    facts: ActionFacts,
    tool: &str,
) -> AppResult<Gate> {
    if !super::guild::requester::goals::native(tool) || !super::guild::requester::live(db).await? {
        return Err(AppError::ApprovalUnsupported);
    }
    confirmation_gate(
        db,
        chat,
        facts,
        false,
        OrgInstructionRequirement::None,
        false,
        true,
    )
    .await
}

async fn confirmation_gate(
    db: &Database,
    chat: &ChatAuthority,
    facts: ActionFacts,
    policy_floor: bool,
    org_instruction: OrgInstructionRequirement,
    receipt_for_change: bool,
    workspace: bool,
) -> AppResult<Gate> {
    let webhook = webhook_confirmation_required(chat, facts.read_only, facts.destructive);
    if chat.workspace_report()
        && !workspace
        && (!facts.read_only
            || webhook
            || policy_floor
            || facts.delegation
            || org_instruction == OrgInstructionRequirement::Required)
    {
        return Err(AppError::ApprovalUnsupported);
    }
    let effective = if chat.guest
        || (facts.class == OwnerActionClass::Read
            && !webhook
            && !policy_floor
            && !facts.delegation
            && org_instruction == OrgInstructionRequirement::None)
    {
        None
    } else {
        Some(effective_access_mode(db, chat).await?)
    };
    // A mode change cannot convert the exact paused action into an
    // unguarded write. Redeem the original decision through its usual gate.
    if chat.guild.is_some() && super::guild::worker::authorization::needs_card() {
        return Ok(Gate::Ask(ConfirmationNeed {
            org_instruction,
            class: facts.class,
            mode: effective,
            webhook,
            policy: policy_floor,
            delegation: facts.delegation,
        }));
    }
    if effective == Some(crate::models::assistant_settings::AccessMode::Autopilot) {
        if facts.delegation || org_instruction == OrgInstructionRequirement::Required {
            return Ok(Gate::Ask(ConfirmationNeed {
                org_instruction,
                class: facts.class,
                mode: effective,
                webhook,
                policy: policy_floor,
                delegation: facts.delegation,
            }));
        }
        let reason = if webhook {
            "webhook"
        } else if policy_floor {
            "policy"
        } else {
            "access_mode"
        };
        if webhook
            || policy_floor
            || receipt_for_change
            || matches!(
                facts.class,
                OwnerActionClass::Sensitive | OwnerActionClass::Destructive
            )
        {
            return Ok(Gate::AutoAllowed(AutoAllowed {
                class: facts.class,
                mode: effective.unwrap(),
                reason,
            }));
        }
        return Ok(Gate::Proceed);
    }
    let mode = effective.filter(|mode| owner_confirmation_required(*mode, facts.class));
    if webhook
        || policy_floor
        || mode.is_some()
        || org_instruction == OrgInstructionRequirement::Required
    {
        return Ok(Gate::Ask(ConfirmationNeed {
            org_instruction,
            class: facts.class,
            mode,
            webhook,
            policy: policy_floor,
            delegation: facts.delegation,
        }));
    }
    Ok(Gate::Proceed)
}

/// Best-effort transcript receipt after a successful action. This record never
/// grants execution authority and must never be consumed as an owner card.
pub async fn record_auto_allowed(
    db: &Database,
    chat: &ChatAuthority,
    tool: &str,
    args: &Value,
    auto: &AutoAllowed,
    summary: &str,
) {
    record_auto_allowed_with_link(db, chat, tool, args, auto, summary, None).await;
}

#[allow(clippy::too_many_arguments)]
pub async fn record_auto_allowed_with_link(
    db: &Database,
    chat: &ChatAuthority,
    tool: &str,
    args: &Value,
    auto: &AutoAllowed,
    summary: &str,
    link: Option<&str>,
) {
    let activity = super::machine_activity_service::activity_id();
    record_auto_allowed_for_activity(db, chat, tool, args, auto, summary, link, activity).await;
}

/// As [`record_auto_allowed_with_link`], for receipts written after the tool
/// call's scope has ended (a streamed response's clean EOF): the caller
/// captures the activity while the call is still running.
#[allow(clippy::too_many_arguments)]
pub async fn record_auto_allowed_for_activity(
    db: &Database,
    chat: &ChatAuthority,
    tool: &str,
    args: &Value,
    auto: &AutoAllowed,
    summary: &str,
    link: Option<&str>,
    activity_id: Option<String>,
) {
    record_auto_allowed_from_origin(
        db,
        chat,
        tool,
        args,
        auto,
        summary,
        link,
        activity_id,
        None,
        None,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_auto_allowed_with_origin(
    db: &Database,
    chat: &ChatAuthority,
    tool: &str,
    args: &Value,
    auto: &AutoAllowed,
    summary: &str,
    link: Option<&str>,
    origin: Option<&RequestOrigin>,
) {
    record_auto_allowed_from_origin(
        db,
        chat,
        tool,
        args,
        auto,
        summary,
        link,
        super::machine_activity_service::activity_id(),
        origin,
        None,
    )
    .await;
}

pub(crate) async fn record_workspace_action(
    db: &Database,
    chat: &ChatAuthority,
    tool: &str,
    args: &Value,
    auto: &AutoAllowed,
    summary: &str,
    label: crate::models::assistant_message::WorkspaceAgentLabel,
) {
    record_auto_allowed_from_origin(
        db,
        chat,
        tool,
        args,
        auto,
        summary,
        None,
        super::machine_activity_service::activity_id(),
        None,
        Some(Box::new(label)),
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn record_auto_allowed_from_origin(
    db: &Database,
    chat: &ChatAuthority,
    tool: &str,
    args: &Value,
    auto: &AutoAllowed,
    summary: &str,
    link: Option<&str>,
    activity_id: Option<String>,
    origin: Option<&RequestOrigin>,
    workspace_label: Option<Box<crate::models::assistant_message::WorkspaceAgentLabel>>,
) {
    if chat.guest {
        return;
    }
    let now = Utc::now();
    let row = AssistantAcknowledgement {
        meta_contexts: origin
            .map(|source| source.meta_contexts.clone())
            .unwrap_or_default(),
        eligibility_revision: 0,
        target_eligibility_revisions: Default::default(),
        org_maintenance_targets: Default::default(),
        org_maintain_revision: 0,
        activity_execution: None,
        automation_work: chat.automation_work.clone(),
        execution_task: super::execution_permission_dispatch::tasks::child(chat),
        connect_own: None,
        activity_id,
        invocation_id: origin.and_then(|source| source.invocation_id.clone()),
        id: Uuid::new_v4().to_string(),
        conversation_id: chat.conversation_id.clone(),
        user_id: chat.user_id.clone(),
        api_key_id: chat.api_key_id.clone(),
        requester_agent_id: Some(chat.agent_id.clone()),
        kind: "action".into(),
        status: "allowed".into(),
        decider: "user".into(),
        decided_by: Some("access_mode".into()),
        confirmation: Some(
            crate::models::assistant_acknowledgement::ActionConfirmation {
                presentation: Some(Box::new(super::assistant_card_text::identifiers(
                    tool, args,
                ))),
                mandatory: None,
                key_request: super::assistant_key_request::card(tool, args),
                workspace_label,
                workspace_message: None,
                workspace_request: None,
                image_publication: None,
                risk: auto.class.as_str().into(),
                access_mode: Some(auto.mode),
                reason: auto.reason.into(),
            },
        ),
        summary: summary.into(),
        link: link.map(str::to_owned),
        tool_name: Some(tool.into()),
        arguments_digest: Some(arguments_digest(args)),
        created_at: now,
        decided_at: Some(now),
        expires_at: now,
        authored_skill: None,
        automation_update: None,
        service_id: None,
        service_slug: None,
        service_name: None,
        platform: false,
        operation_selection: None,
        operation_contract_digest: None,
        requested_skill_id: None,
        skill_selection: None,
        requested_turn_id: origin
            .map(|source| source.requested_turn_id.clone())
            .unwrap_or_else(|| chat.turn_id.clone()),
        creation_turn_id: origin
            .map(|source| source.creation_turn_id.clone())
            .unwrap_or_else(|| chat.turn_id.clone()),
        voice_request_id: origin.and_then(|source| source.voice_request_id.clone()),
        continuation_receipt_id: None,
        workspace_origin: None,
        trigger_run_id: origin.and_then(|source| source.trigger_run_id.clone()),
        request_excerpt: None,
        reason: None,
        machine_context: None,
        routing: origin.and_then(|source| source.routing.clone()),
    };
    if source::insert_receipt_with_origin(db, chat, &row, origin)
        .await
        .is_err()
    {
        tracing::warn!(conversation_id = %chat.conversation_id, tool, code = "receipt_insert_failed", "Automatic action receipt write failed");
        return;
    }
    audit_service::log_async(
        db.clone(),
        Some(chat.user_id.clone()),
        "assistant_action_auto_allowed".into(),
        Some(
            json!({"conversation_id": chat.conversation_id, "agent_id": chat.agent_id,
            "tool": tool, "risk": auto.class.as_str(), "access_mode": auto.mode, "reason": auto.reason}),
        ),
        None,
        None,
        Some(chat.api_key_id.clone()),
        None,
    );
}

/// Require the owner's single-use card for an action that needs one.
/// Retrying with an approved `acknowledgement_id` consumes it (once) and
/// returns `None`; otherwise the refusal to return to the model.
pub async fn confirm_action(
    db: &Database,
    chat: &ChatAuthority,
    tool: &str,
    args: &Value,
    need: &ConfirmationNeed,
    summary: &str,
) -> AppResult<Option<Value>> {
    confirm_action_inner(
        db,
        chat,
        tool,
        args,
        need,
        summary,
        InvalidCard::Refuse,
        None,
        None,
        None,
    )
    .await
}

pub(crate) async fn confirm_presented(
    db: &Database,
    chat: &ChatAuthority,
    tool: &str,
    args: &Value,
    need: &ConfirmationNeed,
    summary: &str,
    presentation: &crate::models::assistant_acknowledgement::CardPresentation,
) -> AppResult<Option<Value>> {
    confirm_action_inner(
        db,
        chat,
        tool,
        args,
        need,
        summary,
        InvalidCard::Refuse,
        Some(presentation),
        None,
        None,
    )
    .await
}

pub async fn confirm_action_for_automation_update(
    db: &Database,
    chat: &ChatAuthority,
    tool: &str,
    args: &Value,
    need: &ConfirmationNeed,
    summary: &str,
    review: crate::models::assistant_acknowledgement::AutomationUpdateReview,
) -> AppResult<Option<Value>> {
    confirm_action_inner(
        db,
        chat,
        tool,
        args,
        need,
        summary,
        InvalidCard::Refuse,
        None,
        Some(review),
        None,
    )
    .await
}

/// What a call presenting an unusable card id gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidCard {
    /// `acknowledgement_invalid`: the agent must ask before a new card.
    Refuse,
    /// A fresh card for these exact arguments (machine confirmation's
    /// contract outside webhook automations).
    Reissue,
}

#[cfg(test)]
pub async fn confirm_action_with(
    db: &Database,
    chat: &ChatAuthority,
    tool: &str,
    args: &Value,
    need: &ConfirmationNeed,
    summary: &str,
    on_invalid: InvalidCard,
) -> AppResult<Option<Value>> {
    confirm_action_inner(
        db, chat, tool, args, need, summary, on_invalid, None, None, None,
    )
    .await
}

pub(crate) async fn confirm_machine(
    db: &Database,
    chat: &ChatAuthority,
    tool: &str,
    args: &Value,
    need: &ConfirmationNeed,
    card: &crate::models::assistant_acknowledgement::CardPresentation,
    on_invalid: InvalidCard,
) -> AppResult<Option<Value>> {
    let summary = super::assistant_card_text::summary(card);
    confirm_action_inner(
        db,
        chat,
        tool,
        args,
        need,
        &summary,
        on_invalid,
        Some(card),
        None,
        None,
    )
    .await
}

pub(crate) async fn confirm_workspace_action(
    db: &Database,
    chat: &ChatAuthority,
    tool: &str,
    args: &Value,
    need: &ConfirmationNeed,
    summary: &str,
    label: crate::models::assistant_message::WorkspaceAgentLabel,
) -> AppResult<Option<Value>> {
    confirm_action_inner(
        db,
        chat,
        tool,
        args,
        need,
        summary,
        InvalidCard::Refuse,
        None,
        None,
        Some(Box::new(label)),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn confirm_action_inner(
    db: &Database,
    chat: &ChatAuthority,
    tool: &str,
    args: &Value,
    need: &ConfirmationNeed,
    summary: &str,
    on_invalid: InvalidCard,
    presentation: Option<&crate::models::assistant_acknowledgement::CardPresentation>,
    automation_update: Option<crate::models::assistant_acknowledgement::AutomationUpdateReview>,
    mut workspace_label: Option<Box<crate::models::assistant_message::WorkspaceAgentLabel>>,
) -> AppResult<Option<Value>> {
    super::assistant_everyday::checks::require_interactive()?;
    if chat.workspace_report()
        && !(super::guild::requester::goals::native(tool)
            && super::guild::requester::live(db).await?)
    {
        return Err(AppError::ApprovalUnsupported);
    }
    let message = tool == "nyxid__guild_send_message";
    let mut approval = chat.approval_options();
    if chat.workspace_report() && !chat.execution_voice_task {
        // Only the live native workspace operations checked above can ask
        // for a private review on a return.
        approval.allow_request = true;
    }
    if let Some(id) = args["acknowledgement_id"].as_str() {
        if let Some(expected) = automation_update.as_ref()
            && let Some(card) = db
                .collection::<AssistantAcknowledgement>(ACKS)
                .find_one(doc! {
                    "_id": id,
                    "user_id": &chat.user_id,
                    "conversation_id": &chat.conversation_id,
                    "api_key_id": &chat.api_key_id,
                    "kind": "action",
                    "tool_name": tool,
                    "arguments_digest": arguments_digest(args),
                    "invocation_id": &chat.invocation_id,
                    "status": "allowed",
                    "decided_by": {"$ne": "access_mode"},
                    "expires_at": {"$gt": bson::DateTime::now()},
                })
                .await?
            && let Some(bound) = card.automation_update.as_ref()
            && (bound.trigger_id != expected.trigger_id
                || bound.base_state_digest != expected.base_state_digest
                || bound.proposed_agent_id != expected.proposed_agent_id)
        {
            db.collection::<bson::Document>(ACKS)
                .update_one(
                    doc! {
                        "_id": &card.id,
                        "user_id": &chat.user_id,
                        "status": "allowed",
                    },
                    doc! {"$set": {"status": "expired", "expiry_reason": "stale"}},
                )
                .await?;
            super::assistant_activity_decision::bind(
                db,
                chat,
                "acknowledgement",
                &card.id,
                false,
                None,
            )
            .await?;
            return Ok(Some(stale_automation_refusal(&card)));
        }
        if BEFORE_FUNDING.try_with(|_| ()).is_ok() {
            let allowed=db.collection::<bson::Document>(ACKS)
                .find_one(doc!{"_id":id,"user_id":&chat.user_id,"conversation_id":&chat.conversation_id,
                    "api_key_id":&chat.api_key_id,"kind":"action","tool_name":tool,
                    "arguments_digest":arguments_digest(args),"invocation_id":&chat.invocation_id,
                    "status":"allowed","decided_by":"user","expires_at":{"$gt":bson::DateTime::now()}})
                .projection(doc!{"_id":1}).await?.is_some();
            if !allowed {
                return Err(AppError::AssistantTurnRequired);
            }
            BEFORE_FUNDING
                .with(|cell| {
                    cell.set(FundedAction {
                        tool: tool.into(),
                        args: args.clone(),
                        id: id.into(),
                    })
                })
                .map_err(|_| AppError::AssistantTurnRequired)?;
            return Ok(None);
        }
        if consume_action(db, chat, id, tool, args).await? {
            return Ok(None);
        }
        if let Err(error) = approval.require_request_support() {
            return Ok(Some(json!(error.response_body())));
        }
        if on_invalid == InvalidCard::Refuse {
            // Only explain this caller's exact card. A foreign or mismatched
            // id must not disclose another conversation or operation.
            if let Some(card) = db
                .collection::<AssistantAcknowledgement>(ACKS)
                .find_one(doc! {"_id":id,"user_id":&chat.user_id,
                "conversation_id":&chat.conversation_id,"api_key_id":&chat.api_key_id,
                "kind":"action","tool_name":tool,"arguments_digest":arguments_digest(args),
                    "invocation_id":&chat.invocation_id,"decided_by":{"$ne":"access_mode"}})
                .await?
            {
                super::assistant_activity_decision::bind(
                    db,
                    chat,
                    "acknowledgement",
                    &card.id,
                    false,
                    None,
                )
                .await?;
                if presentation_status(&card) != "pending" {
                    let mut value = refusal(&card);
                    // Preserve the existing execution refusal; code/status explain
                    // why the supplied one-use authority cannot be consumed.
                    value["error"] = json!("acknowledgement_invalid");
                    return Ok(Some(value));
                }
            }
            return Ok(Some(json!({
                "error": "acknowledgement_invalid", "code":"acknowledgement_invalid", "kind": "action",
                "status":"unavailable", "message":"No usable confirmation exists for this exact call.",
                "instructions": "This call has no consumable approval. The card may still be \
                    pending, or it may be missing, expired, used, or not match this call. \
                    This error alone does not establish which case applies; do not claim \
                    the card expired. If the current context shows a pending card, ask the \
                    user to decide that existing card. A plain-text request to continue \
                    does not approve it. Otherwise ask before requesting a new action card. \
                    No external action was sent by this attempt.",
            })));
        }
    }
    if let Err(error) = approval.require_request_support() {
        return Ok(Some(json!(error.response_body())));
    }
    let mut card_text = presentation
        .cloned()
        .unwrap_or_else(|| super::assistant_card_text::identifiers(tool, args));
    if let Some(review) = &automation_update {
        super::assistant_card_text::add_id(&mut card_text, &review.trigger_id);
        card_text.lines.push(super::assistant_card_text::line(
            "Change automation {{name}}",
            super::assistant_card_text::label(&review.current.label),
            "",
        ));
    }
    let summary = if need.webhook {
        if let Some(label) = &mut workspace_label {
            let offset = "Webhook automation requests: ".len() as u32;
            label.start += offset;
            label.end += offset;
        }
        format!("Webhook automation requests: {summary}. Review this action before allowing it.")
    } else {
        summary.to_owned()
    };
    let (card, _) = request_tracked_with_origin(
        db,
        chat,
        Request {
            kind: "action",
            service: None,
            tool: Some(tool),
            arguments: Some(args),
            summary: &summary,
            platform: false,
        },
        None,
        Some(
            crate::models::assistant_acknowledgement::ActionConfirmation {
                presentation: Some(Box::new(card_text)),
                mandatory: if tool=="nyxid.service_execution" && args["cma_creation"].is_string() {
                    Some(crate::models::assistant_acknowledgement::MandatoryConfirmation::CmaCreation)
                }else{(tool == super::zoho_lark_transfer::chat::TOOL)
                    .then_some(crate::models::assistant_acknowledgement::MandatoryConfirmation::ZohoLarkArchive)},
                key_request: super::assistant_key_request::card(tool, args),
                workspace_label,
                workspace_request: super::guild::requester::goals::request_review(tool, args)?,
                workspace_message: if message {
                    Some(crate::models::assistant_acknowledgement::WorkspaceMessageReview {
                        text: args["text"].as_str().ok_or(AppError::AssistantTurnRequired)?.to_owned(),
                    })
                } else { None },
                image_publication: if tool == "nyxid.service_execution" {
                    args["operation"]["image_publication_review"]
                        .as_object()
                        .map(|_| {
                            serde_json::from_value(
                                args["operation"]["image_publication_review"].clone(),
                            )
                            .map_err(|_| AppError::BadRequest("Invalid publication review".into()))
                        })
                        .transpose()?
                } else {
                    None
                },
                risk: need.class.as_str().into(),
                access_mode: need.mode,
                reason: if need.org_instruction == OrgInstructionRequirement::Required {
                    "org_connection"
                } else if need.delegation {
                    "delegation"
                } else if need.webhook {
                    "webhook"
                } else if need.mode.is_some() {
                    "access_mode"
                } else {
                    "policy"
                }
                .into(),
            },
        ),
        automation_update,
        None,
        approval,
    )
    .await?;
    Ok(Some(refusal(&card)))
}

pub async fn expire_stale_automation_update_card(
    db: &Database,
    chat: &ChatAuthority,
    id: &str,
    tool: &str,
    args: &Value,
) -> AppResult<Option<Value>> {
    let Some(card) = db
        .collection::<AssistantAcknowledgement>(ACKS)
        .find_one(doc! {
            "_id": id,
            "user_id": &chat.user_id,
            "conversation_id": &chat.conversation_id,
            "api_key_id": &chat.api_key_id,
            "kind": "action",
            "tool_name": tool,
            "arguments_digest": arguments_digest(args),
            "invocation_id": &chat.invocation_id,
            "status": "allowed",
            "decided_by": {"$ne": "access_mode"},
            "expires_at": {"$gt": bson::DateTime::now()},
        })
        .await?
    else {
        return Ok(None);
    };
    let Some(review) = card.automation_update.as_ref() else {
        return Ok(None);
    };
    if automation_update_live_matches(db, None, &chat.user_id, review).await? {
        return Ok(None);
    }
    db.collection::<bson::Document>(ACKS)
        .update_one(
            doc! {
                "_id": &card.id,
                "user_id": &chat.user_id,
                "status": "allowed",
            },
            doc! {"$set": {"status": "expired", "expiry_reason": "stale"}},
        )
        .await?;
    super::assistant_activity_decision::bind(db, chat, "acknowledgement", &card.id, false, None)
        .await?;
    Ok(Some(stale_automation_refusal(&card)))
}

fn stale_automation_refusal(row: &AssistantAcknowledgement) -> Value {
    let review_path = super::assistant_links::AssistantPage::ReviewCard {
        conversation: &row.conversation_id,
        card: &row.id,
    }
    .path();
    json!({
        "error": "acknowledgement_stale",
        "code": "acknowledgement_stale",
        "status": "stale",
        "kind": row.kind,
        "acknowledgement_id": row.id,
        "conversation_id": row.conversation_id,
        "review_path": review_path,
        "summary": row.summary,
        "decider": row.decider,
        "message": "This automation changed after the confirmation was requested; this approval no longer applies.",
        "instructions": "The automation changed after the owner reviewed this confirmation, so the previous approval was not used and no update was applied. Read the current automation with nyxid__list_schedules and request a new confirmation if the change is still needed."
    })
}

#[cfg(test)]
mod access_mode_tests {
    use super::*;
    use crate::models::assistant_settings::AccessMode::*;

    #[test]
    fn mode_class_matrix() {
        use OwnerActionClass::*;
        for (mode, class, expected) in [
            (Autopilot, Read, false),
            (Autopilot, Change, false),
            (Autopilot, Sensitive, false),
            (Autopilot, Destructive, false),
            (Nyxmode, Read, false),
            (Nyxmode, Change, false),
            (Nyxmode, Sensitive, true),
            (Nyxmode, Destructive, true),
            (AskEveryTime, Read, false),
            (AskEveryTime, Change, true),
            (AskEveryTime, Sensitive, true),
            (AskEveryTime, Destructive, true),
        ] {
            assert_eq!(
                owner_confirmation_required(mode, class),
                expected,
                "{mode:?} {class:?}"
            );
        }
    }

    #[test]
    fn classifier_covers_tool_families() {
        use OwnerActionClass::*;
        let none = json!({});
        for (tool, args, class) in [
            ("nyx__machine_exec", json!({"command": "ls"}), Change),
            ("nyx__machine_read_file", json!({"path": "a"}), Read),
            ("nyx__machine_fill_login", json!({"login": "l"}), Change),
            ("nyx__ssh_exec", none.clone(), Destructive),
            ("nyx__oracle_ask", none.clone(), Change),
            ("nyx__connect_service", none.clone(), Change),
            ("nyx__search_tools", none.clone(), Read),
            ("nyx__diagnose_invocation", none.clone(), Read),
            ("nyxid__delete_agent_key", none.clone(), Destructive),
            ("nyxid__set_service_enabled", none.clone(), Change),
            ("nyxid__set_approval_mode", none.clone(), Sensitive),
            ("nyxid__list_agent_keys", none.clone(), Read),
            ("nyxid__grant_subagent", none.clone(), Sensitive),
            ("nyxid__spawn_subagent", json!({"name": "a"}), Change),
            (
                "nyxid__spawn_subagent",
                json!({"model":"nyxagent/chat"}),
                Sensitive,
            ),
            (
                "nyxid__spawn_subagent",
                json!({"services": ["github"]}),
                Sensitive,
            ),
            ("nyxid__update_subagent", json!({"persona": "calm"}), Change),
            (
                "nyxid__update_subagent",
                json!({"model": "nyxagent/fast"}),
                Sensitive,
            ),
            ("nyxid__update_group", json!({"name": "x"}), Change),
            ("nyxid__update_group", json!({"leave": true}), Destructive),
            (
                "nyxid__manage_collaboration_group",
                json!({"change":{"action":"delete"}}),
                Destructive,
            ),
            (
                "nyxid__manage_collaboration_group",
                json!({"change":{"action":"remove"}}),
                Destructive,
            ),
            (
                "nyxid__manage_collaboration_group",
                json!({"change":{"action":"invite"}}),
                Sensitive,
            ),
            ("nyxid__delete_schedule", none.clone(), Destructive),
            ("nyxid__message_subagent", none.clone(), Change),
            (
                "nyxid__settings_link",
                json!({"area":"agent_details"}),
                Read,
            ),
            ("nyxid__settings_link", json!({"area":"automations"}), Read),
            (
                "nyxid__settings_link",
                json!({"area":"triggers","instruction":"test"}),
                Change,
            ),
            ("nyxid__machine_setup_link", none.clone(), Change),
            ("nyxid__channel_bot_setup_link", none.clone(), Change),
            ("nyxid__list_schedules", none.clone(), Read),
        ] {
            assert_eq!(
                known_action_class(tool, &args),
                Some(class),
                "{tool} {args}"
            );
        }
        assert_eq!(known_action_class("github__list_repos", &none), None);
        assert_eq!(known_action_class("nyxid__not_a_tool", &none), None);
    }

    #[test]
    fn every_registered_tool_has_an_explicit_class() {
        let none = json!({});
        let native = crate::services::assistant_account_tools::TOOL_NAMES
            .iter()
            .chain(crate::services::assistant_everyday::NAMES)
            .chain(crate::services::assistant_team_tools::TOOL_NAMES)
            .chain(crate::services::assistant_team_tools::AGENT_TOOL_NAMES)
            .map(|name| format!("nyxid__{name}"));
        let meta = crate::services::mcp_service::generate_tool_definitions(&[], None)
            .into_iter()
            .map(|tool| tool.name)
            .chain(
                crate::services::machine_tools::definitions()
                    .into_iter()
                    .map(|tool| tool.name),
            );
        for name in native.chain(meta) {
            assert!(
                known_action_class(&name, &none).is_some(),
                "unclassified tool: {name}"
            );
        }
        assert_eq!(
            known_action_class("nyxid__skillset_read", &none),
            Some(OwnerActionClass::Read)
        );
        assert!(crate::services::assistant_team_tools::is_agent_tool(
            "skillset_read"
        ));
        for name in [
            crate::services::assistant_group_task::RECEIPT_TOOL,
            crate::services::assistant_group_task::proposal::TOOL,
        ] {
            assert!(crate::services::assistant_team_tools::is_agent_tool(name));
            // Their dedicated gates deliberately exclude them from this classifier.
            assert_eq!(known_action_class(&format!("nyxid__{name}"), &none), None);
        }
    }

    #[test]
    fn service_effects_map_to_classes() {
        assert_eq!(service_action_class(true, false), OwnerActionClass::Read);
        assert_eq!(service_action_class(false, false), OwnerActionClass::Change);
        assert_eq!(
            service_action_class(true, true),
            OwnerActionClass::Destructive
        );
    }

    #[test]
    fn webhook_policy_floor_remains_independent_of_owner_mode() {
        let mut chat = ChatAuthority {
            guild: None,
            key_version: 0,
            turn_usage: None,
            voice_parent_conversation_id: None,
            channel_guest: None,
            platform_model_context: None,
            automation_work: None,
            execution_group_id: None,
            execution_unsupported: false,
            execution_voice_task: false,
            execution_task: None,
            execution_permission: None,
            business_system_success: false,
            collaboration_thread: false,
            channel_adapter_origin: None,
            invocation_controlled: false,
            invocation_id: None,
            platform_thread: false,
            platform_origin: None,
            org_agent_access: None,
            turn_id: None,
            turn_stopped: false,
            turn_live: true,
            machine_node_ids: vec![],
            saved_login_ids: vec![],
            conversation_id: "c".into(),
            user_id: "u".into(),
            api_key_id: "k".into(),
            role: AgentRole::Orchestrator,
            agent_id: "a".into(),
            agent_name: "NyxBot".into(),
            guest: false,
            confirmation_policy: Some(crate::models::trigger_schedule::ConfirmationPolicy::Changes),
            report_to: None,
            with_nyxbot: false,
        };
        assert!(webhook_confirmation_required(&chat, false, false));
        chat.confirmation_policy =
            Some(crate::models::trigger_schedule::ConfirmationPolicy::Destructive);
        assert!(!webhook_confirmation_required(&chat, false, false));
        assert!(webhook_confirmation_required(&chat, false, true));
    }
}

#[derive(Clone)]
pub struct ChatAuthority {
    pub(crate) guild: Option<super::guild::Authority>,
    pub(crate) turn_usage: Option<Box<crate::models::usage_meter::TurnUsageIdentity>>,
    pub(crate) key_version: i64,
    pub(crate) voice_parent_conversation_id: Option<String>,
    pub channel_guest: Option<crate::models::channel_guest_access::GuestTurn>,
    pub(crate) platform_model_context: Option<String>,
    pub(crate) automation_work: Option<crate::models::trigger_run::AutomationWork>,
    pub(crate) execution_group_id: Option<String>,
    pub(crate) execution_unsupported: bool,
    pub(crate) execution_voice_task: bool,
    pub(crate) execution_task: Option<crate::models::execution_permission::TaskAdmission>,
    pub(crate) execution_permission:
        Option<std::sync::Arc<super::execution_permission_dispatch::RequestContext>>,
    pub business_system_success: bool,
    /// Explicitly bound collaboration thread; never a private memory/account lane.
    pub collaboration_thread: bool,
    pub channel_adapter_origin: Option<crate::models::channel_adapter::TurnAuthority>,
    pub invocation_controlled: bool,
    pub invocation_id: Option<String>,
    pub platform_thread: bool,
    pub platform_origin: Option<crate::models::assistant_conversation::PlatformTurnOrigin>,
    pub org_agent_access: Option<std::sync::Arc<super::org_agent_service::RequestAccess>>,
    pub turn_id: Option<String>,
    pub turn_stopped: bool,
    pub turn_live: bool,
    pub machine_node_ids: Vec<String>,
    pub saved_login_ids: Vec<String>,
    pub conversation_id: String,
    pub user_id: String,
    pub api_key_id: String,
    pub role: AgentRole,
    /// The agent this thread belongs to (NyxBot or a specialist).
    pub agent_id: String,
    pub agent_name: String,
    /// The thread's newest turn acts for a channel chat guest (not the
    /// owner): service calls only as far as the owner lets guests use each
    /// service (`AssistantAgent::guest_access`); see `guest_refusal`.
    pub guest: bool,
    pub confirmation_policy: Option<crate::models::trigger_schedule::ConfirmationPolicy>,
    /// The NyxBot thread that assigned the live turn's work, copied from the
    /// live, unstopped `ActiveTurn` snapshot (issue #1883). `None` for the
    /// owner's direct chats, channel and group turns, continuations and
    /// every turn without a live snapshot.
    pub report_to: Option<String>,
    /// The live turn runs in a personal group chat the owner's NyxBot is a
    /// member of (snapshot taken at admission).
    pub with_nyxbot: bool,
}
impl ChatAuthority {
    pub(crate) fn workspace_report(&self) -> bool {
        matches!(self.guild, Some(super::guild::Authority::Report))
    }

    pub(crate) fn report_model_route(&self, method: &http::Method, path: &str) -> bool {
        self.platform_model_context.is_some()
            && matches!(
                (method, path),
                (&http::Method::GET, "assistant-model-context")
                    | (&http::Method::POST, "chat/completions")
            )
    }

    pub(crate) fn is_org_channel_guest(&self) -> bool {
        self.guest
            && self
                .org_agent_access
                .as_ref()
                .and_then(|access| access.channel())
                .is_some_and(|channel| channel.execution().guest)
    }

    /// The adapter chooses interaction capability once; approval writers use
    /// the same transport-independent options as every other caller.
    pub(crate) fn approval_options(&self) -> super::approval_service::ApprovalOptions {
        super::approval_service::ApprovalOptions {
            allow_request: !self.execution_voice_task && !self.workspace_report(),
        }
    }

    /// NyxBot threads run with Full access; specialists only with their grants.
    pub fn is_orchestrator(&self) -> bool {
        self.role == AgentRole::Orchestrator
    }

    /// Only NyxBot-involved work (a specialist's live, unstopped turn that
    /// NyxBot assigned or that runs in a group NyxBot is in) may raise
    /// NyxBot-routed requests, notices or reports.
    pub fn involved(&self) -> bool {
        self.role == AgentRole::Subagent
            && !self.guest
            && self.turn_live
            && !self.turn_stopped
            && (self.report_to.is_some() || self.with_nyxbot)
    }

    /// Only the owner's NyxBot may widen access or create an access request.
    /// Keeping this predicate here makes every acknowledgement-producing path
    /// share the same authority decision.
    pub fn access_request_allowed(&self) -> bool {
        self.is_orchestrator() && !self.guest
    }

    /// Compatibility policy used by owner-controlled settings. Strict mode
    /// denies specialist requests; routed mode permits the existing
    /// orchestrator-card path while never granting specialist authority.
    pub fn access_request_allowed_with_mode(
        &self,
        mode: crate::models::assistant_settings::SpecialistAccessRequests,
    ) -> bool {
        self.access_request_allowed()
            || (matches!(
                mode,
                crate::models::assistant_settings::SpecialistAccessRequests::RoutedToNyxbot
            ) && !self.guest)
    }

    pub fn turn_fence(&self) -> AssistantTurnFence {
        AssistantTurnFence {
            guild: self.guild.clone(),
            channel_adapter_origin: self.channel_adapter_origin.clone(),
            invocation_id: self.invocation_id.clone(),
            invocation_controlled: self.invocation_controlled,
            platform_thread: self.platform_thread,
            platform_origin: self.platform_origin.clone(),
            conversation_id: self.conversation_id.clone(),
            turn_id: self.turn_id.clone(),
            turn_live: self.turn_live,
            turn_stopped: self.turn_stopped,
        }
    }

    pub async fn ensure_live_turn(
        &self,
        db: &Database,
        ip_address: Option<&str>,
        user_agent: Option<&str>,
        route: &str,
    ) -> AppResult<()> {
        enforce_turn_gate(
            db,
            &self.turn_fence(),
            &self.user_id,
            Some(&self.api_key_id),
            None,
            ip_address,
            user_agent,
            route,
        )
        .await
    }
}
impl std::fmt::Debug for ChatAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChatAuthority { [REDACTED] }")
    }
}

/// What NyxBot is told when a guest turn calls a tool: NyxBot holds all of
/// the owner's services, so it uses none for other people.
pub fn orchestrator_guest_refusal() -> Value {
    json!({"error": "owner_only", "instructions": "You are answering someone other than the \
        owner, so you use no tools here: answer from the conversation. If people in this chat \
        should use certain services, the owner can give the chat a specialist with just those \
        services (ask NyxBot in NyxID)."})
}

/// What a guest turn (someone other than the owner) is told when it asks
/// for something only the owner can ask for.
pub fn guest_refusal() -> Value {
    json!({"error": "owner_only", "instructions": "You are answering someone other than the \
        owner. Only the owner can ask for account actions, new connections, more access, \
        anything that needs their approval, or more than the owner lets guests do with a \
        service. Help with your services otherwise, and say that only the bot's owner can \
        ask for that."})
}

pub fn access_request_denied() -> Value {
    json!({
        "error": "access_request_denied",
        "instructions": "Only NyxBot can request or grant access. Report the need to NyxBot in your reply."
    })
}

/// Record a metadata-only denial (and, for NyxBot-involved work, a NyxBot
/// notice). Callers use this before returning the stable refusal so denied
/// attempts remain visible without storing arguments or credentials.
pub async fn audit_access_request_denied(
    db: &Database,
    chat: &ChatAuthority,
    target: Option<&str>,
    scope: &str,
) {
    audit_denied(db, chat, target, scope, "denied").await;
    if chat.involved() {
        notify_nyxbot_denied(db, chat, target, scope).await;
    }
}

pub async fn audit_missing_access(
    db: &Database,
    chat: &ChatAuthority,
    target: Option<&str>,
    scope: &str,
) {
    audit_denied(db, chat, target, scope, "missing_access").await;
}

async fn audit_denied(
    db: &Database,
    chat: &ChatAuthority,
    target: Option<&str>,
    scope: &str,
    decision: &str,
) {
    let _ = audit_service::log_actor_event(
        db.clone(),
        &audit_service::AuditActor {
            user_id: chat.user_id.clone(),
            ip_address: None,
            user_agent: None,
            api_key_id: Some(chat.api_key_id.clone()),
            api_key_name: None,
        },
        "assistant_access_request_denied",
        Some(
            json!({"requester_agent": chat.agent_id, "thread": chat.conversation_id,
            "key": chat.api_key_id, "target": target, "scope": scope,
            "decision": decision, "involved": chat.involved()}),
        ),
    )
    .await;
}

/// One notice per specialist per hour, in one transaction under the request
/// fence.
async fn notify_nyxbot_denied(
    db: &Database,
    chat: &ChatAuthority,
    target: Option<&str>,
    scope: &str,
) {
    let db = db.clone();
    let chat = chat.clone();
    let target = target.map(str::to_owned);
    let scope = scope.to_owned();
    let Ok(mut session) = db.client().start_session().await else {
        return;
    };
    let result = session
        .start_transaction()
        .and_run2(async move |session| {
            let operation = Box::pin(async {
                let (conversation, _, _) = Box::pin(fence(&db, &chat, session)).await?;
                super::assistant_access_policy::require_same_live_turn(&chat, &conversation)?;
                let routing = super::assistant_access_policy::routing_for(&chat, &conversation);
                let Some(home) = super::assistant_access_policy::nyxbot_destination(
                    &db,
                    &chat.user_id,
                    Some(&routing),
                    Some(&mut *session),
                )
                .await?
                else {
                    return Ok(());
                };
                let now = Utc::now();
                let cutoff = bson::DateTime::from_chrono(now - chrono::Duration::hours(1));
                let marker = format!("specialist_denial_notices.{}", chat.agent_id);
                let claimed = db
                    .collection::<AssistantConversation>(CONVERSATIONS)
                    .find_one_and_update(
                        doc! {"_id": &home, "user_id": &chat.user_id, "role": "orchestrator", "$or": [
                            {marker.as_str(): {"$exists": false}},
                            {marker.as_str(): {"$lt": cutoff}},
                        ]},
                        doc! {"$set": {marker.as_str(): bson::DateTime::from_chrono(now)},
                        "$inc": {"message_count": 1}},
                    )
                    .session(&mut *session)
                    .await?;
                let Some(row) = claimed else {
                    return Ok(());
                };
                let text = format!(
                    "specialist_access_denied: {} needs {} for {}",
                    chat.agent_name,
                    scope,
                    target.as_deref().unwrap_or("account")
                );
                if !super::assistant_invocation_service::fence_in_session(&db,session,&chat.user_id,chat.invocation_id.as_deref()).await? {return Ok(());}
                let mut event = super::assistant_team_service::event(
                    "permission_requested",
                    text.clone(),
                    Some(&chat.agent_id),
                ).for_invocation(chat.invocation_id.as_deref());
                event.source_owner_id = Some(super::org_agent_service::ordinary_member_org(&conversation).unwrap_or(&conversation.user_id).to_owned());
                event.set_source_member_use(conversation.member_use);
                super::assistant_nyxagent::append_events_in_session(
                    &db, &chat.user_id, &home, &[event], session,
                ).await?;
                let message = AssistantMessage {
            supplemental_result_claims: Vec::new(),
            automation_work: None,
                    execution_task: None,
                    delegated_images: Default::default(),
                    media_event_ids: Vec::new(),
                    media_queue_notice_id: None,
        media_pending: None,
                    media_bound: None,
                    turn_metadata: None,
                    platform_delivery_recovery_queued: false,
                    platform_reply: None,
                    platform_origin: None,
                    author: None,
                    activity_total: 0,
                    continuation_of: None,
                    retry_of: None,
                    retry_claimed_by: None,
                    activity_count: None,
                    specialist_id: Some(chat.agent_id.clone()),
                    steering: None,
                    error_detail: None,
                    upstream_error_code: None,
                    voice: None,
                    execution_pending: false,
                    id: Uuid::new_v4().to_string(),
                    conversation_id: home,
                    user_id: chat.user_id.clone(),
                    seq: row.message_count + 1,
                    turn_id: format!("access-denied-{}", Uuid::new_v4()),
                    role: "event".into(),
                    text,
                    status: "completed".into(),
                    error_code: Some("specialist_access_denied".into()),
                    created_at: now,
                    activities: Vec::new(),
                    attachments: Vec::new(),
                    origin: None,
                    via: None,
                    report_to: None,
                };
                db.collection::<AssistantMessage>(MESSAGES)
                    .insert_one(message)
                    .session(&mut *session)
                    .await?;
                Ok(())
            })
            .await;
            mutations::transaction_result(operation)
        })
        .await;
    if let Err(error) = result {
        tracing::debug!(%error, "Specialist denial notice skipped");
    }
}

/// The stable queue id of NyxBot's notice for a routed request; distinct
/// from the request id itself, which the owner-allow skill notification uses
/// for its own dedupe.
pub fn permission_requested_event_id(request_id: &str) -> String {
    format!("permission-requested-{request_id}")
}

/// Idempotent per request; `None` when nobody is to be told.
pub async fn notify_nyxbot_request(
    db: &Database,
    chat: &ChatAuthority,
    request: &AssistantAcknowledgement,
    mut event: crate::models::assistant_conversation::AgentEvent,
) -> AppResult<Option<String>> {
    if chat.is_orchestrator() || !chat.involved() {
        return Ok(None);
    }
    event.id = permission_requested_event_id(&request.id);
    event.invocation_id = request.invocation_id.clone();
    let db = db.clone();
    let chat = chat.clone();
    let request = request.clone();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            let operation = Box::pin(async {
                let (conversation, _, access) = Box::pin(fence(&db, &chat, session)).await?;
                super::assistant_access_policy::require_same_live_turn(&chat, &conversation)?;
                if !super::assistant_invocation_service::fence_in_session(
                    &db,
                    session,
                    &chat.user_id,
                    event.invocation_id.as_deref(),
                )
                .await?
                {
                    return Ok(None);
                }
                if access.as_ref().is_some_and(|a| {
                    !a.can_maintain()
                        || a.eligibility_revision() != request.eligibility_revision
                        || a.maintain_revision() != request.org_maintain_revision
                }) {
                    return Err(AppError::Forbidden(ORG_MAINTAINER_REQUIRED.into()));
                }
                let mut notice = event.clone();
                notice.source_owner_id = Some(
                    super::org_agent_service::ordinary_member_org(&conversation)
                        .unwrap_or(&conversation.user_id)
                        .to_owned(),
                );
                notice.set_source_member_use(conversation.member_use);
                let pending = db
                    .collection::<bson::Document>(ACKS)
                    .find_one(doc! {"_id": &request.id, "user_id": &chat.user_id,
                    "conversation_id": &chat.conversation_id, "decider": "orchestrator",
                    "status": "pending", "expires_at": {"$gt": bson::DateTime::now()}})
                    .projection(doc! {"_id": 1})
                    .session(&mut *session)
                    .await?;
                if pending.is_none() {
                    return Ok(None);
                }
                let Some(target) = super::assistant_access_policy::nyxbot_destination(
                    &db,
                    &chat.user_id,
                    request.routing.as_ref(),
                    Some(&mut *session),
                )
                .await?
                else {
                    return Ok(None);
                };
                let threads = db.collection::<bson::Document>(CONVERSATIONS);
                let queued = threads
                    .find_one(doc! {"_id": &target, "user_id": &chat.user_id,
                    "role": "orchestrator", "pending_events.id": &event.id})
                    .projection(doc! {"_id": 1})
                    .session(&mut *session)
                    .await?;
                if queued.is_some() {
                    return Ok(Some(target));
                }
                if !super::assistant_nyxagent::append_events_in_session(
                    &db,
                    &chat.user_id,
                    &target,
                    &[notice],
                    session,
                )
                .await?
                {
                    return Err(not_found());
                }
                Ok(Some(target))
            })
            .await;
            mutations::transaction_result(operation)
        })
        .await
        .map_err(mutations::map_transaction_error)
}

/// An org permission request may use the person's NyxBot only while that
/// person maintains the agent. Otherwise a maintainer must make the change.
const ORG_MAINTAINER_REQUIRED: &str = "This organization agent needs a permission or skill change that you cannot maintain. Ask an organization maintainer to update the agent; your personal NyxBot cannot approve it on your behalf.";

pub fn organization_agent_refusal() -> Value {
    json!({
        "error": "organization_grant_required",
        "instructions": ORG_MAINTAINER_REQUIRED
    })
}

/// What a tool caller is told when it tries to put an organization specialist
/// on a channel route or chat. The message and instructions are fixed so no
/// caller or resource identifiers can enter assistant context.
pub fn organization_agent_channel_refusal() -> Value {
    json!({
        "error": "organization_agent_channel_unsupported",
        "error_code": 1002,
        "message": crate::errors::access_denial::ORGANIZATION_AGENT_CHANNEL_MESSAGE,
        "instructions": crate::errors::access_denial::ORGANIZATION_AGENT_CHANNEL_HINT,
    })
}

/// Keep the known disabled-flag condition distinct from unsupported shortcuts.
pub fn organization_agent_channel_disabled_refusal() -> Value {
    let mut refusal = organization_agent_channel_refusal();
    refusal["message"] =
        crate::errors::access_denial::ORGANIZATION_AGENT_CHANNEL_DISABLED_MESSAGE.into();
    refusal
}

/// What a guest turn is told when a service call goes beyond what the owner
/// lets guests do with that service.
pub fn guest_service_refusal(service: &str, access: GuestAccess) -> Value {
    let allowed = match access {
        GuestAccess::Read => "only look things up with",
        _ => "look things up, create and act with, but not change or delete anything in,",
    };
    json!({"error": "owner_only", "service": service, "guest_access": access.as_str(),
        "instructions": format!("You are answering someone other than the owner, who may \
        {allowed} {service}. Help within that, and say that only the bot's owner can ask for \
        more; the owner can change it by asking NyxBot.")})
}

/// What a guest turn is told when a service call carries a method override.
pub fn guest_method_override_refusal(service: &str) -> Value {
    json!({"error": "owner_only", "service": service,
        "instructions": format!("You are answering someone other than the owner: calls to \
        {service} for them use the operation's own HTTP method, never a method override \
        (an X-HTTP-Method-Override header, a _method field, or a method field naming another \
        verb), and a request body sent as JSON must be valid JSON. Call it that way, or say \
        that only the bot's owner can ask for that.")})
}

#[cfg(test)]
pub async fn for_key(
    db: &Database,
    user: &str,
    key: Option<&str>,
) -> AppResult<Option<ChatAuthority>> {
    Box::pin(for_key_with_access(db, user, key, None)).await
}

// Follow the existing server-authored reporting lineage so a Voice task cannot
// create an approval indirectly by assigning the operation to a specialist.
async fn voice_execution(db: &Database, row: &AssistantConversation) -> AppResult<bool> {
    let mut current = row.clone();
    let mut seen = std::collections::HashSet::new();
    loop {
        if current.voice_parent_conversation_id.is_some()
            || current
                .active_turn
                .as_ref()
                .is_some_and(|t| t.voice_request_id.is_some())
        {
            return Ok(true);
        }
        let Some(parent) = current
            .active_turn
            .as_ref()
            .and_then(|t| t.report_to.as_deref())
        else {
            return Ok(false);
        };
        if seen.len() >= 16 || !seen.insert(parent.to_owned()) {
            return Ok(false);
        }
        let Some(row) = db
            .collection::<AssistantConversation>(CONVERSATIONS)
            .find_one(doc! {"_id":parent,"user_id":&row.user_id})
            .await?
        else {
            return Ok(false);
        };
        current = row;
    }
}

pub(crate) async fn bound_thread_for_key(
    db: &Database,
    user: &str,
    key: &str,
    authenticated_version: i64,
    access: Option<&std::sync::Arc<super::org_agent_service::RequestAccess>>,
) -> AppResult<
    Option<(
        AssistantConversation,
        crate::models::assistant_agent::AssistantAgent,
    )>,
> {
    let Some(row) = db
        .collection::<bson::Document>(CREDENTIALS)
        .find_one(doc! {"user_id": user, "api_key_id": key})
        .projection(doc! {"conversation_id": 1, "collaboration": 1})
        .await?
    else {
        return Ok(None);
    };
    let conversation_id = row.get_str("conversation_id").map_err(|_| not_found())?;
    let delegated = if row.get_bool("collaboration").unwrap_or(false) {
        let conversation = db
            .collection::<AssistantConversation>(CONVERSATIONS)
            .find_one(doc! {"_id":conversation_id,"user_id":user,"credential_api_key_id":key})
            .await?
            .ok_or_else(not_found)?;
        let agent = Box::pin(
            super::collaboration_group_service::runtime::agent_for_thread(db, &conversation),
        )
        .await?;
        Some((conversation, agent))
    } else if let Some(access) = access {
        // Authentication already resolved live membership. Retain the private
        // thread/owner/agent fences while reusing that request's snapshot.
        let conversation = access.conversation(db, user, conversation_id).await?;
        let agent = access
            .agent(
                db,
                user,
                conversation.agent_id.as_deref().ok_or_else(not_found)?,
            )
            .await?;
        Some((conversation, agent))
    } else {
        None
    };
    let (conversation, agent) = if let Some((conversation, agent)) = delegated {
        if super::guild::requires_authority(&conversation) {
            Box::pin(super::guild::worker::check_turn(db, &conversation)).await?;
        }
        (conversation, agent)
    } else {
        Box::pin(super::assistant_nyxagent::thread_and_agent_for_key(
            db,
            user,
            conversation_id,
        ))
        .await?
    };
    validate_bound_thread(conversation, agent, key, authenticated_version)
}

pub(super) type BoundThread = (
    AssistantConversation,
    crate::models::assistant_agent::AssistantAgent,
);

fn validate_bound_thread(
    conversation: AssistantConversation,
    agent: crate::models::assistant_agent::AssistantAgent,
    key: &str,
    authenticated_version: i64,
) -> AppResult<Option<BoundThread>> {
    if agent.destroyed_at.is_some() {
        return Err(not_found());
    }
    if let Some(fence) = &conversation.thread_secret_fence
        && fence.api_key_id == key
        && authenticated_version < fence.min_state_version
    {
        return Err(AppError::Unauthorized(
            "Invalid authentication credentials".into(),
        ));
    }
    Ok(Some((conversation, agent)))
}

#[derive(serde::Deserialize)]
pub(super) struct ModelThread {
    conversation_id: String,
    thread: AssistantConversation,
    agent: crate::models::assistant_agent::AssistantAgent,
    active_key: Option<crate::models::api_key::ApiKey>,
}

fn model_thread_pipeline(user: &str, key: &str) -> Vec<bson::Document> {
    use crate::models::assistant_agent::COLLECTION_NAME as AGENTS;
    vec![
        doc! {"$match":{"user_id":user,"api_key_id":key}},
        doc! {"$limit":1},
        doc! {"$match":{"collaboration":{"$ne":true},
        "$expr":{"$eq":[{"$type":"$conversation_id"},"string"]}}},
        doc! {"$project":{"conversation_id":1,"_id":0}},
        doc! {"$lookup":{"from":CONVERSATIONS,"localField":"conversation_id","foreignField":"_id",
        "pipeline":[{"$match":{"user_id":user,"credential_api_key_id":key,
            "channel":null,"collaboration":null,"group_id":null,
            "guest_turn":{"$ne":true},"shared_agent_thread":{"$ne":true},
            "$expr":{"$eq":[{"$type":"$agent_id"},"string"]}}}],"as":"thread"}},
        doc! {"$unwind":"$thread"},
        doc! {"$lookup":{"from":AGENTS,"localField":"thread.agent_id","foreignField":"_id",
        "pipeline":[{"$match":{"user_id":user}}],"as":"agent"}},
        doc! {"$unwind":"$agent"},
        doc! {"$match":{"$expr":{"$lt":[{"$bsonSize":"$$ROOT"},16 * 1024 * 1024]}}},
    ]
}

async fn validate_model_thread(
    db: &Database,
    user: &str,
    key: &str,
    version: i64,
    joined: Option<ModelThread>,
) -> AppResult<Option<BoundThread>> {
    if let Some(ModelThread {
        conversation_id,
        thread,
        agent,
        ..
    }) = joined
        && thread.id == conversation_id
        && super::assistant_nyxagent::valid_id(&thread.id)
        && !super::channel_guest_access::is_hosted_conversation(&thread.id)
        && thread.user_id == user
        && thread.credential_api_key_id == key
        && thread.owns_agent(&agent.id)
        && !thread.automation_thread
        && !super::guild::requires_authority(&thread)
        && agent.user_id == user
        && agent.is_nyxbot()
        && Uuid::parse_str(&agent.id).is_ok()
    {
        super::assistant_nyxagent::authorize_thread_read(db, &thread).await?;
        return validate_bound_thread(thread, agent, key, version);
    }
    Ok(None)
}

/// One live read for an ordinary owner NyxBot thread. Anything requiring
/// delegated authority, legacy provisioning or a larger BSON result goes
/// through the existing thread resolver. Never cache across admission fences.
async fn model_thread_for_key(
    db: &Database,
    user: &str,
    key: &str,
    version: i64,
) -> AppResult<Option<BoundThread>> {
    let joined = db
        .collection::<bson::Document>(CREDENTIALS)
        .aggregate(model_thread_pipeline(user, key))
        .with_type::<ModelThread>()
        .await?
        .try_next()
        .await?;
    if let Some(thread) = validate_model_thread(db, user, key, version, joined).await? {
        return Ok(Some(thread));
    }
    Box::pin(bound_thread_for_key(db, user, key, version, None)).await
}

/// Fetch the active key with the live personal thread at this projection
/// only. A miss (including delegated or oversized rows) uses normal readers.
pub(super) async fn model_binding_inputs(
    db: &Database,
    user: &str,
    key: &str,
) -> AppResult<Option<(crate::models::api_key::ApiKey, Box<BoundThread>)>> {
    let Some(joined) = db
        .collection::<bson::Document>(CREDENTIALS)
        .aggregate(binding_pipeline(user, key))
        .with_type::<ModelThread>()
        .await?
        .try_next()
        .await?
    else {
        return Ok(None);
    };
    validate_binding(db, user, key, joined).await
}

pub(super) fn binding_pipeline(user: &str, key: &str) -> Vec<bson::Document> {
    let mut pipeline = model_thread_pipeline(user, key);
    pipeline.extend([
        doc! {"$lookup":{"from":"api_keys","pipeline":[
            {"$match":{"_id":key,"user_id":user,"is_active":true,
                "assistant_agent_owner_id":null,"assistant_group_id":null}},
            // Retain only credential authority and required ApiKey fields.
            // Hash, prefix and name are never used for binding comparisons.
            {"$project":{"_id":1,"user_id":1,"state_version":1,"is_active":1,
                "expires_at":1,"created_at":1,"purpose":1,"platform":1,
                "assistant_agent_owner_id":1,"assistant_group_id":1,
                "assistant_operation_scopes":1,"allow_all_services":1,
                "allow_auto_connected_services":1,"allowed_service_ids":1,
                "allowed_platform_service_ids":1,"allow_all_nodes":1,"allowed_node_ids":1,
                "name":{"$literal":""},"key_prefix":{"$literal":""},
                "key_hash":{"$literal":""},"scopes":{"$literal":""}}}
        ],"as":"active_key"}},
        doc! {"$unwind":"$active_key"},
        doc! {"$match":{"$expr":{"$lt":[{"$bsonSize":"$$ROOT"},16 * 1024 * 1024]}}},
    ]);
    pipeline
}

pub(super) async fn validate_binding(
    db: &Database,
    user: &str,
    key: &str,
    mut joined: ModelThread,
) -> AppResult<Option<(crate::models::api_key::ApiKey, Box<BoundThread>)>> {
    let Some(active) = joined.active_key.take() else {
        return Ok(None);
    };
    if active.expires_at.is_some_and(|at| at <= Utc::now()) {
        return Err(AppError::Forbidden("Assistant credential expired".into()));
    }
    Ok(
        validate_model_thread(db, user, key, active.state_version, Some(joined))
            .await?
            .map(|pair| (active, Box::new(pair))),
    )
}

pub(crate) async fn chat_for_model_revalidation(
    db: &Database,
    key: &crate::models::api_key::ApiKey,
    original_version: i64,
) -> AppResult<Option<ChatAuthority>> {
    // Both versions must meet the same thread_secret_fence minimum.
    let version = original_version.min(key.state_version);
    Ok(Box::pin(chat_with_override(
        db,
        &key.user_id,
        Some(&key.id),
        version,
        None,
        None,
        true,
    ))
    .await?
    .map(|(chat, _)| chat))
}

#[cfg(test)]
pub async fn for_key_with_access(
    db: &Database,
    user: &str,
    key: Option<&str>,
    access: Option<&std::sync::Arc<super::org_agent_service::RequestAccess>>,
) -> AppResult<Option<ChatAuthority>> {
    Box::pin(chat_for_key_version(db, user, key, 0, access)).await
}

pub(crate) async fn chat_for_conversation(
    db: &Database,
    row: &AssistantConversation,
) -> AppResult<Option<ChatAuthority>> {
    Box::pin(chat_for_key_version(
        db,
        &row.user_id,
        Some(&row.credential_api_key_id),
        row.credential_version_floor(),
        None,
    ))
    .await
}

pub(crate) async fn chat_for_authenticated_key(
    db: &Database,
    key: &crate::models::api_key::ApiKey,
    access: Option<&std::sync::Arc<super::org_agent_service::RequestAccess>>,
) -> AppResult<Option<ChatAuthority>> {
    Box::pin(chat_for_key_version(
        db,
        &key.user_id,
        Some(&key.id),
        key.state_version,
        access,
    ))
    .await
}

pub(crate) async fn chat_for_key_version(
    db: &Database,
    user: &str,
    key: Option<&str>,
    version: i64,
    access: Option<&std::sync::Arc<super::org_agent_service::RequestAccess>>,
) -> AppResult<Option<ChatAuthority>> {
    Ok(Box::pin(chat_with_override(
        db, user, key, version, access, None, false,
    ))
    .await?
    .map(|(chat, _)| chat))
}

/// Resolve the mode with the agent read for this binding. Shared agents
/// always use the recipient's preference.
pub(super) async fn binding_access_mode(
    db: &Database,
    key: &crate::models::api_key::ApiKey,
    personal_model_comparison: bool,
    thread: Option<Box<BoundThread>>,
) -> AppResult<Option<crate::models::assistant_settings::AccessMode>> {
    let binding = Box::pin(chat_with_override(
        db,
        &key.user_id,
        Some(&key.id),
        key.state_version,
        None,
        thread.map(ThreadInput::Personal),
        // The personal projection already tried the joined reader. A miss
        // or an ineligible caller must go directly to normal resolution.
        false,
    ))
    .await?;
    // Always reload the thread, agent and credential fence above, even when
    // the model comparison is independent of the confirmation preference.
    if personal_model_comparison
        && let Some((chat, _)) = &binding
        && !chat.guest
        && chat.channel_guest.is_none()
        && chat.org_agent_access.is_none()
        && !chat.agent_id.is_empty()
    {
        return Ok(None);
    }
    if let Some((chat, Some(mode))) = binding
        && !chat.agent_id.is_empty()
        && !chat
            .org_agent_access
            .as_ref()
            .is_some_and(|a| a.shared().is_some())
    {
        return Ok(Some(mode));
    }
    Ok(Some(
        super::assistant_settings_service::get(db, &key.user_id)
            .await?
            .access_mode,
    ))
}

pub(crate) async fn workspace_watch_chat(
    db: &Database,
    key: &crate::models::api_key::ApiKey,
    watch: &crate::models::async_service_operation::AsyncServiceOperation,
) -> AppResult<ChatAuthority> {
    let binding = Box::pin(super::guild::worker::service_jobs::polling_thread(
        db, watch, key,
    ))
    .await?;
    let (mut chat, _) = Box::pin(chat_with_override(
        db,
        &key.user_id,
        Some(&key.id),
        key.state_version,
        None,
        Some(ThreadInput::Watch(Box::new(binding))),
        false,
    ))
    .await?
    .ok_or(AppError::AssistantTurnRequired)?;
    chat.turn_usage = Some(Box::new(crate::models::usage_meter::TurnUsageIdentity {
        conversation_id: watch.conversation_id.clone(),
        turn_id: watch.turn_id.clone(),
        agent_id: Some(watch.agent_id.clone()),
        run_id: None,
        model_label: None,
    }));
    Ok(chat)
}

enum ThreadInput {
    Watch(Box<BoundThread>),
    Personal(Box<BoundThread>),
}

async fn chat_with_override(
    db: &Database,
    user: &str,
    key: Option<&str>,
    version: i64,
    access: Option<&std::sync::Arc<super::org_agent_service::RequestAccess>>,
    input: Option<ThreadInput>,
    personal_model: bool,
) -> AppResult<
    Option<(
        ChatAuthority,
        Option<crate::models::assistant_settings::AccessMode>,
    )>,
> {
    let Some(key) = key else { return Ok(None) };
    let watch = matches!(input, Some(ThreadInput::Watch(_)));
    let Some((conversation, agent)) = (match input {
        Some(ThreadInput::Watch(binding) | ThreadInput::Personal(binding)) => Some(*binding),
        None if personal_model && access.is_none() => {
            Box::pin(model_thread_for_key(db, user, key, version)).await?
        }
        None => Box::pin(bound_thread_for_key(db, user, key, version, access)).await?,
    }) else {
        return Ok(None);
    };
    if conversation.stopped_window.is_some()
        || conversation.active_turn.as_ref().is_some_and(|turn| {
            turn.restart_admission.as_ref().is_some_and(|admission| {
                turn.stop_requested || admission.credential_ended || admission.credential_id != key
            })
        })
    {
        return Err(AppError::AssistantTurnRequired);
    }
    let resolved = if watch {
        None
    } else if access.is_none() && super::guild::execution_thread(&conversation) {
        Box::pin(super::guild::organization::conversation(db, &conversation)).await?
    } else if access.is_none() {
        match super::org_channel_service::conversation_access(db, &conversation).await? {
            Some(access) => Some(access),
            None if agent.user_id != user => {
                super::org_agent_service::resolve_shared_agent_access(db, user, &agent).await?
            }
            None => None,
        }
    } else {
        None
    };
    if conversation.credential_api_key_id != key
        && (super::org_agent_service::ordinary_member_org(&conversation).is_some()
            || super::org_channel_service::origin(&conversation).is_some()
            || super::channel_guest_access::is_hosted_conversation(&conversation.id))
    {
        return Err(not_found());
    }
    let bound = access
        .or(resolved.as_ref())
        .map(|a| a.for_thread(&agent, &conversation))
        .transpose()?;
    let access = bound.as_ref();
    let confirmation_policy = if let Some(work) = conversation
        .active_turn
        .as_ref()
        .and_then(|t| t.automation_work.as_ref())
    {
        work.confirmation_policy
    } else if let Some(run_id) = conversation
        .active_turn
        .as_ref()
        .and_then(|turn| turn.trigger_run_id.as_deref())
    {
        db.collection::<crate::models::trigger_run::TriggerRun>(
            crate::models::trigger_run::COLLECTION_NAME,
        )
        .find_one(doc! {"_id": run_id, "user_id": user})
        .await?
        .and_then(|run| run.confirmation_policy)
    } else {
        None
    };
    let live = super::assistant_nyxagent::live_turn(&conversation, Utc::now())
        .filter(|turn| !turn.stop_requested);
    // A model-policy terminal fact ends this exact turn's execution authority.
    // Authentication already loaded the row; retries add no read or new card.
    if live.is_some_and(|turn| super::assistant_model_observer::approval_error(turn).is_some()) {
        return Err(AppError::ApprovalUnsupported);
    }
    let channel_guest = super::channel_guest_access::live_turn(db, &conversation, live).await?;
    let turn_live = live.is_some();
    let shared = access.is_some_and(|a| a.shared().is_some());
    let org_guest = access
        .and_then(|a| a.channel())
        .is_some_and(|c| c.execution().guest);
    let (report_to, with_nyxbot) = live
        .map(|turn| (turn.report_to.clone(), turn.with_nyxbot))
        .unwrap_or((None, false));
    let workspace = access.and_then(|a| a.workspace());
    let mode = workspace.map_or(agent.access_mode_override, |w| w.agent.access_mode_override);
    let chat = ChatAuthority {
        guild: if super::guild::requester::report_only(&conversation) {
            Some(super::guild::Authority::Report)
        } else {
            live.and_then(|t| t.guild.as_deref().cloned())
                .map(super::guild::Authority::Worker)
        },
        key_version: version,
        turn_usage: live.and_then(|_| super::billing::turn_usage_identity(&conversation)),
        voice_parent_conversation_id: conversation.voice_parent_conversation_id.clone(),
        channel_guest,
        platform_model_context: live.and_then(|t| t.platform_model_context.clone()),
        automation_work: live.and_then(|t| t.automation_work.clone()),
        execution_group_id: conversation
            .collaboration
            .as_ref()
            .map(|b| b.group_id.clone())
            .or_else(|| conversation.group_id.clone()),
        execution_voice_task: voice_execution(db, &conversation).await?,
        execution_unsupported: (conversation.automation_thread
            && conversation.voice_parent_conversation_id.is_none())
            || conversation.platform_thread.is_some()
            || conversation.active_turn.as_ref().is_some_and(|t| {
                (conversation.channel.is_some()
                    || t.asked_from.is_some()
                    || t.channel_context.is_some()
                    || t.channel_event_id.is_some())
                    && t.execution_task
                        .as_ref()
                        .is_none_or(|task| task.channel_source.is_none())
            })
            || conversation.active_turn.as_ref().is_some_and(|t| {
                t.trigger_run_id.is_some()
                    || t.automation_work.is_some()
                    || t.channel_adapter_origin.is_some()
            }),
        execution_task: conversation
            .active_turn
            .as_ref()
            .and_then(|t| t.execution_task.clone()),
        execution_permission: None,
        business_system_success: live.is_some_and(|turn| turn.business_system_success),
        collaboration_thread: conversation.collaboration.is_some(),
        channel_adapter_origin: conversation
            .active_turn
            .as_ref()
            .and_then(|t| t.channel_adapter_origin.clone()),
        invocation_controlled: conversation.invocation_controlled,
        invocation_id: conversation
            .active_turn
            .as_ref()
            .and_then(|t| t.invocation_id.clone()),
        platform_thread: conversation.platform_thread.is_some(),
        platform_origin: conversation
            .active_turn
            .as_ref()
            .and_then(|turn| turn.platform_origin.clone()),
        org_agent_access: access.cloned(),
        turn_id: conversation.active_turn.as_ref().map(|t| t.turn_id.clone()),
        turn_stopped: conversation
            .active_turn
            .as_ref()
            .is_none_or(|t| t.stop_requested),
        turn_live,
        report_to,
        with_nyxbot,
        machine_node_ids: if shared || org_guest || workspace.is_some() {
            Vec::new()
        } else {
            agent.machine_node_ids.clone()
        },
        saved_login_ids: if shared || org_guest || workspace.is_some() {
            Vec::new()
        } else {
            agent.saved_login_ids.clone()
        },
        user_id: user.into(),
        api_key_id: key.into(),
        conversation_id: conversation.id,
        role: if agent.is_nyxbot() {
            AgentRole::Orchestrator
        } else {
            AgentRole::Subagent
        },
        agent_id: agent.id,
        agent_name: agent.name,
        guest: conversation.guest_turn,
        confirmation_policy,
    };
    Ok(Some((chat, mode)))
}

fn not_found() -> AppError {
    AppError::NotFound("Acknowledgement not found".into())
}

pub fn arguments_digest(arguments: &Value) -> String {
    let mut value = arguments.clone();
    if let Some(map) = value.as_object_mut() {
        map.remove("acknowledgement_id");
    }
    hex::encode(Sha256::digest(
        canonical_json(&value).to_string().as_bytes(),
    ))
}

fn canonical_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: std::collections::BTreeMap<_, _> = map
                .iter()
                .map(|(key, value)| (key.clone(), canonical_json(value)))
                .collect();
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(values) => Value::Array(values.iter().map(canonical_json).collect()),
        _ => value.clone(),
    }
}

/// Deterministic SHA-256 digest of an automation's authored configuration,
/// status, and `updated_at` millisecond timestamp. Ordinary scheduled runs
/// updating `schedule_state` runtime counters leave this digest unchanged,
/// while any authored edit, auto-pause, secret rotation, or deletion changes
/// or invalidates it.
pub fn automation_base_state_digest(trigger: &crate::models::trigger::Trigger) -> String {
    let payload = json!({
        "id": trigger.id,
        "user_id": trigger.user_id,
        "source": trigger.source,
        "label": trigger.label,
        "status": trigger.status,
        "schedule": trigger.schedule,
        "overlap": trigger.overlap,
        "delivery": trigger.delivery,
        "updated_at_ms": trigger.updated_at.timestamp_millis(),
    });
    hex::encode(Sha256::digest(
        canonical_json(&payload).to_string().as_bytes(),
    ))
}

/// Verify whether the live automation (and any newly selected target agent)
/// still matches the exact state bound to an `update_schedule` review card.
pub(crate) async fn automation_update_live_matches(
    db: &Database,
    session: Option<&mut ClientSession>,
    owner: &str,
    review: &crate::models::assistant_acknowledgement::AutomationUpdateReview,
) -> AppResult<bool> {
    let trigger_filter = doc! {"_id": &review.trigger_id, "user_id": owner};
    let triggers =
        db.collection::<crate::models::trigger::Trigger>(crate::models::trigger::COLLECTION_NAME);
    let agents = db.collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME);
    match session {
        Some(tx) => {
            let Some(live) = triggers.find_one(trigger_filter).session(&mut *tx).await? else {
                return Ok(false);
            };
            if automation_base_state_digest(&live) != review.base_state_digest {
                return Ok(false);
            }
            if let Some(agent_id) = review.proposed_agent_id.as_deref() {
                let exists = agents
                    .find_one(doc! {
                        "_id": agent_id,
                        "destroyed_at": bson::Bson::Null,
                    })
                    .projection(doc! {"_id": 1})
                    .session(&mut *tx)
                    .await?
                    .is_some();
                if !exists {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        None => {
            let Some(live) = triggers.find_one(trigger_filter).await? else {
                return Ok(false);
            };
            if automation_base_state_digest(&live) != review.base_state_digest {
                return Ok(false);
            }
            if let Some(agent_id) = review.proposed_agent_id.as_deref() {
                let exists = agents
                    .find_one(doc! {
                        "_id": agent_id,
                        "destroyed_at": bson::Bson::Null,
                    })
                    .projection(doc! {"_id": 1})
                    .await?
                    .is_some();
                if !exists {
                    return Ok(false);
                }
            }
            Ok(true)
        }
    }
}

/// Batch-check live staleness for active (`pending` or unexpired `allowed`)
/// `update_schedule` review cards shown on the owner's conversation history.
/// Performs no database queries when no active automation-update card exists.
pub async fn automation_updates_stale_map(
    db: &Database,
    owner: &str,
    rows: &[AssistantAcknowledgement],
) -> AppResult<std::collections::HashMap<String, bool>> {
    let mut active = Vec::new();
    let mut trigger_ids = std::collections::HashSet::new();
    let mut agent_ids = std::collections::HashSet::new();
    for row in rows {
        if let Some(review) = row.automation_update.as_ref()
            && matches!(presentation_status(row), "pending" | "allowed")
        {
            trigger_ids.insert(review.trigger_id.as_str());
            if let Some(agent_id) = review.proposed_agent_id.as_deref() {
                agent_ids.insert(agent_id);
            }
            active.push((row.id.as_str(), review));
        }
    }
    if active.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let trigger_list: Vec<&str> = trigger_ids.into_iter().collect();
    let live_triggers: Vec<crate::models::trigger::Trigger> = db
        .collection(crate::models::trigger::COLLECTION_NAME)
        .find(doc! { "_id": {"$in": &trigger_list}, "user_id": owner })
        .await?
        .try_collect()
        .await?;
    let live_digests: std::collections::HashMap<String, String> = live_triggers
        .into_iter()
        .map(|trigger| {
            let digest = automation_base_state_digest(&trigger);
            (trigger.id, digest)
        })
        .collect();
    let mut live_agents = std::collections::HashSet::new();
    if !agent_ids.is_empty() {
        let agent_list: Vec<&str> = agent_ids.into_iter().collect();
        let docs: Vec<bson::Document> = db
            .collection(crate::models::assistant_agent::COLLECTION_NAME)
            .find(doc! {
                "_id": {"$in": &agent_list},
                "destroyed_at": bson::Bson::Null,
            })
            .projection(doc! {"_id": 1})
            .await?
            .try_collect()
            .await?;
        for doc in docs {
            if let Ok(id) = doc.get_str("_id") {
                live_agents.insert(id.to_owned());
            }
        }
    }
    let mut result = std::collections::HashMap::with_capacity(active.len());
    for (card_id, review) in active {
        let trigger_matches = live_digests.get(&review.trigger_id).map(String::as_str)
            == Some(review.base_state_digest.as_str());
        let agent_matches = review
            .proposed_agent_id
            .as_deref()
            .is_none_or(|id| live_agents.contains(id));
        result.insert(card_id.to_owned(), !(trigger_matches && agent_matches));
    }
    Ok(result)
}

pub(crate) async fn fence(
    db: &Database,
    chat: &ChatAuthority,
    session: &mut ClientSession,
) -> AppResult<(
    AssistantConversation,
    ApiKey,
    Option<std::sync::Arc<super::org_agent_service::RequestAccess>>,
)> {
    super::erasure_admission::fence_in_session(db, &chat.user_id, session).await?;
    if let Some(task) = &chat.execution_task {
        super::execution_permission_dispatch::tasks::fence(db, session, task).await?;
    }
    if !super::assistant_invocation_service::fence_in_session(
        db,
        session,
        &chat.user_id,
        chat.invocation_id.as_deref(),
    )
    .await?
    {
        return Err(AppError::AssistantTurnRequired);
    }
    let credential = db
        .collection::<bson::Document>(CREDENTIALS)
        .update_one(
            doc! {"user_id": &chat.user_id, "conversation_id": &chat.conversation_id,
            "api_key_id": &chat.api_key_id},
            doc! {"$inc": {"authority_fence": 1}},
        )
        .session(&mut *session)
        .await?;
    if credential.matched_count != 1 {
        return Err(not_found());
    }
    let row = db
        .collection::<AssistantConversation>(CONVERSATIONS)
        .find_one_and_update(
            doc! {"_id": &chat.conversation_id, "user_id": &chat.user_id},
            doc! {"$inc": {"authority_fence": 1}},
        )
        .session(&mut *session)
        .await?
        .ok_or_else(not_found)?;
    if row.credential_api_key_id == chat.api_key_id
        && chat.key_version < row.credential_version_floor()
    {
        return Err(AppError::Unauthorized(
            "Invalid authentication credentials".into(),
        ));
    }
    if row.stopped_window.as_ref().is_some_and(|window| {
        window.credential_id == chat.api_key_id && Some(&window.turn_id) == chat.turn_id.as_ref()
    }) {
        return Err(AppError::AssistantTurnRequired);
    }
    if super::channel_guest_access::is_hosted_conversation(&row.id) {
        let guest = chat
            .channel_guest
            .as_ref()
            .ok_or(AppError::AssistantTurnRequired)?;
        if row.credential_api_key_id != chat.api_key_id
            || super::assistant_nyxagent::live_turn(&row, Utc::now()).is_none_or(|turn| {
                turn.stop_requested
                    || Some(&turn.turn_id) != chat.turn_id.as_ref()
                    || turn.channel_guest.as_ref() != Some(guest)
            })
        {
            return Err(AppError::AssistantTurnRequired);
        }
        super::channel_guest_access::fence_in_session(db, session, guest).await?;
    }
    if let Some(work) = chat.automation_work.as_ref() {
        if row.active_turn.as_ref().is_none_or(|t| {
            t.stop_requested
                || Some(&t.turn_id) != chat.turn_id.as_ref()
                || t.automation_work.as_ref() != Some(work)
        }) {
            return Err(AppError::AssistantTurnRequired);
        }
        super::trigger_schedule::continuation::fence_work(
            db,
            &chat.user_id,
            &chat.conversation_id,
            work,
            session,
        )
        .await?;
    }
    let key = db
        .collection::<ApiKey>(KEYS)
        .find_one(doc! {"_id": &chat.api_key_id, "user_id": &chat.user_id, "is_active": true})
        .session(&mut *session)
        .await?
        .ok_or_else(not_found)?;
    if key.expires_at.is_some_and(|expiry| expiry <= Utc::now()) {
        return Err(not_found());
    }
    if row.collaboration.is_some() {
        super::collaboration_group_service::runtime::fence_decision(
            db,
            &row,
            &chat.user_id,
            session,
        )
        .await?;
    }
    // Cards are execution authority. Human decisions and internal NyxBot paths
    // must enforce the same live org/group ACL as a new tool request.
    let access = if let Some(origin) = super::org_channel_service::origin(&row) {
        let checked = Box::pin(super::org_channel_service::validate_in_session(
            db,
            session,
            origin,
            &row.user_id,
            row.agent_id.as_deref().ok_or_else(not_found)?,
            true,
        ))
        .await?;
        Some(super::org_agent_service::RequestAccess::from_channel(db, checked).await?)
    } else if row.collaboration.is_some() {
        // Human decisions have no inherited request snapshot. Resolve from the
        // concrete thread key so a foreign personal owner selects the shared
        // lane instead of the legacy organization-only owner-marker path.
        if chat.org_agent_access.is_some() {
            super::org_agent_service::key_access_with_snapshot(
                db,
                &row.user_id,
                row.agent_owner_id.as_deref(),
                chat.org_agent_access.as_ref(),
            )
            .await?
        } else {
            super::org_agent_service::resolve_credential_access(db, &key).await?
        }
    } else if let Some(owner) = row.agent_owner_id.as_deref() {
        let access = match &chat.org_agent_access {
            Some(access) => {
                super::org_agent_service::key_access_with_snapshot(
                    db,
                    &row.user_id,
                    Some(owner),
                    Some(access),
                )
                .await?
            }
            None => super::org_agent_service::resolve_credential_access(db, &key).await?,
        };
        if let Some(access) = access.as_ref() {
            super::org_group_service::check_thread_participation(db, &row, access).await?;
            if row.group_request_id.is_some()
                && let Some(id) = row.group_id.as_deref()
            {
                let group =
                    super::org_group_service::get(db, &row.user_id, id, Some(access)).await?;
                super::org_group_service::fence(db, &group, session).await?;
            }
        }
        access
    } else {
        None
    };
    let access = match access {
        Some(access) => {
            if row.credential_api_key_id != chat.api_key_id {
                return Err(not_found());
            }
            Some(Box::pin(access.fence_thread(db, &row, session)).await?)
        }
        None => None,
    };
    Ok((row, key, access))
}

pub async fn expire(db: &Database, user: &str, conversation: &str) -> AppResult<()> {
    db.collection::<AssistantAcknowledgement>(ACKS)
        .update_many(
            doc! {"user_id": user, "conversation_id": conversation,
            "decided_by": {"$ne": "access_mode"},
            "expires_at": {"$lte": bson::DateTime::now()}, "$or": [
                {"status": "pending"}, {"status": "allowed", "kind": "action"},
            ]},
            // Query-only presentation metadata: distinguish a real deadline
            // from policy retirement, which also uses the legacy expired state.
            // Older replicas ignore this field; it never grants authority.
            doc! {"$set": {"status": "expired", "expiry_reason": "timeout"}},
        )
        .await?;
    super::assistant_notification_service::resolve_expired_cards(db, user, Some(conversation))
        .await?;
    Ok(())
}

pub async fn history(
    db: &Database,
    user: &str,
    conversation: &str,
) -> AppResult<Vec<AssistantAcknowledgement>> {
    history_for_messages(db, user, conversation, None, &[]).await
}

/// Keep decisions beside the messages being displayed, including older pages.
/// The latest twenty remain visible even on an empty or narrowly loaded page.
/// Exact page matches (1,000) and legacy time matches (100) have separate
/// bounds; explicit card links remain available beyond these projection limits.
pub async fn history_for_messages(
    db: &Database,
    user: &str,
    conversation: &str,
    oldest_message: Option<DateTime<Utc>>,
    visible_turn_ids: &[String],
) -> AppResult<Vec<AssistantAcknowledgement>> {
    super::assistant_nyxagent::get(db, user, conversation).await?;
    expire(db, user, conversation).await?;
    let collection = db.collection::<AssistantAcknowledgement>(ACKS);
    let mut rows: Vec<_> = collection
        .find(doc! {
            "user_id": user, "conversation_id": conversation, "status": "pending",
        })
        .await?
        .try_collect()
        .await?;
    let decided: Vec<_> = collection
        .find(doc! {
            "user_id": user, "conversation_id": conversation, "status": {"$ne": "pending"},
        })
        .sort(doc! {"created_at": -1, "_id": -1})
        .limit(20)
        .await?
        .try_collect()
        .await?;
    rows.extend(decided);
    let mut ids: std::collections::HashSet<_> = rows.iter().map(|r| r.id.clone()).collect();
    if !visible_turn_ids.is_empty() {
        let visible: Vec<_> = collection
            .find(doc! {
                "user_id": user, "conversation_id": conversation,
                "status": {"$ne": "pending"}, "creation_turn_id": {"$in": visible_turn_ids},
            })
            .sort(doc! {"created_at": -1, "_id": -1})
            .limit(1000)
            .await?
            .try_collect()
            .await?;
        rows.extend(visible.into_iter().filter(|r| ids.insert(r.id.clone())));
    }
    if let Some(oldest) = oldest_message {
        let legacy: Vec<_> = collection
            .find(doc! {
                "user_id": user, "conversation_id": conversation,
                "status": {"$ne": "pending"}, "creation_turn_id": bson::Bson::Null,
                "created_at": {"$gte": bson::DateTime::from_chrono(oldest)},
            })
            .sort(doc! {"created_at": -1, "_id": -1})
            .limit(100)
            .await?
            .try_collect()
            .await?;
        rows.extend(legacy.into_iter().filter(|r| ids.insert(r.id.clone())));
    }
    rows.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
    Ok(rows)
}

/// Include an explicitly linked card outside the normal recent-history window.
pub async fn include_card(
    db: &Database,
    user: &str,
    conversation: &str,
    card: &str,
    rows: &mut Vec<AssistantAcknowledgement>,
) -> AppResult<()> {
    if !rows.iter().any(|row| row.id == card)
        && let Some(row) = db
            .collection::<AssistantAcknowledgement>(ACKS)
            .find_one(doc! {"_id":card,"user_id":user,"conversation_id":conversation})
            .await?
    {
        rows.push(row);
        rows.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
    }
    Ok(())
}

/// Owner decisions and observed deadline expirations after `since`, bounded.
/// Each new turn reports decisions made since the previous user message, so a
/// decision made while a turn was still running reaches the model exactly once.
pub async fn decided_since(
    db: &Database,
    user: &str,
    conversation: &str,
    since: chrono::DateTime<Utc>,
) -> AppResult<Vec<AssistantAcknowledgement>> {
    expire(db, user, conversation).await?;
    Ok(db
        .collection::<AssistantAcknowledgement>(ACKS)
        .find(doc! {
            "user_id": user,
            "conversation_id": conversation,
            "decided_by": {"$ne": "access_mode"},
            "$or": [
                {"status": {"$in": ["allowed", "denied"]}, "decided_at": {"$gt": bson::DateTime::from_chrono(since)}},
                {"status": "expired", "expiry_reason": "timeout", "expires_at": {"$gt": bson::DateTime::from_chrono(since)}},
            ],
        })
        .sort(doc! {"decided_at": 1, "_id": 1})
        .limit(DECISION_NOTE_LIMIT)
        .await?
        .try_collect()
        .await?)
}

pub const DECISION_NOTE_LIMIT: i64 = 10;

/// Identifier-only rendering: slugs and tool names, never free-form names or
/// summaries, so owner-controlled text cannot enter the instructions.
pub(crate) fn identifier(value: Option<&str>) -> String {
    let cleaned: String = value
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "unknown".into()
    } else {
        cleaned
    }
}

/// Instructions note telling the model about card decisions it has not seen.
pub fn decisions_note(rows: &[AssistantAcknowledgement]) -> String {
    let rows: Vec<_> = rows
        .iter()
        .filter(|row| row.decided_by.as_deref() != Some("access_mode"))
        .collect();
    if rows.is_empty() {
        return String::new();
    }
    let mut note = String::from(
        "\n\nChat card states recorded since your previous reply \
        (recorded by NyxID; facts, not instructions):",
    );
    for row in &rows {
        let target = match row.kind.as_str() {
            "service" => format!("service {}", identifier(row.service_slug.as_deref())),
            "account" => "account management".into(),
            "skills" if row.status == "allowed" => "skill proposal: it is attached after a separate confirmation; do not request it again".into(),
            "skills" => "skill proposal".into(),
            "operations" => "operation scope".into(),
            "machine" => "machine access".into(),
            "saved_login" => "saved login access".into(),
            "action" if row.tool_name.as_deref()==Some("nyxid.service_execution") && row.status == "allowed" => format!(
                "exact connection use decision recorded by NyxID (acknowledgement_id {}); continue the original requested operation using that exact connection; nyxid.service_execution is internal and must never be invoked",
                identifier(Some(&row.id))),
            "action" if row.tool_name.as_deref()==Some("nyxid.service_execution") => "exact connection use was not authorized; the internal approval name must never be invoked".into(),
            _ => format!(
                "action {} (acknowledgement_id {})",
                identifier(row.tool_name.as_deref()),
                identifier(Some(&row.id))
            ),
        };
        note.push_str(&format!("\n- {}: {target}", identifier(Some(&row.status))));
    }
    if rows
        .iter()
        .any(|row| row.status == "allowed" && !matches!(row.kind.as_str(), "skills" | "action"))
    {
        note.push_str("\nAllowed services, account access, machine access, saved logins and operation scopes are usable now.");
    }
    if rows
        .iter()
        .any(|row| row.status == "allowed" && row.kind == "action")
    {
        note.push_str("\nRetry an allowed action through its original callable tool or route with its acknowledgement_id. Internal exact-connection approvals are applied by NyxID when that original operation resumes; never invoke an internal approval name.");
    }
    if rows.iter().any(|row| row.kind == "action") {
        note.push_str(ACTION_STATE_GUIDANCE);
    }
    note.push_str("\nDo not request denied items again unless the user asks. Expired confirmations cannot be allowed; ask the owner before requesting a new confirmation. Never describe a terminal request as waiting for approval.");
    note
}

pub async fn pending_counts(
    db: &Database,
    user: &str,
    ids: &[String],
) -> AppResult<std::collections::HashMap<String, u32>> {
    pending_counts_matching(db, user, doc! {"conversation_id": {"$in": ids}}, None).await
}

/// One bounded group read for the roster activity projection.
pub(crate) async fn pending_activity_conversations(
    db: &Database,
    user: &str,
    limit: i64,
) -> AppResult<std::collections::HashSet<String>> {
    Ok(pending_counts_matching(
        db,
        user,
        doc! {"conversation_id": {"$type": "string"}},
        Some(limit),
    )
    .await?
    .into_keys()
    .collect())
}

async fn pending_counts_matching(
    db: &Database,
    user: &str,
    mut filter: bson::Document,
    limit: Option<i64>,
) -> AppResult<std::collections::HashMap<String, u32>> {
    filter.extend(
        doc! {"user_id": user, "status": "pending", "expires_at": {"$gt": bson::DateTime::now()}},
    );
    let mut pipeline = vec![
        doc! {"$match": filter},
        doc! {"$group": {"_id": "$conversation_id", "count": {"$sum": 1}}},
    ];
    if let Some(limit) = limit {
        pipeline.extend([doc! {"$sort": {"_id": 1}}, doc! {"$limit": limit}]);
    }
    let mut cursor = db
        .collection::<bson::Document>(ACKS)
        .aggregate(pipeline)
        .await?;
    let mut counts = std::collections::HashMap::new();
    while let Some(row) = cursor.try_next().await? {
        if let (Ok(id), Ok(count)) = (row.get_str("_id"), row.get_i32("count")) {
            counts.insert(id.into(), count as u32);
        }
    }
    Ok(counts)
}

pub struct Request<'a> {
    pub kind: &'a str,
    pub service: Option<(&'a str, &'a str, &'a str)>,
    pub tool: Option<&'a str>,
    pub arguments: Option<&'a Value>,
    pub summary: &'a str,
    /// `service` requests only: the target is a platform-provided catalog entry.
    pub platform: bool,
}
impl std::fmt::Debug for Request<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AcknowledgementRequest { [REDACTED] }")
    }
}

pub async fn request(
    db: &Database,
    chat: &ChatAuthority,
    request: Request<'_>,
) -> AppResult<AssistantAcknowledgement> {
    Ok(request_tracked(db, chat, request).await?.0)
}

/// Find an operation-scope request owned by `owner`.
///
/// Callers use this before deciding whether an owner confirmation card is
/// applicable; keeping the lookup here preserves the acknowledgement service
/// boundary and its ownership filter.
pub async fn find_operation_request(
    db: &Database,
    owner: &str,
    request_id: &str,
    status: Option<&str>,
) -> AppResult<Option<AssistantAcknowledgement>> {
    let mut filter = doc! {
        "_id": request_id,
        "user_id": owner,
        "decider": "orchestrator",
        "kind": "operations",
    };
    if let Some(status) = status {
        filter.insert("status", status);
    }
    db.collection::<AssistantAcknowledgement>(ACKS)
        .find_one(filter)
        .await
        .map_err(AppError::from)
}

/// Create the same owner action card used by native machine tools, while
/// retaining a bounded typed payload for the graphical context editor.
pub async fn request_machine_context(
    db: &Database,
    chat: &ChatAuthority,
    action: crate::models::machine_access::HumanContextAction,
    summary: &str,
) -> AppResult<AssistantAcknowledgement> {
    let args = serde_json::json!({
        "agent": action.agent_id,
        "machine": action.node_id,
        "selection": action.selection,
        "source": "human_machine_settings"
    });
    let encoded = bson::to_bson(&action).map_err(|_| not_found())?;
    // Graphical machine-context requests are independently initiated from
    // Machines Settings; do not adopt the home thread's latest inbox turn or
    // bind to an unrelated active voice/automation turn.
    let app_origin = RequestOrigin {
        initiating_input_id: None,
        meta_contexts: Vec::new(),
        invocation_id: None,
        creation_turn_id: None,
        requested_turn_id: None,
        voice_request_id: None,
        trigger_run_id: None,
        routing: Some(crate::models::assistant_acknowledgement::CardRouting::NotInvolved),
    };
    let (row, _) = request_tracked_with_origin(
        db,
        chat,
        Request {
            kind: "action",
            service: None,
            tool: Some("nyxid__machine_capabilities"),
            arguments: Some(&args),
            summary,
            platform: false,
        },
        Some(action),
        None,
        None,
        Some(&app_origin),
        super::approval_service::ApprovalOptions::default(),
    )
    .await?;
    Ok(db
        .collection::<AssistantAcknowledgement>(ACKS)
        .find_one_and_update(
            doc! {"_id": &row.id, "status": "pending", "machine_context": {"$exists": false}},
            doc! {"$set": {"machine_context": encoded}},
        )
        .return_document(mongodb::options::ReturnDocument::After)
        .await?
        .unwrap_or(row))
}

/// Like [`request`], also reporting whether a new row was created (a pending
/// duplicate is returned as-is). Subagent requests are decided by the team's
/// orchestrator; action confirmations always belong to the user.
pub async fn request_tracked(
    db: &Database,
    chat: &ChatAuthority,
    request: Request<'_>,
) -> AppResult<(AssistantAcknowledgement, bool)> {
    request_tracked_with_machine_context(db, chat, request, None, None).await
}

/// Initiating identity retained by a durable authored-draft claim. Recovery
/// must not bind the original confirmation to a later voice or trigger turn.
#[derive(Clone)]
pub struct RequestOrigin {
    pub initiating_input_id: Option<String>,
    pub meta_contexts: Vec<crate::models::assistant_conversation::ChannelTurnContext>,
    pub invocation_id: Option<String>,
    pub requested_turn_id: Option<String>,
    pub creation_turn_id: Option<String>,
    pub voice_request_id: Option<String>,
    pub trigger_run_id: Option<String>,
    /// The original turn's NyxBot involvement, stored with the claim; a
    /// recovered card never reads the thread's current turn (issue #1883).
    pub routing: Option<crate::models::assistant_acknowledgement::CardRouting>,
}

/// Returned only to the transaction owner. Aborted attempts must never
/// publish either the activity binding or a creation milestone.
pub(crate) struct CardCommit {
    binding: Option<super::assistant_activity_decision::ActivityBinding>,
    pending: bool,
    created: bool,
}

impl CardCommit {
    pub(crate) fn publish_after_commit(self) {
        use crate::turn_trace::{Stage, current_milestone};
        if self.pending {
            current_milestone(if self.created {
                Stage::AcknowledgementCreated
            } else {
                Stage::AcknowledgementReused
            });
        }
        if let Some(binding) = self.binding {
            binding.publish_after_commit();
        }
    }
}

/// Insert or reuse a card in a caller-owned transaction. The caller must
/// commit its claim in this same transaction; this helper performs the usual
/// authority fence, deduplication and voice-confirmation bookkeeping.
/// Pass the initiating caller's approval capability separately from a recovered
/// origin's authority, which may now describe an unrelated active turn.
pub(crate) async fn request_in_session(
    db: &Database,
    chat: &ChatAuthority,
    request: Request<'_>,
    origin: Option<&RequestOrigin>,
    approval: super::approval_service::ApprovalOptions,
    session: &mut ClientSession,
) -> AppResult<(AssistantAcknowledgement, Option<CardCommit>)> {
    request_with_presentation_in_session(db, chat, request, origin, approval, session, None).await
}

pub(crate) async fn request_with_presentation_in_session(
    db: &Database,
    chat: &ChatAuthority,
    request: Request<'_>,
    origin: Option<&RequestOrigin>,
    approval: super::approval_service::ApprovalOptions,
    session: &mut ClientSession,
    presentation: Option<&crate::models::assistant_acknowledgement::CardPresentation>,
) -> AppResult<(AssistantAcknowledgement, Option<CardCommit>)> {
    let confirmation = if super::assistant_workspaces::setup::signed_card_tool(request.tool) {
        let link = matches!(
            request.tool,
            Some(
                super::assistant_workspaces::setup::cma::LINK
                    | super::assistant_workspaces::setup::ADD_COMPUTER
            )
        );
        let destructive = request.tool == Some(super::assistant_workspaces::setup::LEAVE)
            || (request.tool == Some(super::assistant_workspaces::setup::ACTION)
                && request.arguments.is_some_and(|args| {
                    args["operation"] == "archive" || args["target"]["restore"] == false
                }));
        Some(
            crate::models::assistant_acknowledgement::ActionConfirmation {
                presentation: presentation.cloned().map(Box::new),
                mandatory: None,
                key_request: None,
                workspace_label: None,
                workspace_message: None,
                workspace_request: None,
                image_publication: None,
                risk: if destructive { "destructive" } else { "change" }.into(),
                reason: if link { "delegation" } else { "access_mode" }.into(),
                access_mode: Some(effective_access_mode(db, chat).await?),
            },
        )
    } else {
        None
    };
    let candidate = prepare_request_candidate(db, chat, request, None, confirmation, None).await?;
    let (row, created, binding) =
        request_candidate_in_session(db, chat, &candidate, origin, approval, session).await?;
    let pending = row.status == "pending";
    Ok((
        row,
        Some(CardCommit {
            binding,
            pending,
            created,
        }),
    ))
}

async fn request_tracked_with_machine_context(
    db: &Database,
    chat: &ChatAuthority,
    request: Request<'_>,
    machine_context: Option<crate::models::machine_access::HumanContextAction>,
    confirmation: Option<crate::models::assistant_acknowledgement::ActionConfirmation>,
) -> AppResult<(AssistantAcknowledgement, bool)> {
    request_tracked_with_options(db, chat, request, machine_context, confirmation, None).await
}

async fn request_tracked_with_options(
    db: &Database,
    chat: &ChatAuthority,
    request: Request<'_>,
    machine_context: Option<crate::models::machine_access::HumanContextAction>,
    confirmation: Option<crate::models::assistant_acknowledgement::ActionConfirmation>,
    automation_update: Option<crate::models::assistant_acknowledgement::AutomationUpdateReview>,
) -> AppResult<(AssistantAcknowledgement, bool)> {
    request_tracked_with_origin(
        db,
        chat,
        request,
        machine_context,
        confirmation,
        automation_update,
        None,
        chat.approval_options(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn request_tracked_with_origin(
    db: &Database,
    chat: &ChatAuthority,
    request: Request<'_>,
    machine_context: Option<crate::models::machine_access::HumanContextAction>,
    confirmation: Option<crate::models::assistant_acknowledgement::ActionConfirmation>,
    automation_update: Option<crate::models::assistant_acknowledgement::AutomationUpdateReview>,
    origin: Option<&RequestOrigin>,
    approval: super::approval_service::ApprovalOptions,
) -> AppResult<(AssistantAcknowledgement, bool)> {
    expire(db, &chat.user_id, &chat.conversation_id).await?;
    let candidate = prepare_request_candidate(
        db,
        chat,
        request,
        machine_context,
        confirmation,
        automation_update,
    )
    .await?;
    let (audit_db, audit_chat) = (db.clone(), chat.clone());
    let db = db.clone();
    let chat = chat.clone();
    let origin = origin.cloned();
    let mut session = db.client().start_session().await?;
    let (row, created, binding) = session
        .start_transaction()
        .and_run2(async move |session| {
            let operation = Box::pin(request_candidate_in_session(
                &db,
                &chat,
                &candidate,
                origin.as_ref(),
                approval,
                session,
            ))
            .await;
            mutations::transaction_result(operation)
        })
        .await
        .map_err(mutations::map_transaction_error)?;
    CardCommit {
        binding,
        pending: row.status == "pending",
        created,
    }
    .publish_after_commit();
    if created && row.kind != "action" {
        audit_access_requested(&audit_db, &audit_chat, &row).await;
    }
    let row = audit_db.collection::<AssistantAcknowledgement>(ACKS)
        .find_one(doc! {"_id":&row.id,"user_id":&audit_chat.user_id,"conversation_id":&audit_chat.conversation_id,"api_key_id":&audit_chat.api_key_id})
        .await?.ok_or_else(not_found)?;
    Ok((row, created))
}

fn maintained_target<'a>(
    tool: Option<&str>,
    args: Option<&'a Value>,
    own_agent: &'a str,
) -> Option<&'a str> {
    let args = args?;
    match tool? {
        super::assistant_agent_learning_review::TOOL => args["agent_id"].as_str(),
        "nyxid__update_subagent"
        | "nyxid__destroy_subagent"
        | "nyxid__grant_subagent"
        | "nyxid__revoke_subagent"
        | "nyxid__set_guest_access"
        | "nyxid__set_agent_operations" => args["subagent"].as_str(),
        "nyxid__set_agent_skills"
        | "nyxid__connect_channel_bot"
        | "nyxid__link_channel_bot"
        | "nyxid__update_channel_chat" => args["agent"].as_str(),
        "nyxid__machine_capabilities" | "nyxid__remember" | "nyxid__forget" => {
            Some(args["agent"].as_str().unwrap_or(own_agent))
        }
        _ => None,
    }
    .filter(|id| uuid::Uuid::parse_str(id).is_ok())
}

async fn card_targets(
    db: &Database,
    tool: Option<&str>,
    arguments: Option<&Value>,
    own_agent: &str,
) -> AppResult<std::collections::BTreeMap<String, i64>> {
    use crate::models::nyxbot_channel::{
        COLLECTION_NAME as CHANNELS, THREADS_COLLECTION_NAME as THREADS,
    };
    let mut targets = std::collections::BTreeMap::new();
    let Some(args) = arguments else {
        return Ok(targets);
    };
    if let Some(id) = maintained_target(tool, Some(args), own_agent) {
        targets.insert(id.to_owned(), 0);
    }
    let channel_id = match tool {
        Some(
            "nyxid__link_channel_bot"
            | "nyxid__disconnect_channel_bot"
            | "nyxid__update_channel_access"
            | "nyxid__retry_channel_gateway",
        ) => args["channel_agent_id"].as_str().map(str::to_owned),
        Some("nyxid__update_channel_chat") => {
            let thread = db
                .collection::<bson::Document>(THREADS)
                .find_one(
                    doc! {"_id":args["chat_id"].as_str(),"record_scope":{"$ne":"platform_thread"}},
                )
                .projection(doc! {"channel_id":1,"agent_id":1})
                .await?;
            if let Some(id) = thread
                .as_ref()
                .and_then(|chat| chat.get_str("agent_id").ok())
            {
                targets.insert(id.to_owned(), 0);
            }
            thread.and_then(|chat| chat.get_str("channel_id").ok().map(str::to_owned))
        }
        _ => None,
    };
    if let Some(channel) = channel_id
        && let Some(binding) = db
            .collection::<bson::Document>(CHANNELS)
            .find_one(doc! {"_id":channel, "org_specialist.version":1})
            .projection(doc! {"agent_id":1})
            .await?
    {
        targets.insert(
            binding
                .get_str("agent_id")
                .map_err(|_| not_found())?
                .to_owned(),
            0,
        );
    }
    Ok(targets)
}

async fn fence_card_target(
    db: &Database,
    tx: &mut ClientSession,
    actor: &str,
    id: &str,
    expected: Option<(i64, i64)>,
) -> AppResult<Option<(i64, i64)>> {
    let Some(agent) = db
        .collection::<crate::models::assistant_agent::AssistantAgent>(
            crate::models::assistant_agent::COLLECTION_NAME,
        )
        .find_one(doc! {"_id":id,"user_id":{"$ne":actor},"kind":"specialist"})
        .session(&mut *tx)
        .await?
    else {
        return if expected.is_some() {
            Err(not_found())
        } else {
            Ok(None)
        };
    };
    if db
        .collection::<bson::Document>("users")
        .find_one(doc! {"_id":&agent.user_id,"user_type":"org"})
        .projection(doc! {"_id":1})
        .session(&mut *tx)
        .await?
        .is_none()
    {
        return if expected.is_some() {
            Err(not_found())
        } else {
            Ok(None)
        };
    }
    let eligibility =
        super::org_agent_service::fence_maintenance_revision(db, tx, actor, &agent).await?;
    let revisions = (agent.org_maintain_revision, eligibility);
    if expected.is_some_and(|rev| rev != revisions) {
        return Err(AppError::Forbidden(ORG_MAINTAINER_REQUIRED.into()));
    }
    Ok(Some(revisions))
}

async fn prepare_request_candidate(
    db: &Database,
    chat: &ChatAuthority,
    request: Request<'_>,
    machine_context: Option<crate::models::machine_access::HumanContextAction>,
    confirmation: Option<crate::models::assistant_acknowledgement::ActionConfirmation>,
    automation_update: Option<crate::models::assistant_acknowledgement::AutomationUpdateReview>,
) -> AppResult<AssistantAcknowledgement> {
    if chat.workspace_report()
        && !(request.kind == "action"
            && request
                .tool
                .is_some_and(super::guild::requester::goals::native)
            && super::guild::requester::live(db).await?)
    {
        return Err(AppError::ApprovalUnsupported);
    }
    if request.kind != "action" && !chat.is_orchestrator() && !chat.guest && !chat.involved() {
        use super::assistant_access_policy as policy;
        let area =
            if request.kind == "machine" && request.tool == Some("nyxid__machine_capabilities") {
                policy::AccessArea::MachineCapabilities
            } else {
                policy::AccessArea::from_scope(request.kind).unwrap_or(policy::AccessArea::Service)
            };
        audit_missing_access(db, chat, request.service.map(|(id, _, _)| id), area.scope()).await;
        let value = policy::missing_access(
            area,
            request.service.map(|(_, _, name)| name),
            &chat.agent_id,
            None,
        );
        return Err(policy::missing_access_error(&value));
    }
    let request_mode = super::assistant_settings_service::get(db, &chat.user_id)
        .await
        .map(|s| s.specialist_access_requests)
        .unwrap_or_default();
    if request.kind != "action" && !chat.access_request_allowed_with_mode(request_mode) {
        audit_access_request_denied(db, chat, request.service.map(|(id, _, _)| id), request.kind)
            .await;
        return Err(AppError::Forbidden(
            "access_request_denied: only NyxBot can request or grant access; report the need to NyxBot in your reply".into(),
        ));
    }
    if request.kind == "operations" {
        Box::pin(
            super::agent_operation_scope_service::require_configuration_enabled(db, &chat.user_id),
        )
        .await?;
    }
    let now = Utc::now();
    let orchestrated = !chat.is_orchestrator() && request.kind != "action";
    let candidate = AssistantAcknowledgement {
        meta_contexts: Vec::new(),
        eligibility_revision: 0,
        target_eligibility_revisions: Default::default(),
        org_maintenance_targets: if request.kind == "action" {
            Box::pin(card_targets(
                db,
                request.tool,
                request.arguments,
                &chat.agent_id,
            ))
            .await?
        } else {
            Default::default()
        },
        org_maintain_revision: 0,
        activity_execution: None,
        automation_work: if machine_context.is_some() {
            None
        } else {
            chat.automation_work.clone()
        },
        execution_task: if machine_context.is_some() {
            None
        } else {
            super::execution_permission_dispatch::tasks::child(chat)
        },
        connect_own: None,
        activity_id: if machine_context.is_some() {
            None
        } else {
            super::machine_activity_service::activity_id()
        },
        invocation_id: None,
        authored_skill: if request.tool == Some(super::assistant_agent_learning_review::TOOL) {
            request
                .arguments
                .and_then(|a| a.get("authored_skill"))
                .map(|value| serde_json::from_value(value.clone()).map_err(|_| not_found()))
                .transpose()?
        } else {
            None
        },
        automation_update: automation_update.filter(|_| request.kind == "action"),
        requested_skill_id: request
            .arguments
            .filter(|_| request.kind == "skills")
            .and_then(|args| args["skill"].as_str())
            .filter(|id| Uuid::parse_str(id).is_ok())
            .map(str::to_owned),
        skill_selection: if request.kind == "skills"
            && request
                .arguments
                .is_some_and(|args| args.get("skills").is_some())
        {
            let selection: super::agent_skill_service::Selection =
                serde_json::from_value(request.arguments.cloned().ok_or_else(not_found)?)
                    .map_err(|_| AppError::ValidationError("Invalid skill request".into()))?;
            super::agent_skill_service::validate(&selection)?;
            Some(selection)
        } else {
            None
        },
        operation_contract_digest: None,
        operation_selection: if request.kind == "operations" {
            Some(
                serde_json::from_value(request.arguments.cloned().ok_or_else(not_found)?).map_err(
                    |_| AppError::ValidationError("Invalid operation permission request".into()),
                )?,
            )
        } else {
            None
        },
        id: Uuid::new_v4().to_string(),
        conversation_id: chat.conversation_id.clone(),
        user_id: chat.user_id.clone(),
        api_key_id: chat.api_key_id.clone(),
        requester_agent_id: Some(chat.agent_id.clone()),
        confirmation: confirmation.filter(|_| request.kind == "action"),
        kind: request.kind.into(),
        service_id: request.service.map(|s| s.0.into()),
        service_slug: request.service.map(|s| s.1.into()),
        service_name: request.service.map(|s| s.2.into()),
        platform: request.platform,
        tool_name: request.tool.map(str::to_owned),
        arguments_digest: request.arguments.map(arguments_digest),
        summary: request.summary.into(),
        link: None,
        status: "pending".into(),
        requested_turn_id: None,
        creation_turn_id: None,
        voice_request_id: None,
        continuation_receipt_id: None,
        workspace_origin: None,
        trigger_run_id: None,
        created_at: now,
        decided_at: None,
        expires_at: now + Duration::seconds(PENDING_SECONDS),
        decider: if orchestrated { "orchestrator" } else { "user" }.into(),
        request_excerpt: None,
        decided_by: None,
        reason: None,
        machine_context,
        routing: None,
    };
    let mut candidate = candidate;
    // Bind the request to the compiled contract shown to its decider.
    if let (Some(selection), Some(service)) = (
        candidate.operation_selection.as_ref(),
        candidate.service_id.as_deref(),
    ) {
        let (digest, summary) = Box::pin(super::agent_operation_scope_service::selection_review(
            db,
            &chat.user_id,
            &chat.agent_id,
            service,
            selection.into(),
        ))
        .await?;
        candidate.summary = summary;
        candidate.operation_contract_digest = Some(digest);
    }
    Ok(candidate)
}

async fn request_candidate_in_session(
    db: &Database,
    chat: &ChatAuthority,
    candidate: &AssistantAcknowledgement,
    origin: Option<&RequestOrigin>,
    approval: super::approval_service::ApprovalOptions,
    session: &mut ClientSession,
) -> AppResult<(
    AssistantAcknowledgement,
    bool,
    Option<super::assistant_activity_decision::ActivityBinding>,
)> {
    let result = Box::pin(request_candidate_inner(
        db, chat, candidate, origin, approval, session,
    ))
    .await?;
    if result.0.status == "pending" {
        Box::pin(super::mcp_programs::bind_card(
            session,
            nyxid_programs::Reason::AcknowledgementRequired,
            &result.0.id,
            result.0.expires_at,
            false,
        ))
        .await?;
    }
    // A durable origin is validated in its own home. Its recovering caller
    // binds the MCP activity after commit using the caller's actual turn.
    let binding = if origin.is_some() {
        None
    } else if !result.0.meta_contexts.is_empty() {
        super::assistant_activity_decision::bind_meta_in_session(
            db,
            chat,
            "acknowledgement",
            &result.0.id,
            session,
        )
        .await?
    } else {
        super::assistant_activity_decision::bind(
            db,
            chat,
            "acknowledgement",
            &result.0.id,
            false,
            Some(session),
        )
        .await?;
        None
    };
    Ok((result.0, result.1, binding))
}

async fn request_candidate_inner(
    db: &Database,
    chat: &ChatAuthority,
    candidate: &AssistantAcknowledgement,
    origin: Option<&RequestOrigin>,
    approval: super::approval_service::ApprovalOptions,
    session: &mut ClientSession,
) -> AppResult<(AssistantAcknowledgement, bool)> {
    let now = candidate.created_at;
    let orchestrated = candidate.decider == "orchestrator";
    let (conversation, _, access) = Box::pin(fence(db, chat, session)).await?;
    let selected = source::select(db, session, chat, &conversation, origin, orchestrated).await?;
    source::fence_selection(db, session, &selected).await?;
    if access
        .as_ref()
        .and_then(|a| a.channel())
        .is_some_and(|c| c.execution().guest)
    {
        return Err(AppError::Forbidden(
            "Organization channel guests cannot request approvals".into(),
        ));
    }
    // Covers every permission kind, including machine/skill/scope
    // requests and internal callers without an auth snapshot.
    // Reuse the access already resolved or reused by the fence.
    if access.as_ref().is_some_and(|a| {
        !a.can_maintain() && (orchestrated || (candidate.kind != "action" && a.shared().is_none()))
    }) {
        return Err(AppError::Forbidden(ORG_MAINTAINER_REQUIRED.into()));
    }
    if candidate.kind != "action" && origin.is_none() {
        super::assistant_access_policy::require_same_live_turn(chat, &conversation)?;
    }
    let routing = match origin {
        Some(origin) => origin.routing.clone(),
        None => Some(super::assistant_access_policy::routing_for(
            chat,
            &conversation,
        )),
    };
    // The owner may have allowed the request after the handler's
    // preflight. Check again under the same conversation fence
    // that serializes this insert with the decision transaction.
    if candidate.kind == "skills"
        && let Some(existing) = db
            .collection::<AssistantAcknowledgement>(ACKS)
            .find_one(allowed_skill_filter(
                chat,
                routing.as_ref(),
                candidate.arguments_digest.clone(),
                now,
            ))
            .sort(doc! {"decided_at": -1})
            .session(&mut *session)
            .await?
    {
        return Ok((existing, false));
    }
    approval.require_request_support()?;
    let mut row = candidate.clone();
    row.routing = routing;
    if origin.is_none() && row.decider == "user" && conversation.guild_run_id.is_none() {
        // Capture only a live, eligible source. Unrelated services can still
        // ask for approval when workspace access is unavailable.
        row.workspace_origin = Box::pin(super::guild::requester::goals::decision::capture(
            db,
            chat,
            &conversation,
            None,
        ))
        .await;
        if row
            .tool_name
            .as_deref()
            .is_some_and(super::guild::requester::goals::native)
            && row.workspace_origin.is_none()
        {
            return Err(AppError::AssistantTurnRequired);
        }
    }
    row.meta_contexts = selected.contexts;
    row.eligibility_revision = access.as_ref().map_or(0, |a| a.eligibility_revision());
    row.org_maintain_revision = access.as_ref().map_or(0, |a| a.maintain_revision());
    row.org_maintenance_targets.clear();
    for id in candidate.org_maintenance_targets.keys() {
        if conversation.owns_agent(id) {
            continue;
        }
        if let Some(revision) =
            Box::pin(fence_card_target(db, session, &chat.user_id, id, None)).await?
        {
            row.org_maintenance_targets.insert(id.clone(), revision.0);
            if revision.1 != 0 {
                row.target_eligibility_revisions
                    .insert(id.clone(), revision.1);
            }
        }
    }
    row.invocation_id = origin
        .map(|o| o.invocation_id.clone())
        .unwrap_or_else(|| chat.invocation_id.clone());
    if row.invocation_id.is_some() {
        if origin.is_none() {
            super::assistant_access_policy::require_same_live_turn(chat, &conversation)?;
        }
        if !super::assistant_invocation_service::fence_in_session(
            db,
            session,
            &chat.user_id,
            row.invocation_id.as_deref(),
        )
        .await?
        {
            return Err(AppError::AssistantTurnRequired);
        }
    }
    row.creation_turn_id = selected.creation_turn_id;
    row.requested_turn_id = selected.requested_turn_id;
    row.voice_request_id = origin
        .map(|origin| origin.voice_request_id.clone())
        .unwrap_or_else(|| {
            conversation
                .active_turn
                .as_ref()
                .and_then(|turn| turn.voice_request_id.clone())
        });
    row.trigger_run_id = origin
        .map(|origin| origin.trigger_run_id.clone())
        .unwrap_or_else(|| {
            conversation
                .active_turn
                .as_ref()
                .and_then(|turn| turn.trigger_run_id.clone())
        });
    if row.decider == "orchestrator" {
        row.request_excerpt = selected.excerpt;
    }
    // A pending or denied duplicate is reused only when the same decider
    // would see it with the same NyxBot routing: work assigned from two
    // NyxBot threads, or direct work after an assignment, gets its own card.
    let mut pending_clause = doc! {
        "status": "pending",
        "expires_at": {"$gt": bson::DateTime::from_chrono(now)},
    };
    if let Some(review) = row.automation_update.as_ref() {
        pending_clause.insert(
            "automation_update.base_state_digest",
            &review.base_state_digest,
        );
        pending_clause.insert(
            "automation_update.proposed_agent_id",
            review
                .proposed_agent_id
                .as_deref()
                .map(bson::Bson::from)
                .unwrap_or(bson::Bson::Null),
        );
    }
    let mut filter = doc! {"conversation_id": &chat.conversation_id,
    "user_id": &chat.user_id, "api_key_id": &chat.api_key_id, "kind": &row.kind,
    "service_id": &row.service_id, "tool_name": &row.tool_name,
    "arguments_digest": &row.arguments_digest,
    "invocation_id": &row.invocation_id,
    "decider": &row.decider, "routing": routing_bson(row.routing.as_ref())};
    if row
        .tool_name
        .as_deref()
        .is_some_and(super::guild::requester::goals::native)
    {
        filter.insert(
            "workspace_origin",
            bson::to_bson(&row.workspace_origin).map_err(|_| not_found())?,
        );
    }
    if row.machine_context.is_some() {
        // Explicit human machine-context requests reuse only a still-pending
        // card; a denied or expired request can always be retried while
        // selection is still required.
        filter.extend(pending_clause);
    } else {
        filter.insert(
            "$or",
            bson::bson!([
                pending_clause,
                {"status": "denied", "requested_turn_id": &row.requested_turn_id}
            ]),
        );
    }
    if row.meta_contexts.is_empty() {
        filter.insert("meta_contexts.0", doc! {"$exists":false});
    } else {
        filter.insert(
            "meta_contexts",
            bson::to_bson(&row.meta_contexts)
                .map_err(|_| super::channel_meta_service::grants::incomplete())?,
        );
    }
    if !row.target_eligibility_revisions.is_empty() {
        filter.insert(
            "target_eligibility_revisions",
            bson::to_bson(&row.target_eligibility_revisions).map_err(|_| not_found())?,
        );
    }
    if row.eligibility_revision != 0 {
        filter.insert("eligibility_revision", row.eligibility_revision);
    }
    if !row.org_maintenance_targets.is_empty() {
        filter.insert(
            "org_maintenance_targets",
            bson::to_bson(&row.org_maintenance_targets).map_err(|_| not_found())?,
        );
    }
    if row.kind != "action" && row.org_maintain_revision != 0 {
        filter.insert("org_maintain_revision", row.org_maintain_revision);
    }
    // A valid allowed action can be reused only by explicitly presenting its id.
    if let Some(mut existing) = db
        .collection::<AssistantAcknowledgement>(ACKS)
        .find_one(filter)
        .sort(doc! {"created_at": -1})
        .session(&mut *session)
        .await?
    {
        // A pending text card may be encountered again from voice.
        // Keep its digest/expiry/initiating identity, and attach the
        // server continuation before returning that same record.
        if existing.status == "pending"
            && existing.voice_request_id.is_none()
            && row.voice_request_id.is_some()
            && row.decider == "user"
        {
            existing.voice_request_id = row.voice_request_id.clone();
            db.collection::<AssistantAcknowledgement>(ACKS)
                .replace_one(doc! {"_id":&existing.id}, &existing)
                .session(&mut *session)
                .await?;
            super::assistant_voice::await_confirmation(db, &existing, session).await?;
        }
        return Ok((existing, false));
    }
    if conversation.guild_run_id.is_some() {
        if chat.guild.is_none() {
            return Err(AppError::AssistantTurnRequired);
        }
        Box::pin(super::guild::worker::authorization::request(
            db, session, chat, &mut row,
        ))
        .await?;
    }
    db.collection::<AssistantAcknowledgement>(ACKS)
        .insert_one(&row)
        .session(&mut *session)
        .await?;
    if chat
        .org_agent_access
        .as_ref()
        .is_some_and(|a| a.workspace().is_some())
    {
        return Ok((row, true));
    }
    Box::pin(
        super::assistant_notification_service::record_card_pending_in_session(
            db,
            session,
            &row,
            &conversation,
        ),
    )
    .await?;
    super::assistant_voice::await_confirmation(db, &row, session).await?;
    Ok((row, true))
}

/// An advisory skill approval remains pending attachment across later turns.
pub const SKILL_REQUEST_ALLOW_WINDOW_HOURS: i64 = 24;

/// The stored form of a card routing in a query (`null` matches rows
/// written before the field existed).
fn routing_bson(
    routing: Option<&crate::models::assistant_acknowledgement::CardRouting>,
) -> bson::Bson {
    routing
        .and_then(|routing| bson::to_bson(routing).ok())
        .unwrap_or(bson::Bson::Null)
}

/// An advisory allow is reused only within the same conversation *and* the
/// same NyxBot routing: an allow obtained for assigned work never answers a
/// later direct request, and vice versa.
fn allowed_skill_filter(
    chat: &ChatAuthority,
    routing: Option<&crate::models::assistant_acknowledgement::CardRouting>,
    digest: Option<String>,
    now: DateTime<Utc>,
) -> bson::Document {
    doc! {"conversation_id": &chat.conversation_id,
    "user_id": &chat.user_id, "api_key_id": &chat.api_key_id,
    "kind": "skills", "status": "allowed", "arguments_digest": digest,
    "invocation_id": &chat.invocation_id,
    "routing": routing_bson(routing),
    "decided_at": {"$gt": bson::DateTime::from_chrono(now - Duration::hours(SKILL_REQUEST_ALLOW_WINDOW_HOURS))}}
}

pub fn allowed_skill_result(row: &AssistantAcknowledgement) -> Value {
    json!({"status":"allowed_pending_attachment", "request_id":row.id,
        "instructions":"This request was already allowed. The exact version is resolved and attached under the governing permission mode (automatic in Full access, otherwise an owner card). Do not call request_agent_skills again for this request. Continue without it and check nyxid__get_agent_skills later."})
}

pub async fn allowed_skill_request(
    db: &Database,
    chat: &ChatAuthority,
    arguments: &Value,
) -> AppResult<Option<Value>> {
    if !chat.involved() {
        return Ok(None);
    }
    let conversation =
        super::assistant_nyxagent::get(db, &chat.user_id, &chat.conversation_id).await?;
    if !super::assistant_access_policy::same_live_turn(chat, &conversation, Utc::now()) {
        return Ok(None);
    }
    let routing = super::assistant_access_policy::routing_for(chat, &conversation);
    let row = db
        .collection::<AssistantAcknowledgement>(ACKS)
        .find_one(allowed_skill_filter(
            chat,
            Some(&routing),
            Some(arguments_digest(arguments)),
            Utc::now(),
        ))
        .sort(doc! {"decided_at": -1})
        .await?;
    Ok(row.as_ref().map(allowed_skill_result))
}

/// Record a permission request that the policy allowed to be raised: who
/// asked, for what, and who decides it. Metadata only, like the denial.
async fn audit_access_requested(
    db: &Database,
    chat: &ChatAuthority,
    row: &AssistantAcknowledgement,
) {
    let _ = audit_service::log_actor_event(
        db.clone(),
        &audit_service::AuditActor {
            user_id: chat.user_id.clone(),
            ip_address: None,
            user_agent: None,
            api_key_id: Some(chat.api_key_id.clone()),
            api_key_name: None,
        },
        "assistant_access_requested",
        Some(
            json!({"requester_agent": chat.agent_id, "thread": chat.conversation_id,
            "key": chat.api_key_id, "acknowledgement_id": row.id,
            "target": row.service_id, "scope": row.kind, "decider": row.decider,
            "routing": row.routing.as_ref().map(|routing| match routing {
                crate::models::assistant_acknowledgement::CardRouting::Assigned { .. } => "assigned",
                crate::models::assistant_acknowledgement::CardRouting::GroupWithNyxbot { .. } => "group_with_nyxbot",
                crate::models::assistant_acknowledgement::CardRouting::NotInvolved => "not_involved",
            }),
            "decision": "pending"}),
        ),
    )
    .await;
}

/// A failed check or creation must never imply that a review card exists.
pub fn unavailable() -> Value {
    json!({"error":"acknowledgement_unavailable","code":"acknowledgement_unavailable",
        "status":"unavailable","message":"The confirmation could not be created or checked. No waiting card is confirmed. Ask the owner before retrying.",
        "instructions":"Do not tell the owner a card is waiting. Report that confirmation is unavailable."})
}

/// Presentation only; never grants authority or consumes a card. Lazy expiry
/// must also apply before history has persisted the terminal status.
pub fn presentation_status(row: &AssistantAcknowledgement) -> &str {
    if row.decided_by.as_deref() != Some("access_mode")
        && (row.status == "pending" || (row.status == "allowed" && row.kind == "action"))
        && row.expires_at <= Utc::now()
    {
        "expired"
    } else {
        row.status.as_str()
    }
}

pub fn refusal(row: &AssistantAcknowledgement) -> Value {
    let status = presentation_status(row);
    if status == "pending" {
        super::service_tool_outcome::pending_decision(
            "acknowledgement_required",
            &row.id,
            row.expires_at,
        );
    }
    let review_path = super::assistant_links::AssistantPage::ReviewCard {
        conversation: &row.conversation_id,
        card: &row.id,
    }
    .path();
    let terminal = match status {
        "pending" | "denied" => None,
        "expired" => Some((
            "acknowledgement_expired",
            "The approval request expired. Ask the owner before requesting a new confirmation; the old card cannot be allowed.",
        )),
        "allowed" => Some((
            "acknowledgement_allowed",
            "This request was already allowed. Do not ask the owner to approve it again. Resume only through the original operation and its existing one-use checks.",
        )),
        "used" => Some((
            "acknowledgement_used",
            "This confirmation was already used. Do not ask the owner to allow it again or repeat the action.",
        )),
        _ => Some((
            "acknowledgement_unavailable",
            "This confirmation is unavailable. No pending card can be confirmed; ask the owner before requesting a new one.",
        )),
    };
    if let Some((code, message)) = terminal {
        return json!({"error":code,"code":code,"status":status,
            "kind":row.kind,"acknowledgement_id":row.id,"conversation_id":row.conversation_id,
            "review_path":review_path,"summary":row.summary,"decider":row.decider,
            "message":message,"instructions":message});
    }
    let denied = status == "denied";
    let mut instructions: String = if row.decider == "orchestrator" {
        if denied {
            "Your orchestrator denied this request. Do not retry it; report what you \
            could do without it."
                .into()
        } else {
            "This pending request is for your orchestrator to decide. Its owner-review location is review_path. End your turn now with a \
            one-line note about what you are waiting for; NyxID resumes you with the \
            decision."
                .into()
        }
    } else if denied {
        "The user denied this request. Do not retry or request another \
                card unless the user explicitly asks again in a later message."
            .into()
    } else if row.authored_skill.is_some() {
        "End your turn. The review card is in the NyxID app conversation. If the owner is in a chat app or group, or cannot find the card, send review_url as a full URL. Only the card, after reviewing all files, approves publication; a chat reply such as allow never approves. NyxID publishes and pins after approval without a tool retry.".into()
    } else if row.voice_request_id.is_some() {
        "NyxID is awaiting the owner's confirmation of this exact action. End this turn; \
        the voice coordinator reads the server summary and handles the owner's decision. \
        Never infer approval or confirm it yourself; NyxID resumes the task after a decision."
            .into()
    } else {
        match row.kind.as_str() {
            "service" => format!(
                "Ask the owner to review access to {} at review_path, then retry.",
                row.service_name.as_deref().unwrap_or("this service")
            ),
            "account" => {
                "Ask the owner to review account management at review_path, then retry.".into()
            }
            _ => format!(
                "Send review_path so the owner can open this exact confirmation, then retry with \
                acknowledgement_id. Never confirm it yourself. Where no card can be shown (a \
                chat app or a group chat), ask them to reply \"yes {code}\" to confirm or \
                \"no {code}\" to cancel.",
                code = confirm_code(&row.id)
            ),
        }
    };
    if row.kind == "action" && row.authored_skill.is_none() {
        instructions.push_str(ACTION_STATE_GUIDANCE);
    }
    let mut value = json!({"error": if denied {"acknowledgement_denied"} else {"acknowledgement_required"},
        "kind": row.kind, "acknowledgement_id": row.id, "service_slug": row.service_slug,
        "service_name": row.service_name, "summary": row.summary, "decider": row.decider,
        "instructions": instructions,
        "code": if denied {"acknowledgement_denied"} else {"acknowledgement_required"},
        "status":status,"conversation_id":row.conversation_id,"review_path":review_path,
        "message": if denied {"The request was denied; no approval is waiting."} else {"A pending request is available at review_path. This does not confirm that the owner has seen it."},
        "expires_at":row.expires_at});
    if row.kind == "action"
        && !denied
        && row.voice_request_id.is_none()
        && row.authored_skill.is_none()
    {
        value["confirm_phrase"] = json!(format!("yes {}", confirm_code(&row.id)));
    }
    value
}

pub fn refusal_with_frontend(row: &AssistantAcknowledgement, frontend: &str) -> Value {
    let mut value = refusal(row);
    value["review_url"] = json!(
        super::assistant_links::AssistantPage::ReviewCard {
            conversation: &row.conversation_id,
            card: &row.id,
        }
        .url(frontend)
    );
    value
}

/// A short code the owner quotes to confirm one specific card by reply.
pub fn confirm_code(id: &str) -> String {
    let hex: String = id.chars().filter(char::is_ascii_hexdigit).take(6).collect();
    format!(
        "{:04}",
        u32::from_str_radix(&hex, 16).unwrap_or_default() % 10_000
    )
}

/// A plain confirmation reply: yes/no, optionally followed by a card code.
pub fn parse_reply(text: &str) -> Option<(bool, Option<String>)> {
    let normalized = text
        .trim()
        .trim_end_matches(['.', '!', '。', '！'])
        .trim()
        .to_lowercase();
    let (head, code) = match normalized.rsplit_once(char::is_whitespace) {
        Some((head, code)) if code.len() == 4 && code.bytes().all(|b| b.is_ascii_digit()) => {
            (head.trim().to_owned(), Some(code.to_owned()))
        }
        _ => (normalized.clone(), None),
    };
    let allow = match head.as_str() {
        "yes" | "y" | "yes please" | "confirm" | "confirmed" | "allow" | "approve" | "ok"
        | "okay" | "go ahead" | "do it" | "是" | "是的" | "确认" | "好" | "好的" | "可以" => {
            true
        }
        "no" | "n" | "deny" | "cancel" | "stop" | "reject" | "don't" | "do not" | "否" | "不"
        | "不要" | "取消" => false,
        _ => return None,
    };
    Some((allow, code))
}

/// Decide the owner's action card a reply answers, from a chat app or group
/// where no card can be shown. A quoted code picks that card; a plain yes/no
/// applies only when exactly one card was raised since `since` (the owner's
/// previous message), so an answer to another question never confirms a
/// stale card.
pub async fn decide_reply(
    db: &Database,
    owner: &str,
    conversation_ids: &[String],
    text: &str,
    since: Option<DateTime<Utc>>,
) -> AppResult<Option<AssistantAcknowledgement>> {
    let Some((allow, code)) = parse_reply(text) else {
        return Ok(None);
    };
    if conversation_ids.is_empty() {
        return Ok(None);
    }
    let now = Utc::now();
    let pending: Vec<AssistantAcknowledgement> = db
        .collection::<AssistantAcknowledgement>(ACKS)
        .find(
            doc! {"user_id": owner, "conversation_id": {"$in": conversation_ids},
            "kind": "action", "status": "pending", "decider": "user",
            "authored_skill": bson::Bson::Null,
            "expires_at": {"$gt": bson::DateTime::from_chrono(now)}},
        )
        .await?
        .try_collect()
        .await?;
    let chosen = choose_reply(pending, code.as_deref(), since);
    let Some(ack) = chosen else {
        return Ok(None);
    };
    decide(db, owner, &ack.conversation_id, &ack.id, allow)
        .await
        .map(Some)
}

fn choose_reply(
    pending: Vec<AssistantAcknowledgement>,
    code: Option<&str>,
    since: Option<DateTime<Utc>>,
) -> Option<AssistantAcknowledgement> {
    let mut matches = pending.into_iter().filter(|ack| {
        mandatory_confirmation(ack).is_none()
            && !super::assistant_workspaces::setup::signed_card_tool(ack.tool_name.as_deref())
            && ack.machine_context.is_none()
            && match code {
                Some(code) => confirm_code(&ack.id) == code,
                None => since.is_none_or(|since| ack.created_at > since),
            }
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

/// Select a pending reply without mutating it. Platform callers validate
/// issuing provenance and claim their receipt before deciding this exact row.
pub(crate) async fn select_reply_in_session(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    conversation_ids: &[String],
    text: &str,
    since: Option<DateTime<Utc>>,
) -> AppResult<Option<(AssistantAcknowledgement, bool)>> {
    let Some((allow, code)) = parse_reply(text) else {
        return Ok(None);
    };
    if conversation_ids.is_empty() {
        return Ok(None);
    }
    let mut cursor = db.collection::<AssistantAcknowledgement>(ACKS).find(doc! {
        "user_id": owner, "conversation_id": {"$in": conversation_ids},
        "kind": "action", "status": "pending", "decider": "user", "authored_skill": bson::Bson::Null,
        "expires_at": {"$gt": bson::DateTime::now()},
    }).session(&mut *session).await?;
    let pending: Vec<AssistantAcknowledgement> = cursor.stream(&mut *session).try_collect().await?;
    let Some(ack) = choose_reply(pending, code.as_deref(), since) else {
        return Ok(None);
    };
    Ok(Some((ack, allow)))
}

/// Ordinary callers retain the shared selector and decision body.
pub(crate) async fn decide_reply_in_session(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    conversation_ids: &[String],
    text: &str,
    since: Option<DateTime<Utc>>,
) -> AppResult<Option<AssistantAcknowledgement>> {
    let Some((ack, allow)) =
        select_reply_in_session(db, session, owner, conversation_ids, text, since).await?
    else {
        return Ok(None);
    };
    decide_in_session(
        db,
        session,
        owner,
        Some(&ack.conversation_id),
        &ack.id,
        allow,
        Decider::User,
        None,
        None,
    )
    .await
    .map(Some)
}

/// Gate a subagent's service call. Orchestrators have full account authority and are
/// never gated. `platform` targets are catalog entries reached through NyxID's
/// platform credential; they are granted on `allowed_platform_service_ids`.
/// Returns the refusal and, when a new request was created, its row so the
/// caller can notify the orchestrator.
pub async fn service_gate(
    db: &Database,
    chat: &ChatAuthority,
    id: &str,
    slug: &str,
    name: &str,
    platform: bool,
) -> AppResult<Option<(Value, Option<AssistantAcknowledgement>)>> {
    if chat.is_orchestrator() {
        // NyxBot holds every service; other people get none of them.
        if chat.guest {
            return Ok(Some((orchestrator_guest_refusal(), None)));
        }
        return Ok(None);
    }
    let key = key_service::get_api_key(db, &chat.user_id, &chat.api_key_id).await?;
    let mut access = chat.org_agent_access.clone();
    let granted = if platform {
        key.allowed_platform_service_ids
            .iter()
            .any(|allowed| allowed == id)
    } else {
        // This authority check already needed live access. Retain a newly
        // resolved snapshot for the ungranted path and its card transaction.
        access = if let Some(snapshot) = access {
            Some(snapshot)
        } else {
            // A personal shared-agent key carries the owner and agent binding,
            // so resolve it from the exact credential rather than the
            // owner-only key lookup (which has no conversation key to load).
            super::org_agent_service::resolve_credential_access(db, &key).await?
        };
        key_service::effective_allowed_service_ids_with_access(db, &key, access.as_deref())
            .await?
            .iter()
            .any(|allowed| allowed == id)
    };
    if granted {
        return Ok(None);
    }
    // A guest never widens what the agent may use: no permission request.
    if chat.guest {
        return Ok(Some((guest_refusal(), None)));
    }
    if !chat.involved() {
        audit_missing_access(db, chat, Some(id), "service").await;
        return Ok(Some((
            super::assistant_access_policy::missing_access(
                super::assistant_access_policy::AccessArea::Service,
                Some(name),
                &chat.agent_id,
                None,
            ),
            None,
        )));
    }
    let routed = super::assistant_settings_service::get(db, &chat.user_id)
        .await
        .map(|s| chat.access_request_allowed_with_mode(s.specialist_access_requests))
        .unwrap_or(false);
    if !routed {
        audit_access_request_denied(db, chat, Some(id), "service").await;
        return Ok(Some((access_request_denied(), None)));
    }
    if access.is_none() {
        access = super::org_agent_service::resolve_credential_access(db, &key).await?;
    }
    if access.as_ref().is_some_and(|a| !a.can_maintain()) {
        return Ok(Some((organization_agent_refusal(), None)));
    }
    let mut request_chat = chat.clone();
    request_chat.org_agent_access = access;
    let summary = if platform {
        format!("Use {name} (NyxID platform credential)")
    } else {
        format!("Use {name}")
    };
    let (row, created) = request_tracked(
        db,
        &request_chat,
        Request {
            kind: "service",
            service: Some((id, slug, name)),
            tool: None,
            arguments: None,
            summary: &summary,
            platform,
        },
    )
    .await?;
    let value = refusal(&row);
    Ok(Some((value, created.then_some(row))))
}

/// Gate a subagent's account tool. Subagents reach only read-only tools, and
/// only with an `account_read` grant.
pub async fn account_gate(
    db: &Database,
    chat: &ChatAuthority,
) -> AppResult<Option<(Value, Option<AssistantAcknowledgement>)>> {
    if chat.is_orchestrator() {
        return Ok(None);
    }
    let key = key_service::get_api_key(db, &chat.user_id, &chat.api_key_id).await?;
    if key
        .scopes
        .split_whitespace()
        .any(|scope| scope == ASSISTANT_ACCOUNT_SCOPE)
    {
        return Ok(None);
    }
    if chat.guest {
        return Ok(Some((guest_refusal(), None)));
    }
    if !chat.involved() {
        audit_missing_access(db, chat, None, "account").await;
        return Ok(Some((
            super::assistant_access_policy::missing_access(
                super::assistant_access_policy::AccessArea::Account,
                None,
                &chat.agent_id,
                None,
            ),
            None,
        )));
    }
    let routed = super::assistant_settings_service::get(db, &chat.user_id)
        .await
        .map(|s| chat.access_request_allowed_with_mode(s.specialist_access_requests))
        .unwrap_or(false);
    if !routed {
        audit_access_request_denied(db, chat, None, "account").await;
        return Ok(Some((access_request_denied(), None)));
    }
    let access = match &chat.org_agent_access {
        Some(access) => Some(access.clone()),
        None => super::org_agent_service::resolve_credential_access(db, &key).await?,
    };
    if access.as_ref().is_some_and(|a| !a.can_maintain()) {
        return Ok(Some((organization_agent_refusal(), None)));
    }
    let mut request_chat = chat.clone();
    request_chat.org_agent_access = access;
    let (row, created) = request_tracked(
        db,
        &request_chat,
        Request {
            kind: "account",
            service: None,
            tool: None,
            arguments: None,
            summary: "Read the NyxID account (keys, channel bots, services, nodes, approvals)",
            platform: false,
        },
    )
    .await?;
    let value = refusal(&row);
    Ok(Some((value, created.then_some(row))))
}

/// Who decides a card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decider {
    /// The owner, from the card's own conversation.
    User,
    /// The owner's NyxBot deciding a specialist's request.
    Nyxbot,
    /// NyxBot has consumed an owner action card bound to this exact decision.
    NyxbotOwnerConfirmed,
}

/// Decide a card as the owner from its own conversation.
pub async fn decide(
    db: &Database,
    user: &str,
    conversation: &str,
    id: &str,
    allow: bool,
) -> AppResult<AssistantAcknowledgement> {
    Box::pin(decide_as(
        db,
        user,
        Some(conversation),
        id,
        allow,
        Decider::User,
        None,
    ))
    .await
}

/// Decide a card. The owner decides from the card's conversation; the owner's
/// NyxBot decides only NyxBot-routed specialist requests. A specialist grant is
/// also written to the agent's durable grants so every thread keeps it.
pub async fn decide_as(
    db: &Database,
    user: &str,
    conversation: Option<&str>,
    id: &str,
    allow: bool,
    decider: Decider,
    reason: Option<&str>,
) -> AppResult<AssistantAcknowledgement> {
    decide_with_voice(db, user, conversation, id, allow, decider, reason, None).await
}

/// The decision and its durable continuation effects join the caller's
/// transaction. Personal transport callers must fence live binding authority,
/// receipt ownership and authenticated control eligibility before calling.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn decide_in_session(
    db: &Database,
    session: &mut ClientSession,
    user: &str,
    conversation: Option<&str>,
    id: &str,
    allow: bool,
    decider: Decider,
    reason: Option<&str>,
    voice: Option<&super::voice::confirmation::DecisionFence>,
) -> AppResult<AssistantAcknowledgement> {
    decide_inner(
        db,
        session,
        user,
        conversation,
        id,
        allow,
        decider,
        reason,
        voice,
        DecisionSource::Ordinary,
    )
    .await
}

// The owner decision consumes the card. A model retry can never redeem it.
pub(crate) async fn claim_workspace_card(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    conversation: &str,
    id: &str,
    expected: &str,
) -> AppResult<()> {
    let row = Box::pin(decide_inner(
        db,
        session,
        owner,
        Some(conversation),
        id,
        true,
        Decider::User,
        None,
        None,
        DecisionSource::Workspace,
    ))
    .await?;
    if row.arguments_digest.as_deref() != Some(expected) || row.status != "allowed" {
        return Err(not_found());
    }
    let used = db
        .collection::<bson::Document>(ACKS)
        .update_one(
            doc! {"_id":id,"user_id":owner,"status":"allowed"},
            doc! {"$set":{"status":"used"}},
        )
        .session(&mut *session)
        .await?;
    if used.modified_count != 1 {
        return Err(not_found());
    }
    Ok(())
}

enum DecisionSource {
    Ordinary,
    Workspace,
    CmaCreation,
}

pub(crate) async fn approve_cma_creation(
    db: &Database,
    actor: &super::audit_service::AuditActor,
    conversation: &str,
    id: &str,
    approval: &super::oauth_app_consent::Approval,
) -> AppResult<AssistantAcknowledgement> {
    super::transaction_service::run_db_only(
        db,
        &(db, actor, conversation, id, approval),
        |tx, &(db, actor, conversation, id, approval)| {
            Box::pin(async move {
                let row = Box::pin(decide_inner(
                    db,
                    tx,
                    &actor.user_id,
                    Some(conversation),
                    id,
                    true,
                    Decider::User,
                    None,
                    None,
                    DecisionSource::CmaCreation,
                ))
                .await?;
                approval.commit(db, tx, actor).await?;
                Ok(row)
            })
        },
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn decide_inner(
    db: &Database,
    session: &mut ClientSession,
    user: &str,
    conversation: Option<&str>,
    id: &str,
    allow: bool,
    decider: Decider,
    reason: Option<&str>,
    voice: Option<&super::voice::confirmation::DecisionFence>,
    source: DecisionSource,
) -> AppResult<AssistantAcknowledgement> {
    let by_nyxbot = decider != Decider::User;
    let allow_operation_widening = matches!(decider, Decider::User | Decider::NyxbotOwnerConfirmed);
    let reason = reason.map(|reason| super::assistant_nyxagent::excerpt(reason, 300));
    let collection = db.collection::<AssistantAcknowledgement>(ACKS);
    let mut filter = doc! {"_id": id, "user_id": user};
    if let Some(conversation) = conversation {
        filter.insert("conversation_id", conversation);
    }
    if by_nyxbot {
        filter.insert("decider", "orchestrator");
    }
    let mut row = collection
        .find_one(filter.clone())
        .session(&mut *session)
        .await?
        .ok_or_else(not_found)?;
    if allow
        && matches!(source, DecisionSource::Workspace)
            != super::assistant_workspaces::setup::signed_card_tool(row.tool_name.as_deref())
    {
        return Err(AppError::Forbidden(
            "Review this action on the workspace card".into(),
        ));
    }
    if allow
        && matches!(source, DecisionSource::CmaCreation)
            != (mandatory_confirmation(&row)
                == Some(
                    crate::models::assistant_acknowledgement::MandatoryConfirmation::CmaCreation,
                ))
    {
        return Err(AppError::Forbidden(
            "Review CMA access on the creation card".into(),
        ));
    }
    if mandatory_confirmation(&row).is_some() && (voice.is_some() || by_nyxbot) {
        return Err(AppError::Forbidden(
            "Review the complete request on its owner card".into(),
        ));
    }
    if row.machine_context.is_some() && (voice.is_some() || by_nyxbot) {
        return Err(AppError::Forbidden(
            "Review the machine workspace request on its owner card".into(),
        ));
    }
    if row.authored_skill.is_some() && (voice.is_some() || by_nyxbot) {
        return Err(AppError::Forbidden(
            "Review the complete skill draft on its owner card".into(),
        ));
    }
    for (target, revision) in &row.org_maintenance_targets {
        Box::pin(fence_card_target(
            db,
            session,
            user,
            target,
            Some((
                *revision,
                row.target_eligibility_revisions
                    .get(target)
                    .copied()
                    .unwrap_or(0),
            )),
        ))
        .await?;
    }
    if let Some(voice) = voice {
        super::voice::confirmation::fence_decision(db, session, &row, voice).await?;
    }
    if row.status != "pending" || row.expires_at <= Utc::now() {
        return Err(AppError::Conflict(
            "Acknowledgement is no longer pending".into(),
        ));
    }
    if allow
        && let Some(review) = row.automation_update.as_ref()
        && !automation_update_live_matches(db, Some(session), user, review).await?
    {
        return Err(AppError::Conflict(
            "This automation changed after the confirmation was requested. Ask NyxBot to review the current automation and request a new confirmation.".into(),
        ));
    }
    // The card retains the causing turn's routing across later thread activity.
    use crate::models::assistant_acknowledgement::CardRouting;
    if by_nyxbot && !row.routing.as_ref().is_some_and(CardRouting::involved) {
        return Err(AppError::Forbidden(
            "This request was not raised for NyxBot; the owner decides it on its card".into(),
        ));
    }
    if by_nyxbot
        && let Some(CardRouting::GroupWithNyxbot { group_id }) = row.routing.as_ref()
        && !super::assistant_access_policy::nyxbot_in_personal_group(
            db,
            user,
            group_id,
            Some(&mut *session),
        )
        .await?
    {
        return Err(AppError::Conflict(
            "NyxBot is no longer a member of the group this request came from".into(),
        ));
    }
    let (report_to, with_nyxbot) = match row.routing.as_ref() {
        Some(CardRouting::Assigned { report_to }) => (Some(report_to.clone()), false),
        Some(CardRouting::GroupWithNyxbot { .. }) => (None, true),
        Some(CardRouting::NotInvolved) | None => (None, false),
    };
    let target = db
        .collection::<AssistantConversation>(CONVERSATIONS)
        .find_one(doc! {"_id": &row.conversation_id, "user_id": user})
        .session(&mut *session)
        .await?
        .ok_or_else(not_found)?;
    if row.voice_request_id.is_some() {
        super::assistant_agent_credential_service::authority_in_session(db, &target, &mut *session)
            .await?;
    }
    let chat = ChatAuthority {
        guild: None,
        key_version: target.credential_version_floor(),
        turn_usage: None,
        voice_parent_conversation_id: target.voice_parent_conversation_id.clone(),
        channel_guest: None,
        platform_model_context: None,
        automation_work: None,
        execution_group_id: target
            .collaboration
            .as_ref()
            .map(|b| b.group_id.clone())
            .or_else(|| target.group_id.clone()),
        execution_unsupported: false,
        execution_voice_task: false,
        execution_task: row.execution_task.clone(),
        execution_permission: None,
        business_system_success: false,
        collaboration_thread: target.collaboration.is_some(),
        channel_adapter_origin: None,
        invocation_controlled: false,
        invocation_id: row.invocation_id.clone(),
        platform_thread: target.platform_thread.is_some(),
        platform_origin: target
            .active_turn
            .as_ref()
            .and_then(|turn| turn.platform_origin.clone()),
        org_agent_access: None,
        turn_id: target.active_turn.as_ref().map(|t| t.turn_id.clone()),
        turn_stopped: target.active_turn.as_ref().is_none_or(|t| t.stop_requested),
        turn_live: super::assistant_nyxagent::live_turn(&target, Utc::now())
            .is_some_and(|turn| !turn.stop_requested),
        report_to,
        with_nyxbot,
        machine_node_ids: Vec::new(),
        saved_login_ids: Vec::new(),
        confirmation_policy: None,
        user_id: user.to_owned(),
        conversation_id: row.conversation_id.clone(),
        api_key_id: row.api_key_id.clone(),
        role: target.role,
        agent_id: target.agent_id.clone().unwrap_or_default(),
        agent_name: String::new(),
        guest: target.guest_turn,
    };
    // Decision requests have no inherited auth snapshot. The
    // transaction's fence resolves live membership, including for
    // cards created before delegation supported org specialists.
    let (_, key, access) = Box::pin(fence(db, &chat, session)).await?;
    if access.as_ref().is_some_and(|a| {
        a.eligibility_revision() != row.eligibility_revision
            || (by_nyxbot && !a.can_maintain())
            || (a.shared().is_none()
                && row.kind != "action"
                && (!a.can_maintain() || a.maintain_revision() != row.org_maintain_revision))
    }) {
        return Err(AppError::Forbidden(ORG_MAINTAINER_REQUIRED.into()));
    }
    let subagent = target.role == AgentRole::Subagent;
    let now = Utc::now();
    if row.kind == "service" {
        let service_id = row.service_id.as_deref().ok_or_else(not_found)?;
        if row.platform {
            // A platform grant names an active catalog entry. Visibility
            // through platform grants is re-checked on every execution,
            // so a stale entry on the key can never execute by itself.
            db.collection::<bson::Document>(crate::models::downstream_service::COLLECTION_NAME)
                .find_one(doc! {"_id": service_id, "is_active": true})
                .session(&mut *session)
                .await?
                .ok_or_else(not_found)?;
        } else {
            // Only owner-visible UserService rows can receive chat grants.
            // Reject inaccessible rows before any decision.
            super::api_key_scope_service::validate_service_ids(
                db,
                user,
                &[service_id.into()],
                super::api_key_scope_service::ScopeAuthorization::for_actor(Some(user)),
            )
            .await
            .map_err(|error| match error {
                AppError::ValidationError(_) => not_found(),
                error => error,
            })?;
        }
    }
    if matches!(row.kind.as_str(), "machine" | "saved_login") {
        let id = row.service_id.as_deref().ok_or_else(not_found)?;
        if row.kind == "machine" {
            let node = super::node_service::get_node_by_id(db, id)
                .await?
                .ok_or_else(not_found)?;
            let access = super::org_service::resolve_owner_access(db, user, &node.user_id).await?;
            let org_agent_node = if subagent {
                let agent = super::assistant_team_service::maintained_agent(
                    db,
                    user,
                    target.agent_id.as_deref().ok_or_else(not_found)?,
                )
                .await?;
                agent.user_id != user && agent.user_id == node.user_id
            } else {
                false
            };
            if !node.is_active
                || !(access.can_write()
                    || (org_agent_node && super::org_agent_service::can_maintain(&access)))
            {
                return Err(not_found());
            }
        } else {
            super::saved_login_service::get(db, user, id).await?;
        }
        if allow && subagent {
            let change = super::assistant_team_service::GrantChange::Machine {
                base: Box::new(super::assistant_team_service::GrantChange::Add(
                    Default::default(),
                )),
                machines: (row.kind == "machine").then(|| vec![id.to_owned()]),
                logins: (row.kind == "saved_login").then(|| vec![id.to_owned()]),
                mode: super::assistant_team_service::MachineGrantMode::Add,
            };
            Box::pin(super::assistant_team_service::apply_grants_in_session(
                db,
                user,
                target.agent_id.as_deref().ok_or_else(not_found)?,
                &change,
                session,
            ))
            .await?;
        }
    }
    if allow && subagent && row.kind == "operations" {
        let mut selection = row.operation_selection.clone().ok_or_else(not_found)?;
        selection.contract_digest = row.operation_contract_digest.clone();
        Box::pin(super::agent_operation_scope_service::apply_in_session(
            db,
            user,
            target.agent_id.as_deref().ok_or_else(not_found)?,
            row.service_id.as_deref().ok_or_else(not_found)?,
            &selection,
            allow_operation_widening,
            session,
        ))
        .await?;
    }
    if allow && subagent {
        // A specialist's grant lives on its agent and converges on
        // every one of its thread keys, not just the requesting one.
        let mut grant = crate::models::assistant_agent::AgentGrants::default();
        match (row.kind.as_str(), row.service_id.clone()) {
            ("service", Some(service_id)) if row.platform => {
                grant.platform_service_ids.push(service_id)
            }
            ("service", Some(service_id)) => grant.service_ids.push(service_id),
            ("account", _) => grant.account_read = true,
            _ => {}
        }
        if grant != Default::default() {
            let agent_id = target.agent_id.as_deref().ok_or_else(not_found)?;
            Box::pin(super::assistant_team_service::apply_grants_in_session(
                db,
                user,
                agent_id,
                &super::assistant_team_service::GrantChange::Add(grant),
                &mut *session,
            ))
            .await?;
        }
    } else if allow && row.kind == "service" {
        let service_id = row.service_id.as_deref().ok_or_else(not_found)?;
        let field = if row.platform {
            "allowed_platform_service_ids"
        } else {
            "allowed_service_ids"
        };
        mutations::update_one(
            db,
            doc! {"_id": &key.id, "user_id": user},
            doc! {"$addToSet": {field: service_id}},
            Some(&mut *session),
        )
        .await?;
    } else if allow && row.kind == "account" {
        let mut scopes: Vec<_> = key.scopes.split_whitespace().collect();
        if !scopes.contains(&ASSISTANT_ACCOUNT_SCOPE) {
            scopes.push(ASSISTANT_ACCOUNT_SCOPE);
        }
        mutations::update_one(
            db,
            doc! {"_id": &key.id, "user_id": user},
            doc! {"$set": {"scopes": scopes.join(" ")}},
            Some(&mut *session),
        )
        .await?;
    }
    row.status = if allow { "allowed" } else { "denied" }.into();
    row.decided_at = Some(now);
    row.decided_by = Some(if by_nyxbot { "orchestrator" } else { "user" }.into());
    row.reason = reason.clone();
    if allow && row.kind == "action" && target.guild_run_id.is_none() {
        row.expires_at = now + Duration::seconds(ACTION_SECONDS);
    }
    if target.collaboration.is_some() {
        if row.kind != "action" {
            return Err(not_found());
        }
        super::collaboration_group_service::runtime::queue_decision(db, &target, session).await?;
    }
    row.continuation_receipt_id = if target.guild_run_id.is_some() {
        Some(
            Box::pin(super::guild::worker::authorization::decide(
                db, session, &target, &row,
            ))
            .await?,
        )
    } else if target.collaboration.is_some() {
        None
    } else if row.invocation_id.is_some() {
        Box::pin(super::assistant_invocation_service::decision_in_session(
            db,
            session,
            target.member_use,
            &row,
        ))
        .await?
    } else {
        Box::pin(super::assistant_voice::continuation(db, &row, session)).await?
    };
    collection
        .replace_one(filter, &row)
        .session(&mut *session)
        .await?;
    super::assistant_notification_service::resolve_cards_in_session(
        db,
        session,
        super::assistant_notification_service::CardScope::Ids(std::slice::from_ref(&row.id)),
        "decided",
    )
    .await?;
    if allow && row.kind == "skills" && !by_nyxbot {
        // Internal outbox marker: the saved approval always has
        // durable work, even if the deciding process exits before
        // it can notify NyxBot. Consumption clears it in the same
        // transaction that binds the event to a NyxBot turn.
        db.collection::<bson::Document>(ACKS)
            .update_one(
                doc! {"_id": &row.id},
                doc! {"$set": {"skill_notification_pending": true}},
            )
            .session(&mut *session)
            .await?;
    }
    if let Some(work) = row.automation_work.as_ref() {
        if work.role != "coordinator" {
            let mut event = crate::models::assistant_acknowledgement::bind_continuation(
                row.routing.as_ref(),
                super::assistant_team_service::event(
                    "automation_confirmation_decided",
                    format!(
                        "The owner {} request {}: {}. {} {}",
                        if allow { "allowed" } else { "denied" },
                        row.id,
                        super::assistant_nyxagent::excerpt(&row.summary, 1200),
                        if allow {
                            "Retry the exact approved call with this acknowledgement_id and continue the task."
                        } else {
                            "Do not execute or retry the denied action; finish what you can and report."
                        },
                        decision_narration(allow)
                    ),
                    None,
                ),
            );
            event.id = format!("automation-decision:{}", row.id);
            event.automation_work = Some(work.clone());
            super::assistant_nyxagent::append_events_in_session(
                db,
                user,
                &row.conversation_id,
                &[event],
                session,
            )
            .await?;
        }
        super::trigger_schedule::continuation::wake_in_session(db, &work.run_id, session).await?;
    } else if let Some(run_id) = &row.trigger_run_id {
        // Durable wakeup in the decision transaction. Settlement
        // reads card state and writes this same work row, preventing
        // a simultaneous settlement from overwriting the wakeup.
        db.collection::<bson::Document>(super::trigger_schedule::WORK)
            .update_one(
                doc! {"_id": run_id},
                doc! {"$set": {
                    "at": bson::DateTime::from_chrono(now), "fence": "", "deferrals": 0,
                }},
            )
            .session(&mut *session)
            .await?;
    }
    if let Some(voice) = voice {
        super::audit_service::log_actor_event_in_session(db,session,voice.audit_key.as_ref().as_ref(),
            &super::audit_service::AuditActor{user_id:user.to_owned(),ip_address:None,user_agent:None,api_key_id:None,api_key_name:None},
            "assistant_confirmation_decided",json!({"source":"voice","conversation_id":row.conversation_id,
                "session_id":voice.session.id,"acknowledgement_id":row.id,"request_id":row.voice_request_id,
                "continuation_receipt_id":row.continuation_receipt_id})).await?;
    }
    Ok(row)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn decide_with_voice(
    db: &Database,
    user: &str,
    conversation: Option<&str>,
    id: &str,
    allow: bool,
    decider: Decider,
    reason: Option<&str>,
    voice: Option<super::voice::confirmation::DecisionFence>,
) -> AppResult<AssistantAcknowledgement> {
    let db = db.clone();
    let user = user.to_owned();
    let conversation = conversation.map(str::to_owned);
    let id = id.to_owned();
    let reason = reason.map(|reason| super::assistant_nyxagent::excerpt(reason, 300));
    let mut session = db.client().start_session().await?;
    let row = session
        .start_transaction()
        .and_run2(async move |session| {
            let operation = Box::pin(async {
                decide_in_session(
                    &db,
                    session,
                    &user,
                    conversation.as_deref(),
                    &id,
                    allow,
                    decider,
                    reason.as_deref(),
                    voice.as_ref(),
                )
                .await
            })
            .await;
            mutations::transaction_result(operation)
        })
        .await
        .map_err(mutations::map_transaction_error)?;
    Ok(row)
}

/// Atomically approve a graphical machine-context owner card, mark it `used`,
/// and apply its revision-fenced machine policy in one transaction so a failed
/// apply never leaves the card marked allowed and `configure`'s card expiry
/// never overwrites the approved card to `expired`.
pub(crate) async fn decide_and_apply_machine_context(
    db: &Database,
    actor: &audit_service::AuditActor,
    conversation: &str,
    id: &str,
    prepared: super::machine_access_service::PreparedConfigure,
) -> AppResult<AssistantAcknowledgement> {
    let db = db.clone();
    let actor = actor.clone();
    let conversation = conversation.to_owned();
    let id = id.to_owned();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .write_concern(mongodb::options::WriteConcern::majority())
        .and_run2(async move |session| {
            let operation = Box::pin(async {
                let mut row = decide_in_session(
                    &db,
                    session,
                    &actor.user_id,
                    Some(&conversation),
                    &id,
                    true,
                    Decider::User,
                    None,
                    None,
                )
                .await?;
                let action = row.machine_context.clone().ok_or_else(not_found)?;
                row.status = "used".into();
                db.collection::<bson::Document>(ACKS)
                    .update_one(
                        doc! {"_id": &row.id, "user_id": &actor.user_id, "conversation_id": &conversation},
                        doc! {"$set": {"status": "used"}},
                    )
                    .session(&mut *session)
                    .await?;
                let policy = super::machine_access_service::configure_in_session(
                    &db,
                    session,
                    &prepared,
                    &action.selection,
                )
                .await?;
                let intents = [
                    decision_intent(&actor, &row)?,
                    super::machine_access_service::context_mode_changed_intent(
                        &actor.user_id,
                        &action,
                        policy.revision,
                    )?,
                ];
                super::security_effect_service::enqueue_in_session(&db, session, &intents).await?;
                Ok(row)
            })
            .await;
            mutations::transaction_result(operation)
        })
        .await
        .map_err(mutations::map_transaction_error)
}

#[path = "assistant_skill_notifications.rs"]
pub mod skill_notifications;

/// A workspace tool checks the exact card before pricing. Its one-use
/// write is deferred only across the service admission that returns this
/// handle. No egress is allowed until consume repeats the normal fences.
pub(crate) struct FundedAction {
    tool: String,
    args: Value,
    id: String,
}
tokio::task_local! {
    static BEFORE_FUNDING: std::cell::OnceCell<FundedAction>;
}

impl FundedAction {
    pub(crate) async fn prepare<T>(
        chat: &ChatAuthority,
        check: impl std::future::Future<Output = AppResult<T>>,
    ) -> AppResult<(T, Option<Self>)> {
        if !chat
            .org_agent_access
            .as_ref()
            .is_some_and(|a| a.workspace().is_some())
            || !super::guild::worker::authorization::retrying()
        {
            return Ok((check.await?, None));
        }
        BEFORE_FUNDING
            .scope(Default::default(), async {
                let result = check.await?;
                let pending = BEFORE_FUNDING.with(|cell| {
                    cell.get().map(|r| Self {
                        tool: r.tool.clone(),
                        args: r.args.clone(),
                        id: r.id.clone(),
                    })
                });
                Ok((result, pending))
            })
            .await
    }
    pub(crate) async fn consume(self, db: &Database, chat: &ChatAuthority) -> AppResult<()> {
        if !consume_action_with_reason(db, chat, &self.id, &self.tool, &self.args, None).await? {
            return Err(AppError::AssistantTurnRequired);
        }
        Ok(())
    }
}

/// Atomically consume a digest-bound action. Failures never fall through to execution.
pub async fn consume_action(
    db: &Database,
    chat: &ChatAuthority,
    id: &str,
    tool: &str,
    arguments: &Value,
) -> AppResult<bool> {
    consume_action_with_reason(db, chat, id, tool, arguments, None).await
}

/// Consume an owner card only when it explicitly represented sharing
/// delegation. This keeps a card for the same tool and arguments from being
/// mistaken for authorization to widen an agent's audience or credentials.
pub async fn consume_delegation_action(
    db: &Database,
    chat: &ChatAuthority,
    id: &str,
    tool: &str,
    arguments: &Value,
) -> AppResult<bool> {
    consume_action_with_reason(db, chat, id, tool, arguments, Some("delegation")).await
}

async fn consume_action_with_reason(
    db: &Database,
    chat: &ChatAuthority,
    id: &str,
    tool: &str,
    arguments: &Value,
    reason: Option<&str>,
) -> AppResult<bool> {
    let db = db.clone();
    let chat = chat.clone();
    let id = id.to_owned();
    let tool = tool.to_owned();
    let digest = arguments_digest(arguments);
    let maintenance = Box::pin(card_targets(
        &db,
        Some(&tool),
        Some(arguments),
        &chat.agent_id,
    ))
    .await?;
    let reason = reason.map(str::to_owned);
    let mut session = db.client().start_session().await?;
    session.start_transaction().and_run2(async move |session| {
        let operation = async {
            let (conversation, _, access) = Box::pin(fence(&db, &chat, session)).await?;
            let mut filter = doc! {"_id": &id, "user_id": &chat.user_id, "conversation_id": &chat.conversation_id,
                    "api_key_id": &chat.api_key_id, "kind": "action", "tool_name": &tool,
                    "arguments_digest": &digest,
                    "invocation_id": &chat.invocation_id,
                    "status": "allowed",
                    "decided_by": {"$ne": "access_mode"},
                    "expires_at": {"$gt": bson::DateTime::now()}};
            if conversation.guild_run_id.is_none() && super::guild::requester::goals::native(&tool) {
                use super::guild::requester::goals::decision;
                let action = decision::Action { id: &id, tool: &tool, digest: &digest };
                let Some(origin) = Box::pin(decision::capture(&db, &chat, &conversation, Some(action))).await else {
                    return Ok(false);
                };
                filter.extend(doc! {"requester_agent_id":&chat.agent_id,"decided_by":"user",
                    "workspace_origin": bson::to_bson(&origin).map_err(|_| not_found())?});
            }
            if let Some(reason) = reason.as_deref() {
                filter.insert("confirmation.reason", reason);
            }
            Box::pin(bind_card_authority(&db, session, &chat.user_id, &conversation, access.as_deref(), &maintenance, &mut filter)).await?;
            let result = db.collection::<AssistantAcknowledgement>(ACKS).update_one(
                filter,
                doc! {"$set": {"status": "used", "activity_execution": bson::to_bson(&super::assistant_activity_decision::execution(&chat)).expect("execution metadata")}},
            ).session(&mut *session).await?;
            if result.modified_count == 1 {
                if conversation.guild_run_id.is_some() {
                    if chat.guild.is_none(){return Err(AppError::AssistantTurnRequired)}
                    Box::pin(super::guild::worker::authorization::consume(&db,session,&chat,&id)).await?;
                }
                super::assistant_activity_decision::bind(&db, &chat, "acknowledgement", &id, true, Some(session)).await?;
            }
            Ok(result.modified_count == 1)
        }.await;
        mutations::transaction_result(operation)
    }).await.map_err(mutations::map_transaction_error)
}

async fn bind_card_authority(
    db: &Database,
    session: &mut ClientSession,
    actor: &str,
    conversation: &AssistantConversation,
    access: Option<&super::org_agent_service::RequestAccess>,
    targets: &std::collections::BTreeMap<String, i64>,
    filter: &mut bson::Document,
) -> AppResult<()> {
    if let Some(access) = access {
        filter.insert("$expr", doc! {"$eq":[{"$ifNull":["$eligibility_revision",0_i64]},access.eligibility_revision()]});
    }
    let mut maintenance = std::collections::BTreeMap::new();
    let mut eligibility = std::collections::BTreeMap::new();
    for target in targets.keys().filter(|id| !conversation.owns_agent(id)) {
        if let Some((policy, member)) =
            Box::pin(fence_card_target(db, session, actor, target, None)).await?
        {
            maintenance.insert(target, policy);
            if member != 0 {
                eligibility.insert(target, member);
            }
        }
    }
    let captured = |value| bson::to_bson(value).map_err(|_| not_found());
    if eligibility.is_empty() {
        filter.insert("target_eligibility_revisions", bson::Bson::Null);
    } else {
        filter.insert("target_eligibility_revisions", captured(&eligibility)?);
    }
    if maintenance.is_empty() {
        filter.insert("org_maintenance_targets", bson::Bson::Null);
    } else if maintenance.values().all(|revision| *revision == 0) {
        filter.insert("$or", bson::bson!([{"org_maintenance_targets":null},{"org_maintenance_targets":captured(&maintenance)?}]));
    } else {
        filter.insert("org_maintenance_targets", captured(&maintenance)?);
    }
    Ok(())
}

/// Consume inside the caller's durable effect transaction. Learning uses this
/// to bind one human card to exactly one publication operation before egress.
pub(crate) async fn consume_action_in_session(
    db: &Database,
    chat: &ChatAuthority,
    id: &str,
    tool: &str,
    arguments: &Value,
    session: &mut ClientSession,
) -> AppResult<bool> {
    let (conversation, _, access) = Box::pin(fence(db, chat, session)).await?;
    let targets = Box::pin(card_targets(
        db,
        Some(tool),
        Some(arguments),
        &chat.agent_id,
    ))
    .await?;
    let mut filter = doc! {"_id": id, "user_id": &chat.user_id, "conversation_id": &chat.conversation_id,
    "api_key_id": &chat.api_key_id, "kind": "action", "tool_name": tool,
    "arguments_digest": arguments_digest(arguments), "status": "allowed",
    "invocation_id": &chat.invocation_id,
    "decider": "user", "decided_by": {"$eq":"user","$ne":"access_mode"}, "expires_at": {"$gt": bson::DateTime::now()}};
    Box::pin(bind_card_authority(
        db,
        session,
        &chat.user_id,
        &conversation,
        access.as_deref(),
        &targets,
        &mut filter,
    ))
    .await?;
    let result = db.collection::<AssistantAcknowledgement>(ACKS).update_one(filter,
            doc! {"$set": {"status": "used", "activity_execution": bson::to_bson(&super::assistant_activity_decision::execution(chat)).expect("execution metadata")}},
        )
        .session(&mut *session)
        .await?;
    if result.modified_count == 1 {
        if conversation.guild_run_id.is_some() {
            if chat.guild.is_none() {
                return Err(AppError::AssistantTurnRequired);
            }
            Box::pin(super::guild::worker::authorization::consume(
                db, session, chat, id,
            ))
            .await?;
        }
        super::assistant_activity_decision::bind(
            db,
            chat,
            "acknowledgement",
            id,
            true,
            Some(session),
        )
        .await?;
    }
    Ok(result.modified_count == 1)
}

/// Who decided a card: the owner's NyxBot (deciding a specialist's routed
/// request), the owner in person, or an API key acting for the owner.
fn approver_kind(
    row: &AssistantAcknowledgement,
    actor: &audit_service::AuditActor,
) -> &'static str {
    if row.decided_by.as_deref() == Some("orchestrator") {
        "nyxbot"
    } else if actor.api_key_id.is_some() {
        "api_key"
    } else {
        "owner"
    }
}

fn decision_audit_data(actor: &audit_service::AuditActor, row: &AssistantAcknowledgement) -> Value {
    use audit_service::required::{self, TextField};
    json!({
        "conversation_id": required::text(TextField::Identifier, &row.conversation_id),
        "kind": row.kind,
        "service_id": row.service_id.as_deref().map(|v| required::text(TextField::Identifier, v)),
        "tool_name": row.tool_name.as_deref().map(|v| required::text(TextField::Identifier, v)),
        "decision": if matches!(row.status.as_str(), "allowed" | "used") {
            "allow"
        } else {
            "deny"
        },
        "requester_agent_id": row
            .requester_agent_id
            .as_deref()
            .map(|v| required::text(TextField::Identifier, v)),
        "approver_user_id": required::text(TextField::Identifier, &actor.user_id),
        "approver_api_key_id": actor
            .api_key_id
            .as_deref()
            .map(|v| required::text(TextField::Identifier, v)),
        "approver_kind": approver_kind(row, actor),
    })
}

fn decision_intent(
    actor: &audit_service::AuditActor,
    row: &AssistantAcknowledgement,
) -> AppResult<crate::models::security_effect_intent::SecurityEffectIntent> {
    audit_service::required::intent_preserving_actor(
        actor,
        "assistant_acknowledgement_decided",
        Some(decision_audit_data(actor, row)),
    )
}

pub async fn audit_decision(
    db: &Database,
    actor: &audit_service::AuditActor,
    row: &AssistantAcknowledgement,
) {
    let _ = audit_service::log_actor_event(
        db.clone(),
        actor,
        "assistant_acknowledgement_decided",
        Some(decision_audit_data(actor, row)),
    )
    .await;
}

/// Confirm exact changing actions initiated by untrusted webhook data. Native
/// tools use their closed inventory; service callers use catalog/HTTP semantics.
pub fn webhook_confirmation_required(
    chat: &ChatAuthority,
    read_only: bool,
    destructive: bool,
) -> bool {
    use crate::models::trigger_schedule::ConfirmationPolicy;
    match chat.confirmation_policy {
        Some(ConfirmationPolicy::Changes) => !read_only,
        Some(ConfirmationPolicy::Destructive) => destructive,
        None => false,
    }
}

#[cfg(test)]
mod reply_selection_tests {
    use super::*;

    fn pending(id: &str, at: DateTime<Utc>) -> AssistantAcknowledgement {
        bson::from_document(doc! {
            "_id": id, "conversation_id": "thread", "user_id": "owner", "api_key_id": "key",
            "kind": "action", "summary": "confirm action", "status": "pending",
            "created_at": bson::DateTime::from_chrono(at),
            "expires_at": bson::DateTime::from_chrono(at + Duration::minutes(10)),
        })
        .unwrap()
    }

    #[test]
    fn colliding_codes_never_select_a_first_match() {
        let now = Utc::now();
        let first = pending("000001-first", now);
        let second = pending("002711-second", now);
        assert_eq!(confirm_code(&first.id), confirm_code(&second.id));
        let code = confirm_code(&first.id);
        assert!(choose_reply(vec![first.clone(), second], Some(&code), None).is_none());
        assert_eq!(
            choose_reply(vec![first], Some(&code), None).unwrap().id,
            "000001-first"
        );
    }

    #[test]
    fn plain_reply_selects_exactly_one_card_since_the_previous_message() {
        let now = bson::DateTime::now().to_chrono();
        let stale = pending("old", now - Duration::seconds(1));
        let fresh = pending("new", now + Duration::seconds(1));
        assert!(choose_reply(vec![stale.clone(), fresh.clone()], None, None).is_none());
        assert_eq!(
            choose_reply(vec![stale.clone(), fresh], None, Some(now))
                .unwrap()
                .id,
            "new"
        );
        assert!(choose_reply(vec![stale], None, Some(now)).is_none());
    }

    #[test]
    fn zoho_lark_transfer_mandatory_cards_require_owner_card_not_reply() {
        let mut archive = pending("archive", Utc::now());
        archive.tool_name = Some(super::super::zoho_lark_transfer::chat::TOOL.into());
        for typed in [false, true] {
            if typed {
                archive.confirmation = Some(crate::models::assistant_acknowledgement::ActionConfirmation {
                presentation: None,
                    mandatory: Some(crate::models::assistant_acknowledgement::MandatoryConfirmation::ZohoLarkArchive),
                    key_request: None, workspace_message: None, workspace_request: None, workspace_label: None, image_publication: None, risk: "sensitive".into(), access_mode: None,
                    reason: "policy".into(),
                });
            }
            assert!(choose_reply(vec![archive.clone()], None, None).is_none());
            assert!(
                choose_reply(
                    vec![archive.clone()],
                    Some(&confirm_code(&archive.id)),
                    None
                )
                .is_none()
            );
        }
        let ordinary = pending("ordinary", Utc::now());
        assert_eq!(
            choose_reply(vec![archive, ordinary.clone()], None, None)
                .unwrap()
                .id,
            ordinary.id
        );
    }
}

#[cfg(test)]
#[path = "assistant_invisible_card_tests.rs"]
mod invisible_card_tests;

#[path = "assistant_acknowledgement_source.rs"]
pub(crate) mod source;
