use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::{Deserialize, Serialize};

use crate::services::{
    audit_service, ownership_transfer_access as access,
    ownership_transfer_service::{self as transfers, ResourceKind, TransferCommand},
};
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::ownership_transfer::CloseOutcome,
    mw::auth::AuthUser,
};

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct ResourceQuery {
    pub owner_user_id: Option<String>,
    pub search: Option<String>,
    #[serde(default)]
    pub offset: u64,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ResourceItem {
    pub id: String,
    pub name: String,
    pub owner_user_id: String,
    pub owner_name: Option<String>,
    pub owner_email: Option<String>,
    pub platform: Option<String>,
    pub slug: Option<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ResourceListResponse {
    pub items: Vec<ResourceItem>,
    pub next_offset: Option<u64>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewRequest {
    pub include_memory: Option<bool>,
    pub new_owner_user_id: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TransferRequest {
    pub include_memory: Option<bool>,
    pub new_owner_user_id: String,
    pub request_id: String,
    pub expected_version: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct PreviewResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    automation: Option<transfers::automation::Manifest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection: Option<transfers::connection::Manifest>,
    specialist: Option<transfers::specialist::Manifest>,
    pub resource_kind: ResourceKind,
    pub resource_id: String,
    pub name: String,
    pub previous_owner_user_id: String,
    pub previous_owner_name: String,
    pub new_owner_user_id: String,
    pub destination_name: String,
    pub destination_type: String,
    pub version: String,
    pub routes_to_retire: u64,
    pub blockers: Vec<String>,
    pub effects: Vec<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct TransferResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handover: Option<handover::Receipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination_automation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reconfigure_webhook: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reset_policies: Vec<crate::models::trigger_schedule::AutomationPolicyReset>,
    pub pending: bool,
    pub transfer_id: String,
    pub resource_kind: String,
    pub resource_id: String,
    pub previous_owner_user_id: String,
    pub new_owner_user_id: String,
    pub retired_routes: u64,
    pub channels_paused: bool,
}

#[utoipa::path(get, path = "/api/v1/admin/ownership/{kind}",
    params(("kind" = ResourceKind, Path), ResourceQuery),
    responses((status = 200, body = ResourceListResponse), (status = 403, description = "NyxID admin required")),
    tag = "Ownership")]
pub async fn list_resources(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(kind): Path<ResourceKind>,
    Query(query): Query<ResourceQuery>,
) -> AppResult<Json<ResourceListResponse>> {
    let admin = transfers::require_platform_admin(&state.db, &auth.user_id.to_string()).await?;
    super::admin_helpers::require_privileged_session(&state, &auth, &admin).await?;
    if query.offset > 100_000 {
        return Err(AppError::ValidationError("Offset is too large".into()));
    }
    let rows = transfers::list_resources(
        &state.db,
        kind,
        query.owner_user_id.as_deref(),
        query.search.as_deref(),
        query.offset,
    )
    .await?;
    let next_offset = (rows.len() > 50).then_some(query.offset + 50);
    let mut items: Vec<ResourceItem> = rows
        .into_iter()
        .take(50)
        .map(|row| {
            let field = |name| row.get_str(name).ok().map(str::to_owned);
            ResourceItem {
                id: field("_id").unwrap_or_default(),
                name: field("name").or_else(|| field("label")).unwrap_or_default(),
                owner_user_id: field("owner_user_id")
                    .or_else(|| field("user_id"))
                    .or_else(|| field("created_by"))
                    .unwrap_or_default(),
                owner_name: None,
                owner_email: None,
                platform: field("platform"),
                slug: field("slug"),
            }
        })
        .collect();
    if !items.is_empty() {
        let owner_ids: Vec<&str> = items
            .iter()
            .map(|item| item.owner_user_id.as_str())
            .collect();
        let owners = transfers::owner_identities(&state.db, &owner_ids).await?;
        for item in &mut items {
            if let Some(owner) = owners.get(&item.owner_user_id) {
                item.owner_name = owner.name.clone();
                item.owner_email = owner.email.clone();
            }
        }
    }
    Ok(Json(ResourceListResponse { items, next_offset }))
}

#[utoipa::path(post, operation_id = "admin_ownership_preview", path = "/api/v1/ownership/{kind}/{id}/preview",
    params(("kind" = ResourceKind, Path), ("id" = String, Path)), request_body = PreviewRequest,
    responses((status = 200, body = PreviewResponse), (status = 403, description = "Asset owner, organization admin, or platform admin required")),
    tag = "Ownership")]
pub async fn preview(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((kind, id)): Path<(ResourceKind, String)>,
    Json(body): Json<PreviewRequest>,
) -> AppResult<Json<PreviewResponse>> {
    auth.ensure_write_scope()?;
    let platform_access = ownership_platform_access(&state, &auth, kind).await?;
    let options = specialist_options(&state, kind, body.include_memory)?;
    let preview = transfers::preview_with_platform(
        &state.db,
        Some(&state.encryption_keys),
        &auth.user_id.to_string(),
        auth.api_key_id.as_deref(),
        first_party(&auth, kind),
        kind,
        &id,
        &body.new_owner_user_id,
        state.config.channel_relay_max_bots_per_user,
        platform_access,
        &options,
    )
    .await?;
    let effects = match kind {
        ResourceKind::Connection => vec![
            "The connection, endpoint and app credential move with their exact slug and labels.".into(),
            "Existing grants and history stay with the sender. Provider-side copies remain valid.".into(),
        ],
        ResourceKind::Automation | ResourceKind::Specialist=>Vec::new(),
        ResourceKind::Service => vec![
            "Catalog ownership changes; shared service configuration remains managed by NyxID admins.".into(),
            "Existing connections, credentials, visibility, platform-key grants and pricing are preserved.".into(),
        ],
        ResourceKind::ChannelBot => {
            let mut effects = Vec::new();
            if preview.moves_oauth_credential {
                effects.push("The bot's dedicated X connection moves to the new owner. The connected X account and existing token copies are unchanged.".into());
            } else {
                effects.push("The bot's stored credentials move with it. Provider-side account ownership and existing token copies do not change.".into());
            }
            effects.extend([
                "Existing routes are permanently retired. The destination must assign its own agents before messages can be delivered.".into(),
                "Historical conversations and message metadata stay with the previous owner. Already-dispatched external work may finish.".into(),
            ]);
            effects
        }
    };
    Ok(Json(PreviewResponse {
        automation: preview.automation,
        connection: preview.connection,
        specialist: preview.specialist,
        resource_kind: preview.kind,
        resource_id: preview.resource_id,
        name: preview.name,
        previous_owner_user_id: preview.previous_owner_user_id,
        previous_owner_name: preview.previous_owner_name,
        new_owner_user_id: preview.new_owner_user_id,
        destination_name: preview.destination_name,
        destination_type: preview.destination_type.into(),
        version: preview.version,
        routes_to_retire: preview.routes_to_retire,
        blockers: preview.blockers,
        effects,
    }))
}

#[utoipa::path(post, path = "/api/v1/ownership/{kind}/{id}/transfer",
    params(("kind" = ResourceKind, Path), ("id" = String, Path)), request_body = TransferRequest,
    responses((status = 202, body = TransferResponse), (status = 200, body = TransferResponse), (status = 403, description = "Asset owner, organization admin, or platform admin required"),
        (status = 409, description = "Stale preview or unsupported transfer")),
    tag = "Ownership")]
pub async fn transfer(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((kind, id)): Path<(ResourceKind, String)>,
    Json(body): Json<TransferRequest>,
) -> AppResult<(axum::http::StatusCode, Json<TransferResponse>)> {
    auth.ensure_write_scope()?;
    let platform_access = ownership_platform_access(&state, &auth, kind).await?;
    let actor = auth.user_id.to_string();
    let receipt = transfers::transfer_with_platform(
        &state.db,
        Some(&state.encryption_keys),
        TransferCommand {
            actor: &actor,
            api_key_id: auth.api_key_id.as_deref(),
            first_party_human: first_party(&auth, kind),
            kind,
            resource_id: &id,
            destination: &body.new_owner_user_id,
            request_id: &body.request_id,
            expected_version: &body.expected_version,
            capacity: state.config.channel_relay_max_bots_per_user,
        },
        platform_access,
        transfers::TransferDecision::Propose {
            audit_actor: audit_service::AuditActor::from_auth_user(&auth),
            session_id: auth.session_id.map(|id| id.to_string()),
        },
        specialist_options(&state, kind, body.include_memory)?,
    )
    .await?;
    match receipt {
        transfers::TransferOutcome::Pending(p) => Ok((
            axum::http::StatusCode::ACCEPTED,
            Json(TransferResponse {
                handover: None,
                destination_automation_id: None,
                reconfigure_webhook: None,
                reset_policies: Vec::new(),
                pending: true,
                transfer_id: p.request_id,
                resource_kind: p.resource_kind,
                resource_id: p.resource_id,
                previous_owner_user_id: p.previous_owner_user_id,
                new_owner_user_id: p.new_owner_user_id,
                retired_routes: 0,
                channels_paused: false,
            }),
        )),
        transfers::TransferOutcome::Completed(receipt) => {
            let legacy = receipt.accepted_by.is_none();
            let response = completed_response(receipt, &actor);
            if legacy {
                audit_service::log_actor_event(
                    state.db.clone(),
                    &audit_service::AuditActor::from_auth_user(&auth),
                    "admin_ownership_transferred",
                    Some(serde_json::json!(&response)),
                )
                .await?;
            }
            Ok((axum::http::StatusCode::OK, Json(response)))
        }
    }
}

fn completed_response(
    receipt: crate::models::ownership_transfer::OwnershipTransfer,
    viewer: &str,
) -> TransferResponse {
    TransferResponse {
        handover: handover::receipt(&receipt),
        destination_automation_id: receipt.destination_automation_id.filter(|_| {
            receipt.accepted_by.as_deref() == Some(viewer) && receipt.new_owner_user_id == viewer
        }),
        reset_policies: receipt.reset_policies,
        reconfigure_webhook: receipt.reconfigure_webhook,
        pending: false,
        transfer_id: receipt.id,
        resource_kind: receipt.resource_kind,
        resource_id: receipt.resource_id,
        previous_owner_user_id: receipt.previous_owner_user_id,
        new_owner_user_id: receipt.new_owner_user_id,
        retired_routes: receipt.retired_routes,
        channels_paused: false,
    }
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct IncomingTransfer {
    #[serde(skip_serializing_if = "Option::is_none")]
    takeover_admin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    handover_summary: Option<handover::Summary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    automation: Option<transfers::automation::Manifest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sender_display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sender_email: Option<String>,
    blockers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    specialist: Option<transfers::specialist::Manifest>,
    invitation_id: String,
    resource_name: String,
    resource_id: String,
    resource_kind: String,
    previous_owner_user_id: String,
    new_owner_user_id: String,
    routes_to_retire: u64,
    expires_at: String,
}

#[utoipa::path(get, path = "/api/v1/ownership/incoming",
    responses((status = 200, body = Vec<IncomingTransfer>), (status = 403, description = "First-party human session required")),
    tag = "Ownership")]
pub async fn incoming(
    State(state): State<AppState>,
    auth: AuthUser,
) -> AppResult<Json<Vec<IncomingTransfer>>> {
    crate::mw::auth::require_first_party_human(&auth)?;
    let mut rows = transfers::consent::incoming(&state.db, &auth.user_id.to_string()).await?;
    rows.retain(|row| {
        !matches!(
            row.resource_kind.as_str(),
            "connection" | "automation" | "handover"
        ) || auth.session_id.is_some()
    });
    let sender_ids: Vec<_> = rows
        .iter()
        .filter(|row| {
            matches!(
                row.resource_kind.as_str(),
                "connection" | "specialist" | "automation" | "handover"
            )
        })
        .flat_map(|row| {
            [
                row.previous_owner_user_id.as_str(),
                row.actor_user_id.as_str(),
            ]
        })
        .collect();
    let senders = if sender_ids.is_empty() {
        Default::default()
    } else {
        transfers::owner_identities(&state.db, &sender_ids).await?
    };
    let mut incoming = Vec::new();
    for row in rows {
        let mut blockers = Vec::new();
        let mut automation = None;
        if row.resource_kind == "automation" {
            match Box::pin(transfers::automation::incoming(
                &state.db,
                &row,
                &auth.user_id.to_string(),
            ))
            .await
            {
                Ok(review) => automation = Some(review),
                Err(AppError::Conflict(reason)) => blockers.push(reason),
                Err(_) => blockers
                    .push("Automation review is unavailable. Refresh before accepting.".into()),
            }
        }
        let mut specialist = None;
        if row.resource_kind == "specialist" {
            let options = specialist_options(&state, ResourceKind::Specialist, row.include_memory)?;
            match Box::pin(transfers::specialist::recipient_review(
                &state.db,
                &row,
                &auth.user_id.to_string(),
                &options,
                state.config.channel_relay_max_bots_per_user,
            ))
            .await
            {
                Ok(preview) => {
                    blockers = preview.blockers;
                    specialist = preview.specialist;
                }
                Err(AppError::Conflict(_) | AppError::NotFound(_)) => {
                    blockers.push("The offer changed. Ask the sender for a new transfer.".into())
                }
                Err(AppError::Forbidden(_)) => {
                    blockers.push("Specialist transfer access is unavailable.".into())
                }
                Err(_) => {
                    blockers.push("Specialist review is temporarily unavailable. Try again.".into())
                }
            }
        }
        let sender = senders.get(&row.previous_owner_user_id).filter(|_| {
            matches!(
                row.resource_kind.as_str(),
                "connection" | "specialist" | "automation" | "handover"
            )
        });
        incoming.push(IncomingTransfer {
            takeover_admin: row
                .handover
                .as_ref()
                .and_then(|h| h.takeover.as_ref())
                .map(|_| {
                    senders
                        .get(&row.actor_user_id)
                        .and_then(|u| u.name.clone())
                        .unwrap_or_else(|| row.actor_user_id.clone())
                }),
            handover_summary: handover::summary(&row),
            automation,
            sender_display_name: sender.and_then(|s| s.name.clone()),
            sender_email: sender.and_then(|s| s.email.clone()),
            blockers,
            invitation_id: row.invitation_id,
            resource_name: row.resource_name,
            resource_id: row.resource_id,
            resource_kind: row.resource_kind,
            previous_owner_user_id: row.previous_owner_user_id,
            new_owner_user_id: row.new_owner_user_id,
            routes_to_retire: row.routes_to_retire,
            expires_at: row.expires_at.to_rfc3339(),
            specialist,
        });
    }
    Ok(Json(incoming))
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct OutgoingTransfer {
    #[serde(skip_serializing_if = "Option::is_none")]
    takeover_org_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    handover_summary: Option<handover::Summary>,
    invitation_id: String,
    resource_name: String,
    resource_id: String,
    resource_kind: String,
    previous_owner_user_id: String,
    new_owner_user_id: String,
    expires_at: String,
}

async fn sender_access(
    state: &AppState,
    auth: &AuthUser,
) -> AppResult<access::OwnershipPlatformAccess> {
    auth.ensure_write_scope()?;
    if matches!(auth.auth_method, crate::mw::auth::AuthMethod::ApiKey) && auth.api_key_id.is_some()
    {
        return Ok(access::OwnershipPlatformAccess::Absent);
    }
    crate::mw::auth::require_first_party_human(auth)?;
    platform_session_access(state, auth).await
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct OutgoingPage {
    pub items: Vec<OutgoingTransfer>,
    pub next_cursor: Option<String>,
}

#[utoipa::path(get, path = "/api/v1/ownership/outgoing",
    params(transfers::consent::OutgoingQuery),
    responses((status = 200, body = OutgoingPage), (status = 400, description = "Invalid page"),
        (status = 403, description = "Sender authority required")),
    tag = "Ownership")]
pub async fn outgoing(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<transfers::consent::OutgoingQuery>,
) -> AppResult<Json<OutgoingPage>> {
    let platform = sender_access(&state, &auth).await?;
    let actor = audit_service::AuditActor::from_auth_user(&auth);
    let session = auth.session_id.map(|id| id.to_string());
    let (offers, next_cursor) =
        transfers::consent::outgoing(&state.db, &actor, session.as_deref(), platform, query)
            .await?;
    let mut items = Vec::new();
    for row in offers {
        items.push(OutgoingTransfer {
            takeover_org_id: row
                .handover
                .as_ref()
                .and_then(|h| h.takeover.as_ref())
                .map(|d| d.org_id.clone()),
            handover_summary: handover::summary(&row),
            invitation_id: row.invitation_id,
            resource_name: row.resource_name,
            resource_kind: row.resource_kind,
            resource_id: row.resource_id,
            previous_owner_user_id: row.previous_owner_user_id,
            new_owner_user_id: row.new_owner_user_id,
            expires_at: row.expires_at.to_rfc3339(),
        });
    }
    Ok(Json(OutgoingPage { next_cursor, items }))
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DecisionResponse {
    invitation_id: String,
    outcome: &'static str,
}

async fn close_offer(
    state: AppState,
    auth: AuthUser,
    invitation: String,
    outcome: CloseOutcome,
) -> AppResult<Json<DecisionResponse>> {
    let platform = match outcome {
        CloseOutcome::Withdrawn => sender_access(&state, &auth).await?,
        CloseOutcome::Declined => {
            crate::mw::auth::require_first_party_human(&auth)?;
            access::OwnershipPlatformAccess::Absent
        }
    };
    let action = transfers::consent::Closure {
        actor: audit_service::AuditActor::from_auth_user(&auth),
        invitation,
        outcome,
        platform,
        session_id: auth.session_id.map(|sid| sid.to_string()),
    };
    let target = transfers::consent::close(&state.db, &action).await?;
    let response = DecisionResponse {
        invitation_id: action.invitation.clone(),
        outcome: match outcome {
            CloseOutcome::Declined => "declined",
            CloseOutcome::Withdrawn => "withdrawn",
        },
    };
    if let Some(row) = target
        && !matches!(
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                transfers::consent::notify(&state, &row, &action),
            )
            .await,
            Ok(Ok(()))
        )
    {
        tracing::warn!("Ownership decision notification unavailable");
    }
    Ok(Json(response))
}

#[utoipa::path(post, operation_id = "admin_ownership_decline", path = "/api/v1/ownership/incoming/{invitation_id}/decline",
    params(("invitation_id" = String, Path)),
    responses((status = 200, body = DecisionResponse), (status = 403, description = "Invalid session or scope"),
        (status = 404, description = "Transfer unavailable"), (status = 409, description = "Transfer decided"),
        (status = 410, description = "Transfer expired"), (status = 503, description = "Closure readiness unavailable")), tag = "Ownership")]
pub async fn decline(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<DecisionResponse>> {
    close_offer(state, auth, id, CloseOutcome::Declined).await
}

#[utoipa::path(post, path = "/api/v1/ownership/outgoing/{invitation_id}/withdraw",
    params(("invitation_id" = String, Path)),
    responses((status = 200, body = DecisionResponse), (status = 403, description = "Invalid session or scope"),
        (status = 404, description = "Transfer unavailable"), (status = 409, description = "Transfer decided"),
        (status = 410, description = "Transfer expired"), (status = 503, description = "Closure readiness unavailable")), tag = "Ownership")]
pub async fn withdraw(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<DecisionResponse>> {
    close_offer(state, auth, id, CloseOutcome::Withdrawn).await
}

fn specialist_options(
    state: &AppState,
    kind: ResourceKind,
    memory: Option<bool>,
) -> AppResult<transfers::specialist::Options> {
    if memory.is_some() && kind != ResourceKind::Specialist {
        return Err(AppError::ValidationError(
            "Memory is only available for specialists".into(),
        ));
    }
    Ok(transfers::specialist::Options {
        state: (kind == ResourceKind::Specialist).then(|| std::sync::Arc::new(state.clone())),
        memory,
        pin_check: Some(super::agent_skills::transfer_pins),
        cancel: Some(|state, owner, id| {
            Box::pin(
                super::assistant_nyxagent::survivor::cancel_before_revocation(
                    state,
                    owner,
                    mongodb::bson::doc! {"agent_id":id},
                ),
            )
        }),
        ..Default::default()
    })
}

#[derive(Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AcceptRequest {
    #[serde(default)]
    pub grant_mappings: std::collections::BTreeMap<String, String>,
}

#[utoipa::path(post, path = "/api/v1/ownership/incoming/{id}/accept",
    params(("id" = String, Path, description = "Invitation ID from the recipient's inbox")),
    responses((status = 200, body = TransferResponse), (status = 404, description = "Transfer unavailable"),
        (status = 409, description = "Transfer requires a fresh preview")),
    tag = "Ownership")]
pub async fn accept(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    body: Option<Json<AcceptRequest>>,
) -> AppResult<Json<TransferResponse>> {
    crate::mw::auth::require_first_party_human(&auth)?;
    let recipient = auth.user_id.to_string();
    let mappings = body.map(|Json(req)| req.grant_mappings).unwrap_or_default();
    if let Some(receipt) =
        transfers::specialist::replay(&state.db, &id, &recipient, &mappings).await?
    {
        return Box::pin(accepted_response(&state, &recipient, receipt)).await;
    }
    if auth.session_id.is_some()
        && mappings.is_empty()
        && let Some(receipt) = transfers::automation::replay(&state.db, &id, &recipient).await?
    {
        return Ok(Json(completed_response(receipt, &recipient)));
    }
    if auth.session_id.is_some()
        && mappings.is_empty()
        && let Some(receipt) = handover::replay(&state.db, &id, &recipient).await?
    {
        return Box::pin(accepted_response(&state, &recipient, receipt)).await;
    }
    let row = transfers::consent::for_recipient(&state.db, &id, &recipient).await?;
    if row.resource_kind == "handover" {
        if !mappings.is_empty() {
            return Err(AppError::ValidationError(
                "Handovers require one decision.".into(),
            ));
        }
        let session = human_session(&auth)?;
        let options = specialist_options(&state, ResourceKind::Specialist, None)?;
        let actor = audit_service::AuditActor::from_auth_user(&auth);
        let receipt =
            match Box::pin(handover::accept(&state, &row, &actor, &session, &options)).await {
                Ok(r) => r,
                Err(e) => handover::replay(&state.db, &id, &recipient)
                    .await?
                    .ok_or(e)?,
            };
        return Box::pin(accepted_response(&state, &recipient, receipt)).await;
    }
    if matches!(
        row.resource_kind.as_str(),
        "connection" | "automation" | "handover"
    ) && (auth.session_id.is_none() || row.actor_session_id.is_none())
    {
        return Err(AppError::Forbidden(
            "A first-party session is required".into(),
        ));
    }
    let platform = if row.platform_authority {
        access::OwnershipPlatformAccess::Granted
    } else {
        access::OwnershipPlatformAccess::Absent
    };
    let kind = match row.resource_kind.as_str() {
        "automation" => ResourceKind::Automation,
        "connection" => ResourceKind::Connection,
        "service" => ResourceKind::Service,
        "channel_bot" => ResourceKind::ChannelBot,
        "specialist" => ResourceKind::Specialist,
        _ => return Err(AppError::Internal("Invalid transfer resource kind".into())),
    };
    let mut options = specialist_options(&state, kind, row.include_memory)?;

    options.mappings = mappings.clone();
    if kind == ResourceKind::Specialist {
        transfers::specialist::gate(&state.db, &row.actor_user_id).await?;
    }
    let outcome = Box::pin(transfers::transfer_with_platform(
        &state.db,
        Some(&state.encryption_keys),
        TransferCommand {
            actor: &row.actor_user_id,
            api_key_id: row.actor_api_key_id.as_deref(),
            first_party_human: row.first_party_human,
            kind,
            resource_id: &row.resource_id,
            destination: &row.new_owner_user_id,
            request_id: &row.request_id,
            expected_version: &row.preview_version,
            capacity: state.config.channel_relay_max_bots_per_user,
        },
        platform,
        transfers::TransferDecision::Accept {
            recipient_session: auth.session_id.map(|sid| sid.to_string()),
            invitation_id: id.clone(),
            recipient: audit_service::AuditActor::from_auth_user(&auth),
            enforce_admin_mfa: state.config.admin_mfa_enforcement
                == crate::config::AdminMfaEnforcement::Enforce,
        },
        options,
    ))
    .await;
    let receipt = match outcome {
        Ok(transfers::TransferOutcome::Completed(receipt)) => receipt,
        Ok(transfers::TransferOutcome::Pending(_)) => {
            return Err(AppError::Internal(
                "Transfer acceptance did not commit".into(),
            ));
        }
        Err(error) if kind == ResourceKind::Automation && mappings.is_empty() => {
            transfers::automation::replay(&state.db, &id, &recipient)
                .await?
                .ok_or(error)?
        }
        Err(error) if kind == ResourceKind::Specialist => {
            // A competing request may already have retired the source.
            transfers::specialist::replay(&state.db, &id, &recipient, &mappings)
                .await?
                .ok_or(error)?
        }
        Err(error) => return Err(error),
    };
    Box::pin(accepted_response(&state, &recipient, receipt)).await
}

async fn accepted_response(
    state: &AppState,
    recipient: &str,
    receipt: crate::models::ownership_transfer::OwnershipTransfer,
) -> AppResult<Json<TransferResponse>> {
    let mut paused = false;
    let agents = receipt
        .handover
        .iter()
        .flat_map(|h| &h.items)
        .filter(|i| i.kind == "specialist")
        .filter_map(|i| i.destination_id.as_ref());
    for agent in receipt.destination_agent_id.iter().chain(agents) {
        paused |= match Box::pin(
            crate::services::nyxbot_channel_connection_service::resume_transfer(
                state,
                agent,
                recipient,
                &super::nyxbot::GatewayConnection,
            ),
        )
        .await
        {
            Ok(paused) => paused,
            Err(_) => {
                tracing::warn!("Specialist channel setup requires repair");
                true
            }
        };
    }
    let live = handover::live_receipt(&state.db, recipient, &receipt).await?;
    let mut response = completed_response(receipt, recipient);
    response.handover = live;
    response.channels_paused = paused;
    Ok(Json(response))
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct TransferAuthorization {
    pub can_transfer: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub resource: Option<ResourceItem>,
}

#[utoipa::path(get, path = "/api/v1/ownership/{kind}/{id}/authorization",
    params(("kind" = ResourceKind, Path), ("id" = String, Path)),
    responses((status = 200, body = TransferAuthorization)), tag = "Ownership")]
pub async fn authorization(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((kind, id)): Path<(ResourceKind, String)>,
) -> AppResult<Json<TransferAuthorization>> {
    if matches!(auth.auth_method, crate::mw::auth::AuthMethod::Delegated) {
        return Ok(Json(TransferAuthorization {
            can_transfer: false,
            reason: Some("A first-party session is required.".into()),
            resource: None,
        }));
    }
    let platform_access = ownership_platform_access(&state, &auth, kind).await?;
    let result = access::require_resource_access_with_platform(
        &state.db,
        &auth.user_id.to_string(),
        auth.api_key_id.as_deref(),
        first_party(&auth, kind),
        kind,
        &id,
        platform_access,
    )
    .await;
    let resource = match result {
        Ok((owner, _, row)) if auth.can_write() => Some(ResourceItem {
            id,
            name: row
                .get_str("name")
                .or_else(|_| row.get_str("label"))
                .or_else(|_| row.get_str("slug"))
                .unwrap_or_default()
                .into(),
            owner_user_id: owner,
            owner_name: None,
            owner_email: None,
            platform: row.get_str("platform").ok().map(str::to_owned),
            slug: row.get_str("slug").ok().map(str::to_owned),
        }),
        Ok(_) => None,
        Err(AppError::NotFound(_)) => None,
        Err(AppError::ValidationError(_)) if kind == ResourceKind::Specialist => None,
        Err(AppError::SecurityReadinessUnavailable)
            if matches!(
                kind,
                ResourceKind::Connection | ResourceKind::Specialist | ResourceKind::Automation
            ) =>
        {
            None
        }
        Err(error)
            if !matches!(
                platform_access,
                access::OwnershipPlatformAccess::StepUp | access::OwnershipPlatformAccess::Denied
            ) && super::services_helpers::is_capability_denial(&error) =>
        {
            None
        }
        Err(error) => return Err(error),
    };
    Ok(Json(TransferAuthorization {
        can_transfer: resource.is_some(),
        reason: resource
            .is_none()
            .then(|| "This resource is unavailable for transfer.".into()),
        resource,
    }))
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct DestinationQuery {
    pub user_type: String,
    #[serde(default)]
    pub search: String,
    #[serde(default)]
    pub offset: u64,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DestinationItem {
    pub id: String,
    pub display_name: Option<String>,
    pub email: String,
    pub is_active: bool,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DestinationList {
    pub users: Vec<DestinationItem>,
    pub total: u64,
}

#[utoipa::path(get, path = "/api/v1/ownership/{kind}/{id}/destinations",
    params(("kind" = ResourceKind, Path), ("id" = String, Path), DestinationQuery),
    responses((status = 200, body = DestinationList), (status = 403, description = "Transfer authority required")), tag = "Ownership")]
pub async fn destinations(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((kind, id)): Path<(ResourceKind, String)>,
    Query(query): Query<DestinationQuery>,
) -> AppResult<Json<DestinationList>> {
    auth.ensure_write_scope()?;
    let platform_access = ownership_platform_access(&state, &auth, kind).await?;
    let actor = auth.user_id.to_string();
    let (owner, admin, _) = access::require_resource_access_with_platform(
        &state.db,
        &actor,
        auth.api_key_id.as_deref(),
        first_party(&auth, kind),
        kind,
        &id,
        platform_access,
    )
    .await?;
    let (rows, total) = access::destination_candidates_for_kind(
        kind,
        &state.db,
        &actor,
        &owner,
        admin,
        &query.user_type,
        &query.search,
        query.offset,
    )
    .await?;
    let users = rows
        .into_iter()
        .map(|row| DestinationItem {
            id: row.get_str("_id").unwrap_or_default().into(),
            display_name: row.get_str("display_name").ok().map(str::to_owned),
            email: row.get_str("email").unwrap_or_default().into(),
            is_active: true,
        })
        .collect();
    Ok(Json(DestinationList { users, total }))
}

use transfers::{handover, takeover};

fn initiator(auth: &AuthUser, org: String, source: String) -> AppResult<takeover::Initiator> {
    let session = human_session(auth)?;
    auth.ensure_write_scope()?;
    Ok(takeover::Initiator {
        admin: auth.user_id.to_string(),
        session,
        org,
        source,
    })
}

pub(crate) async fn departed_members(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(org): Path<String>,
    Query(query): Query<takeover::Query>,
) -> AppResult<Json<takeover::Page<takeover::Person>>> {
    let actor = initiator(&auth, org, String::new())?;
    Ok(Json(
        takeover::people(
            &state.db,
            &actor.org,
            &actor.admin,
            &actor.session,
            None,
            query,
        )
        .await?,
    ))
}
pub(crate) async fn takeover_recipients(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((org, source)): Path<(String, String)>,
    Query(query): Query<takeover::Query>,
) -> AppResult<Json<takeover::Page<takeover::Person>>> {
    let actor = initiator(&auth, org, source)?;
    Ok(Json(
        takeover::people(
            &state.db,
            &actor.org,
            &actor.admin,
            &actor.session,
            Some(actor.source),
            query,
        )
        .await?,
    ))
}
pub(crate) async fn takeover_inventory(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((org, source)): Path<(String, String)>,
    Query(query): Query<takeover::Query>,
) -> AppResult<Json<takeover::Page<handover::Choice>>> {
    let actor = initiator(&auth, org, source)?;
    Ok(Json(takeover::inventory(&state.db, &actor, query).await?))
}
pub(crate) async fn takeover_preview(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((org, source)): Path<(String, String)>,
    Json(input): Json<handover::Selection>,
) -> AppResult<Json<handover::Manifest>> {
    let actor = initiator(&auth, org, source)?;
    Ok(Json(
        Box::pin(handover::preview_for(
            &state,
            &actor.admin,
            &actor.session,
            input,
            Some(&actor),
        ))
        .await?,
    ))
}
pub(crate) async fn takeover_offer(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((org, source)): Path<(String, String)>,
    Json(input): Json<handover::Offer>,
) -> AppResult<(axum::http::StatusCode, Json<serde_json::Value>)> {
    let actor = initiator(&auth, org, source)?;
    let id = Box::pin(handover::offer_for(
        &state,
        &actor.admin,
        &actor.session,
        &input,
        Some(&actor),
    ))
    .await?;
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(serde_json::json!({"invitation_id":id,"pending":true})),
    ))
}
pub(crate) async fn takeover_history(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<takeover::Query>,
) -> AppResult<Json<takeover::Page<takeover::Notice>>> {
    human_session(&auth)?;
    Ok(Json(
        takeover::history(&state.db, &auth.user_id.to_string(), query).await?,
    ))
}
use transfers::reconnect;

pub(crate) async fn reconnect_review(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, slot)): Path<(String, String)>,
) -> AppResult<Json<reconnect::Review>> {
    human_session(&auth)?;
    Ok(Json(
        Box::pin(reconnect::review(
            &state.db,
            &auth.user_id.to_string(),
            &id,
            &slot,
        ))
        .await?,
    ))
}
#[derive(Serialize)]
pub(crate) struct ReconnectResult {
    connect_url: Option<String>,
}

pub(crate) async fn reconnect_confirm(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, slot)): Path<(String, String)>,
    Json(input): Json<reconnect::Confirm>,
) -> AppResult<Json<ReconnectResult>> {
    let link = Box::pin(reconnect::confirm(
        &state.db,
        &auth.user_id.to_string(),
        &human_session(&auth)?,
        &id,
        &slot,
        input,
    ))
    .await?;
    let connect_url = link
        .map(|l| {
            crate::services::connect_link_service::build_connect_url(
                &state.config.frontend_url,
                &l.raw_token,
            )
        })
        .transpose()?;
    Ok(Json(ReconnectResult { connect_url }))
}
fn human_session(auth: &AuthUser) -> AppResult<String> {
    crate::mw::auth::require_first_party_human(auth)?;
    auth.session_id
        .map(|id| id.to_string())
        .ok_or_else(|| AppError::Forbidden("A live first-party session is required.".into()))
}

pub(crate) async fn handover_authorization(
    State(state): State<AppState>,
    auth: AuthUser,
) -> AppResult<Json<TransferAuthorization>> {
    let can_transfer = human_session(&auth).is_ok()
        && auth.can_write()
        && handover::gate(&state.db, &auth.user_id.to_string())
            .await
            .is_ok();
    Ok(Json(TransferAuthorization {
        can_transfer,
        resource: None,
        reason: (!can_transfer).then(|| "Handovers are unavailable.".into()),
    }))
}
pub(crate) async fn handover_inventory(
    State(state): State<AppState>,
    auth: AuthUser,
) -> AppResult<Json<Vec<handover::Choice>>> {
    human_session(&auth)?;
    Ok(Json(
        handover::inventory(&state.db, &auth.user_id.to_string()).await?,
    ))
}
pub(crate) async fn handover_detail(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((direction, id)): Path<(String, String)>,
) -> AppResult<Json<handover::Manifest>> {
    let session = human_session(&auth)?;
    let options = specialist_options(&state, ResourceKind::Specialist, None)?;
    Ok(Json(
        Box::pin(handover::detail(
            &state,
            &auth.user_id.to_string(),
            &session,
            &direction,
            &id,
            &options,
        ))
        .await?,
    ))
}

pub(crate) async fn handover_receipts(
    State(state): State<AppState>,
    auth: AuthUser,
) -> AppResult<Json<Vec<handover::Receipt>>> {
    human_session(&auth)?;
    Ok(Json(
        handover::receipts(&state.db, &auth.user_id.to_string()).await?,
    ))
}
pub(crate) async fn preview_handover(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(input): Json<handover::Selection>,
) -> AppResult<Json<handover::Manifest>> {
    auth.ensure_write_scope()?;
    Ok(Json(
        Box::pin(handover::preview(
            &state,
            &auth.user_id.to_string(),
            &human_session(&auth)?,
            input,
        ))
        .await?,
    ))
}
pub(crate) async fn offer_handover(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(input): Json<handover::Offer>,
) -> AppResult<(axum::http::StatusCode, Json<serde_json::Value>)> {
    auth.ensure_write_scope()?;
    let id = Box::pin(handover::offer(
        &state,
        &auth.user_id.to_string(),
        &human_session(&auth)?,
        &input,
    ))
    .await?;
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(serde_json::json!({"invitation_id":id,"pending":true})),
    ))
}

fn first_party(auth: &AuthUser, kind: ResourceKind) -> bool {
    super::login_client_context::require_first_party_human(auth).is_ok()
        && (!matches!(kind, ResourceKind::Connection | ResourceKind::Automation)
            || auth.session_id.is_some())
}

async fn ownership_platform_access(
    state: &AppState,
    auth: &AuthUser,
    kind: ResourceKind,
) -> AppResult<access::OwnershipPlatformAccess> {
    // Agent Keys only exercise asset authority, even with a verified owner.
    if matches!(
        kind,
        ResourceKind::Connection | ResourceKind::Specialist | ResourceKind::Automation
    ) || auth.api_key_id.is_some()
    {
        return Ok(access::OwnershipPlatformAccess::Absent);
    }
    platform_session_access(state, auth).await
}

async fn platform_session_access(
    state: &AppState,
    auth: &AuthUser,
) -> AppResult<access::OwnershipPlatformAccess> {
    if state.config.admin_mfa_enforcement == crate::config::AdminMfaEnforcement::Off {
        return Ok(access::OwnershipPlatformAccess::Granted);
    }
    let Some(user) = state
        .db
        .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
        .find_one(mongodb::bson::doc! { "_id": auth.user_id.to_string(), "is_active": true })
        .await?
    else {
        return Ok(access::OwnershipPlatformAccess::Absent);
    };
    if !crate::services::role_service::resolve_platform_role(&state.db, &user)
        .await?
        .is_admin()
    {
        return Ok(access::OwnershipPlatformAccess::Absent);
    }
    Ok(
        match super::admin_helpers::privileged_session_denial(state, auth, &user).await {
            None => access::OwnershipPlatformAccess::Granted,
            Some(AppError::MfaStepUpRequired) => access::OwnershipPlatformAccess::StepUp,
            Some(_) => access::OwnershipPlatformAccess::Denied,
        },
    )
}
