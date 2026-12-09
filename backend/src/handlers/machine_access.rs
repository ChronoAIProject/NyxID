//! Human policy editor and owner-reviewed native capability changes.
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::machine_access::Selection,
    mw::auth::AuthUser,
    services::{assistant_team_service as team, machine_access_service as access},
};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::Deserialize;
use serde::Serialize;

#[derive(Serialize)]
pub struct MachineOption {
    node_id: String,
    name: String,
    revision: i64,
    protocol_v2: bool,
    can_edit: bool,
    capabilities: nyxid_machine::authority::Capabilities,
    ceiling: nyxid_machine::authority::Capabilities,
    legacy: bool,
    mode: String,
    selection_required: bool,
    selection_reason: Option<String>,
    separation_choice: Option<nyxid_machine::context::Choice>,
    execution_note: &'static str,
    separated_setup_note: Option<&'static str>,
    separated: Option<nyxid_machine::context::Support>,
    saved_login_ids: Option<Vec<String>>,
    revocation_pending: bool,
    delivery_pending: bool,
    quarantine_pending: bool,
    execution_revocation_pending: bool,
    revocation_initialization_pending: bool,
    revocation_expires_at: Option<String>,
    revocation_diagnostic: Option<&'static str>,
}
pub async fn options(
    state: &AppState,
    actor: &str,
    agent_id: &str,
) -> AppResult<Vec<MachineOption>> {
    let agent = team::maintained_agent(&state.db, actor, agent_id).await?;
    let policy = Box::pin(access::policy(&state.db, &agent.id)).await?;
    let contexts = crate::services::feature_flag_service::personal_flag_enabled(
        &state.db,
        actor,
        access::CONTEXT_FLAG,
    )
    .await?;
    let writable = crate::services::machine_service::usable_owners(&state.db, actor).await?;
    let owners = if agent.user_id != actor {
        vec![agent.user_id.clone()]
    } else {
        writable.clone()
    };
    use futures::TryStreamExt;
    use mongodb::bson::doc;
    let nodes: Vec<crate::models::node::Node> = state
        .db
        .collection(crate::models::node::COLLECTION_NAME)
        .find(doc! {
            "user_id": {"$in": owners},
            "is_active": true,
            "machine": {"$ne": mongodb::bson::Bson::Null},
            "metadata.provisioning_source": {
                "$nin": crate::services::node_service::HOSTED_MACHINE_PROVISIONING_SOURCES.as_slice()
            },
        })
        .sort(doc! {"name": 1, "_id": 1})
        .limit(500)
        .await?
        .try_collect()
        .await?;
    let node_ids = nodes.iter().map(|node| node.id.clone()).collect::<Vec<_>>();
    let pending = access::revocation_status(&state.db, &agent.id, &node_ids).await?;
    Ok(nodes
        .into_iter()
        .filter_map(|node| {
            let profile = node.machine?;
            let separated = access::separated_support(&profile);
            let assignment = policy
                .assignments
                .get(&node.id)
                .cloned()
                .unwrap_or_else(|| access::unresolved_assignment(policy.revision));
            let selection_required =
                assignment.mode == crate::models::machine_access::SELECTION_REQUIRED;
            let selection_reason = selection_required.then(|| {
                access::selection_message(access::pending_selection_reason(&profile, contexts))
            });
            Some(MachineOption {
                revocation_pending: pending.get(&node.id).is_some_and(|p| {
                    !profile.authority_timing_v1
                        || p.get_bool("execution_pending").unwrap_or(true)
                        || p.get_bool("quarantine_pending").unwrap_or(false)
                }),
                delivery_pending: pending.contains_key(&node.id),
                quarantine_pending: pending
                    .get(&node.id)
                    .is_some_and(|p| p.get_bool("quarantine_pending").unwrap_or(false)),
                execution_revocation_pending: pending.get(&node.id).is_some_and(|p| {
                    !profile.authority_timing_v1 || p.get_bool("execution_pending").unwrap_or(true)
                }),
                revocation_initialization_pending: pending
                    .get(&node.id)
                    .is_some_and(|p| p.get_bool("initialization_pending").unwrap_or(true)),
                revocation_expires_at: (profile.authority_timing_v1
                    && pending.get(&node.id).is_some_and(|p| {
                        !p.get_bool("invalid_deadline").unwrap_or(true)
                            && !p.get_bool("initialization_pending").unwrap_or(true)
                    }))
                .then(|| {
                    pending
                        .get(&node.id)
                        .and_then(|p| p.get_datetime("expires_at").ok())
                        .map(|d| d.to_chrono().to_rfc3339())
                })
                .flatten(),
                revocation_diagnostic: pending.get(&node.id).and_then(|p| {
                    if p.get_bool("invalid_deadline").unwrap_or(true) {
                        Some("revocation_deadline_invalid")
                    } else if !profile.authority_timing_v1 {
                        Some("authority_timing_upgrade_required")
                    } else {
                        None
                    }
                }),
                node_id: node.id,
                name: node.name,
                revision: policy.revision,
                protocol_v2: profile.authority_v2(),
                can_edit: writable.contains(&node.user_id),
                capabilities: assignment.capabilities,
                ceiling: nyxid_machine::authority::Capabilities::legacy(&profile),
                legacy: assignment.legacy,
                execution_note: crate::services::machine_tools::execution_note(
                    &assignment.mode,
                    separated.available,
                ),
                separated_setup_note: (!separated.available)
                    .then_some(crate::services::machine_tools::SEPARATED_SETUP_NOTE),
                selection_required,
                selection_reason,
                separation_choice: profile.separation_choice,
                mode: assignment.mode,
                separated: Some(separated),
                saved_login_ids: assignment.saved_login_ids,
            })
        })
        .collect())
}
pub async fn get(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(agent): Path<String>,
) -> AppResult<Json<Vec<MachineOption>>> {
    super::login_client_context::require_first_party_human(&auth)?;
    Ok(Json(
        Box::pin(options(&state, &auth.user_id.to_string(), &agent)).await?,
    ))
}
pub async fn put(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((agent, node)): Path<(String, String)>,
    Json(selection): Json<Selection>,
) -> AppResult<Json<Vec<MachineOption>>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let actor = auth.user_id.to_string();
    if selection.mode.is_some() {
        return Err(AppError::ValidationError(
            "Request a machine context change in the assistant and approve its owner action card"
                .into(),
        ));
    }
    let revision = Box::pin(access::configure(
        &state.db, &actor, &agent, &node, selection,
    ))
    .await?
    .revision;
    crate::services::audit_service::log_async(
        state.db.clone(),
        Some(actor.clone()),
        "machine_capabilities_changed".into(),
        Some(serde_json::json!({"agent_id":agent,"node_id":node,"revision":revision})),
        None,
        None,
        None,
        None,
    );
    Ok(Json(Box::pin(options(&state, &actor, &agent)).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextRequestBody {
    pub selection: Selection,
}

#[derive(Serialize)]
pub struct ContextRequestResponse {
    pub status: &'static str,
    pub acknowledgement_id: String,
    pub conversation_id: String,
    pub message: &'static str,
}

/// Human Assistant → Machines opt-in. It creates the same owner action card
/// as the native tool; mode is never changed directly by this route.
pub async fn request_context(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((agent_id, node_id)): Path<(String, String)>,
    Json(body): Json<ContextRequestBody>,
) -> AppResult<Json<ContextRequestResponse>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let actor = auth.user_id.to_string();
    let agent = team::maintained_agent(&state.db, &actor, &agent_id).await?;
    let option = Box::pin(options(&state, &actor, &agent.id))
        .await?
        .into_iter()
        .find(|row| row.node_id == node_id)
        .ok_or(AppError::MachineNotAllowed)?;
    if !option.can_edit {
        return Err(AppError::MachineNotAllowed);
    }
    let requested = body.selection.mode.as_deref().unwrap_or("");
    if !matches!(
        requested,
        "separated" | "automatic" | "require_separated" | "shared_legacy"
    ) {
        return Err(AppError::ValidationError(
            "Choose automatic, require_separated or shared_legacy".into(),
        ));
    }
    if requested != "shared_legacy" {
        if !crate::services::feature_flag_service::personal_flag_enabled(
            &state.db,
            &actor,
            access::CONTEXT_FLAG,
        )
        .await?
        {
            return Err(AppError::ValidationError("Machine context setup is not enabled for this account; no shared fallback is selected".into()));
        }
        if option
            .separated
            .as_ref()
            .is_none_or(|support| !support.available)
        {
            return Err(AppError::ValidationError(access::selection_message(
                option
                    .separated
                    .as_ref()
                    .and_then(|support| support.reason.as_deref())
                    .unwrap_or("separated_capabilities_not_reported"),
            )));
        }
    }
    // The graphical control changes only the mode. Snapshot the assignment
    // server-side so a forged request cannot widen capabilities or saved-login
    // access behind a generic owner card; the current revision fences approval.
    let selection = Selection {
        mode: Some(requested.into()),
        expected_revision: option.revision,
        capabilities: if !option.protocol_v2
            || (option.selection_required
                && !crate::services::feature_flag_service::personal_flag_enabled(
                    &state.db,
                    &actor,
                    access::FLAG,
                )
                .await?)
        {
            option.ceiling
        } else {
            option.capabilities
        },
        saved_login_ids: Some(option.saved_login_ids.unwrap_or_default()),
    };
    let bot = Box::pin(team::ensure_nyxbot(&state.db, &actor)).await?;
    let home = Box::pin(team::home_thread(&state.db, &state.encryption_keys, &bot)).await?;
    let Some(chat) =
        crate::services::assistant_acknowledgement_service::chat_for_conversation(&state.db, &home)
            .await?
    else {
        return Err(AppError::MachineBrowserUnavailable);
    };
    let summary = if requested == "shared_legacy" {
        format!(
            "Approve shared legacy access for {} on {}. {}",
            agent.name,
            option.name,
            nyxid_machine::context::SHARED_LEGACY_WARNING
        )
    } else {
        format!(
            "Separate workspace and browser for {} on {}. These contexts share the host kernel. Use a separate machine container or VM per agent for stronger isolation.",
            agent.name, option.name
        )
    };
    let row = crate::services::assistant_acknowledgement_service::request_machine_context(
        &state.db,
        &chat,
        crate::models::machine_access::HumanContextAction {
            agent_id: agent.id,
            node_id,
            selection,
        },
        &summary,
    )
    .await?;
    Ok(Json(ContextRequestResponse {
        status: "pending",
        acknowledgement_id: row.id,
        conversation_id: row.conversation_id,
        message: "Owner approval requested in the NyxBot Assistant thread.",
    }))
}

/// Apply a graphical owner-card decision through the same fenced transaction
/// as the assistant tool path. The stored typed payload is the authority for
/// this operation; request data is never re-read from the client.
#[cfg(test)]
pub async fn apply_human_context_action(
    state: &AppState,
    actor: &str,
    action: &crate::models::machine_access::HumanContextAction,
) -> AppResult<()> {
    validate_human_context_mode(action)?;
    let policy = Box::pin(access::configure(
        &state.db,
        actor,
        &action.agent_id,
        &action.node_id,
        action.selection.clone(),
    ))
    .await?;
    audit_human_context_mode_changed(&state.db, actor, action, policy.revision);
    Ok(())
}

/// Atomically decide and apply a graphical owner machine-context card on Allow.
pub(crate) async fn decide_and_apply_human_context(
    state: &AppState,
    auth: &AuthUser,
    conversation_id: &str,
    card: crate::models::assistant_acknowledgement::AssistantAcknowledgement,
) -> AppResult<crate::models::assistant_acknowledgement::AssistantAcknowledgement> {
    if card.status != "pending" || card.expires_at <= chrono::Utc::now() {
        return Err(AppError::Conflict(
            "Acknowledgement is no longer pending".into(),
        ));
    }
    let actor = auth.user_id.to_string();
    let action = card
        .machine_context
        .as_ref()
        .ok_or_else(|| AppError::NotFound("Acknowledgement not found".into()))?;
    validate_human_context_mode(action)?;
    let prepared = Box::pin(access::prepare_configure(
        &state.db,
        &actor,
        &action.agent_id,
        &action.node_id,
        &action.selection,
    ))
    .await?;
    let (row, policy) =
        crate::services::assistant_acknowledgement_service::decide_and_apply_machine_context(
            &state.db,
            &actor,
            conversation_id,
            &card.id,
            prepared,
        )
        .await?;
    crate::services::assistant_acknowledgement_service::audit_decision(
        &state.db,
        &crate::services::audit_service::AuditActor::from_auth_user(auth),
        &row,
    )
    .await;
    audit_human_context_mode_changed(&state.db, &actor, action, policy.revision);
    Ok(row)
}

fn validate_human_context_mode(
    action: &crate::models::machine_access::HumanContextAction,
) -> AppResult<()> {
    if !action.selection.mode.as_deref().is_some_and(|mode| {
        matches!(
            mode,
            "separated" | "automatic" | "require_separated" | "shared_legacy"
        )
    }) {
        return Err(AppError::ValidationError(
            "An explicit machine separation choice is required".into(),
        ));
    }
    Ok(())
}

fn audit_human_context_mode_changed(
    db: &mongodb::Database,
    actor: &str,
    action: &crate::models::machine_access::HumanContextAction,
    revision: i64,
) {
    crate::services::audit_service::log_async(
        db.clone(),
        Some(actor.to_owned()),
        "machine_context_mode_changed".into(),
        Some(serde_json::json!({
            "agent_id": action.agent_id,
            "node_id": action.node_id,
            "mode": action.selection.mode,
            "revision": revision,
            "source": "human_action_card"
        })),
        None,
        None,
        None,
        None,
    );
}

pub async fn native(
    state: &AppState,
    chat: &crate::services::assistant_acknowledgement_service::ChatAuthority,
    args: &serde_json::Value,
) -> AppResult<(serde_json::Value, bool)> {
    use crate::services::assistant_acknowledgement_service as acks;
    use serde_json::json;
    if chat.guest {
        return Err(AppError::MachineNotAllowed);
    }
    let requested = args["agent"].as_str();
    let agent = if requested.is_none_or(|id| id == chat.agent_id) {
        // The ordinary named-target resolver selects specialists. Self-targeting
        // must also support NyxBot and preserve an org caller's live authority.
        Box::pin(crate::services::org_agent_service::chat_agent(
            &state.db, chat,
        ))
        .await?
    } else {
        super::assistant_team::target_agent(state, &chat.user_id, requested).await?
    };
    if !chat.is_orchestrator() && agent.id != chat.agent_id {
        return Err(AppError::MachineNotAllowed);
    }
    if args["selection"].is_null() {
        return Ok((
            json!({"machines":Box::pin(options(state,&chat.user_id,&agent.id)).await?}),
            false,
        ));
    }
    let node = args["machine"]
        .as_str()
        .ok_or_else(|| AppError::ValidationError("machine ID required".into()))?;
    let selection: Selection = serde_json::from_value(args["selection"].clone())
        .map_err(|_| AppError::ValidationError("Invalid capability selection".into()))?;
    if selection.mode.as_deref() == Some("shared_legacy") {
        return Ok((
            json!({"status":"selection_required", "message":"Only the owner can explicitly approve shared legacy access in Assistant → Machines after reviewing the warning.", "settings_path":crate::services::assistant_links::AssistantPage::MachineSettings {node}.path(), "warning":nyxid_machine::context::SHARED_LEGACY_WARNING}),
            true,
        ));
    }
    if !crate::services::feature_flag_service::personal_flag_enabled(
        &state.db,
        &chat.user_id,
        access::FLAG,
    )
    .await?
    {
        return Err(AppError::ValidationError(
            "Machine capability editing is not enabled; existing restrictions still apply".into(),
        ));
    }
    let policy = Box::pin(access::policy(&state.db, &agent.id)).await?;
    if selection.expected_revision != policy.revision {
        return Err(AppError::Conflict("Machine access changed; reload".into()));
    }
    let machine = Box::pin(options(state, &chat.user_id, &agent.id))
        .await?
        .into_iter()
        .find(|option| option.node_id == node)
        .ok_or(AppError::MachineNotAllowed)?;
    if !machine.can_edit {
        return Err(AppError::MachineNotAllowed);
    }
    if !machine.protocol_v2 {
        return Err(AppError::MachineAuthorityUnsupported);
    }
    if !selection.capabilities.valid() || !selection.capabilities.subset_of(machine.ceiling) {
        return Err(AppError::MachineCapabilityDisabled);
    }
    if selection.mode.is_some()
        && !crate::services::feature_flag_service::personal_flag_enabled(
            &state.db,
            &chat.user_id,
            access::CONTEXT_FLAG,
        )
        .await?
    {
        return Err(AppError::ValidationError(
            "Machine context setup is not enabled; existing separation still applies".into(),
        ));
    }
    if selection
        .mode
        .as_deref()
        .is_some_and(|mode| !matches!(mode, "separated" | "automatic" | "require_separated"))
    {
        return Err(AppError::ValidationError("Choose automatic or require_separated; shared legacy requires the human settings action card".into()));
    }
    let recorded_choice_usable = machine.separation_choice
        == Some(nyxid_machine::context::Choice::SharedLegacy)
        || (machine.separation_choice.is_some()
            && machine
                .separated
                .as_ref()
                .is_some_and(|support| support.available)
            && crate::services::feature_flag_service::personal_flag_enabled(
                &state.db,
                &chat.user_id,
                access::CONTEXT_FLAG,
            )
            .await?);
    if selection.mode.is_none() && machine.selection_required && !recorded_choice_usable {
        return Ok((
            json!({"status":"selection_required", "message":machine.selection_reason, "settings_path":crate::services::assistant_links::AssistantPage::MachineSettings {node}.path(), "warning":nyxid_machine::context::SHARED_LEGACY_WARNING}),
            true,
        ));
    }
    if selection.mode.is_some() && machine.separated.as_ref().is_none_or(|s| !s.available) {
        return Err(AppError::ValidationError(access::selection_message(
            machine
                .separated
                .as_ref()
                .and_then(|support| support.reason.as_deref())
                .unwrap_or("separated_capabilities_not_reported"),
        )));
    }
    let old = policy.assignments.get(node).cloned().unwrap_or_default();
    let changes_mode = selection
        .mode
        .as_ref()
        .is_some_and(|mode| *mode != old.mode);
    let widens = changes_mode
        || !selection.capabilities.subset_of(old.capabilities)
        || match (&old.saved_login_ids, &selection.saved_login_ids) {
            (Some(old), Some(new)) => new.iter().any(|id| !old.contains(id)),
            (Some(_), None) => true,
            _ => false,
        };
    let mut auto_allowed = None;
    let mut receipt_summary = String::new();
    if widens || !chat.is_orchestrator() {
        let tool = "nyxid__machine_capabilities";
        let approved = if let Some(id) = args["acknowledgement_id"].as_str() {
            acks::consume_action(&state.db, chat, id, tool, args).await?
        } else {
            false
        };
        if !approved {
            let login_scope = selection.saved_login_ids.as_ref().map_or_else(
                || "inherit the agent's saved-login grants".to_owned(),
                |ids| format!("limit saved logins to {} selected", ids.len()),
            );
            let mode_note = if changes_mode {
                " Separate workspace and browser uses fresh profiles; full isolation requires a separate machine container or VM. Changing mode stops current work and does not copy files or cookies."
            } else {
                ""
            };
            receipt_summary = format!(
                "Change {} on machine {}: shell={}, files={}, browser={}, computer={}, developer browser={}; {}. Current work for this agent on this machine will stop.{mode_note}",
                agent.name,
                machine.name,
                selection.capabilities.shell,
                selection.capabilities.files,
                selection.capabilities.browser,
                selection.capabilities.computer,
                selection.capabilities.developer_browser,
                login_scope
            );
            if chat.is_orchestrator() {
                let gate = acks::confirmation_needed(
                    &state.db,
                    chat,
                    acks::ActionFacts::of(acks::OwnerActionClass::Sensitive),
                    false,
                )
                .await?;
                auto_allowed = gate.auto_allowed();
                if let Some(need) = gate.ask()
                    && let Some(refusal) =
                        acks::confirm_action(&state.db, chat, tool, args, &need, &receipt_summary)
                            .await?
                {
                    return Ok((refusal, true));
                }
            } else {
                if !chat.involved() {
                    acks::audit_missing_access(
                        &state.db,
                        chat,
                        Some(node),
                        crate::services::assistant_access_policy::AccessArea::MachineCapabilities
                            .scope(),
                    )
                    .await;
                    return Ok((
                        crate::services::assistant_access_policy::missing_access(
                            crate::services::assistant_access_policy::AccessArea::MachineCapabilities,
                            Some(&machine.name),
                            &agent.id,
                            None,
                        ),
                        true,
                    ));
                }
                let routed =
                    crate::services::assistant_settings_service::get(&state.db, &chat.user_id)
                        .await
                        .map(|s| {
                            chat.access_request_allowed_with_mode(s.specialist_access_requests)
                        })
                        .unwrap_or(false);
                if !routed {
                    acks::audit_access_request_denied(
                        &state.db,
                        chat,
                        Some(node),
                        "machine_capabilities",
                    )
                    .await;
                    return Ok((acks::access_request_denied(), true));
                }
                if acks::effective_access_mode(&state.db, chat).await?
                    == crate::models::assistant_settings::AccessMode::Autopilot
                {
                    let (request, created) = acks::request_tracked(
                        &state.db, chat, acks::Request {
                            kind: "machine", service: Some((node, node, &machine.name)),
                            tool: Some(tool), arguments: Some(args),
                            summary: &format!("{receipt_summary} Desired selection: {}. After this request is decided, the current machine policy is inspected and these capabilities are applied with nyxid__machine_capabilities.", args["selection"]),
                            platform: false,
                        }).await?;
                    if created {
                        super::assistant_team::permission_requested(state, chat, &request).await;
                    }
                    return Ok((acks::refusal(&request), true));
                }
                let card = acks::request(
                    &state.db,
                    chat,
                    acks::Request {
                        kind: "action",
                        service: None,
                        tool: Some(tool),
                        arguments: Some(args),
                        summary: &receipt_summary,
                        platform: false,
                    },
                )
                .await?;
                return Ok((acks::refusal(&card), true));
            }
        }
    }
    let policy = Box::pin(access::configure(
        &state.db,
        &chat.user_id,
        &agent.id,
        node,
        selection,
    ))
    .await?;
    if let Some(auto) = auto_allowed {
        acks::record_auto_allowed(
            &state.db,
            chat,
            "nyxid__machine_capabilities",
            args,
            &auto,
            &receipt_summary,
        )
        .await;
    }
    crate::services::audit_service::log_async(
        state.db.clone(),
        Some(chat.user_id.clone()),
        "machine_capabilities_changed".into(),
        Some(json!({"agent_id":agent.id,"node_id":node,"revision":policy.revision})),
        None,
        None,
        None,
        None,
    );
    Ok((
        json!({"revision":policy.revision,"machine":node,"revocation":"Earlier commands stop after machine acknowledgement or the reported recovery time. Reconnect and refresh machine status; browser cleanup requires acknowledgement"}),
        false,
    ))
}
