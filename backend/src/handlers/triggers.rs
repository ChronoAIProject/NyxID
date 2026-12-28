use super::login_client_context::require_first_party_human;
use super::trigger_schedule_dto::ScheduleDto;
use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::handlers::creation::Creation;
use crate::models::trigger::{Trigger, TriggerDelivery, TriggerStatus, TriggerVerification};
use crate::models::trigger_delivery::{TriggerDeliveryRecord, TriggerDeliveryRecordStatus};
use crate::models::trigger_schedule::{OverlapPolicy, TriggerSource};
use crate::mw::auth::AuthUser;
use crate::services::idempotency_service;
use crate::services::trigger_schedule as schedules;
use crate::services::{audit_service, org_service, trigger_service};

#[derive(Debug, Deserialize, utoipa::ToSchema, Serialize)]
pub struct CreateTriggerRequest {
    pub watch_id: Option<String>,
    #[serde(default)]
    pub source: TriggerSource,
    #[serde(default)]
    pub schedule: Option<ScheduleDto>,
    #[serde(default)]
    pub overlap: OverlapPolicy,
    pub label: String,
    pub user_service_id: Option<String>,
    #[serde(default = "default_verification")]
    pub verification: TriggerVerification,
    pub delivery: TriggerDelivery,
    pub target_org_id: Option<String>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateTriggerRequest {
    pub schedule: Option<ScheduleDto>,
    pub overlap: Option<OverlapPolicy>,
    pub label: Option<String>,
    pub status: Option<TriggerStatus>,
    pub delivery: Option<TriggerDelivery>,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListTriggersQuery {
    pub org_id: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct TriggerResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub transfer_setup: Option<crate::models::trigger_schedule::TransferSetup>,
    pub source: TriggerSource,
    #[schema(required)]
    pub last_run: Option<RunResponse>,
    #[schema(required)]
    #[schema(value_type = Option<crate::api_docs::TriggerScheduleOutput>)]
    pub schedule: Option<ScheduleDto>,
    pub overlap: OverlapPolicy,
    pub next_runs: Vec<String>,
    #[schema(required)]
    pub next_run_at: Option<String>,
    #[schema(required)]
    pub pause_reason: Option<String>,
    pub id: String,
    pub user_id: String,
    pub label: String,
    #[schema(required)]
    pub user_service_id: Option<String>,
    pub status: TriggerStatus,
    pub verification: TriggerVerification,
    #[schema(value_type = crate::api_docs::TriggerDeliveryOutput)]
    pub delivery: TriggerDelivery,
    #[schema(required)]
    pub delivery_signing_key_id: Option<String>,
    #[schema(required)]
    pub inbound_url: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct CreateTriggerResponse {
    pub trigger: TriggerResponse,
    #[schema(required)]
    #[schema(value_type = Option<String>)]
    pub secret: Option<zeroize::Zeroizing<String>>,
    #[schema(required)]
    #[schema(value_type = Option<String>)]
    pub delivery_signing_secret: Option<zeroize::Zeroizing<String>>,
    #[schema(required)]
    pub delivery_signing_key_id: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct UpdateTriggerResponse {
    pub trigger: TriggerResponse,
    #[schema(required)]
    #[schema(value_type = Option<String>)]
    pub delivery_signing_secret: Option<zeroize::Zeroizing<String>>,
    #[schema(required)]
    pub delivery_signing_key_id: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ListTriggersResponse {
    pub triggers: Vec<TriggerResponse>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RotateTriggerSecretResponse {
    pub trigger: TriggerResponse,
    #[schema(value_type = String)]
    pub secret: zeroize::Zeroizing<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RotateTriggerDeliverySecretResponse {
    pub trigger: TriggerResponse,
    #[schema(value_type = String)]
    pub delivery_signing_secret: zeroize::Zeroizing<String>,
    pub key_id: String,
}
crate::errors::redacted_debug!(
    CreateTriggerResponse,
    UpdateTriggerResponse,
    RotateTriggerSecretResponse,
    RotateTriggerDeliverySecretResponse
);

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListTriggerDeliveriesQuery {
    #[serde(default = "default_page")]
    pub page: u64,
    #[serde(default = "default_per_page")]
    pub per_page: u64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct TriggerDeliveryResponse {
    pub event_id: String,
    pub status: TriggerDeliveryRecordStatus,
    pub attempts: u32,
    #[schema(required)]
    pub last_status_code: Option<u16>,
    #[schema(required)]
    pub failure_reason: Option<String>,
    pub replay_available: bool,
    pub created_at: String,
    pub updated_at: String,
    #[schema(required)]
    pub delivered_at: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ListTriggerDeliveriesResponse {
    pub deliveries: Vec<TriggerDeliveryResponse>,
    #[schema(required)]
    pub webhook: Option<WebhookDeliveryContext>,
    pub page: u64,
    pub per_page: u64,
    pub total: u64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct WebhookDeliveryContext {
    pub trigger_label: String,
    pub destination_origin: String,
    pub revision: i64,
    pub can_redeliver: bool,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ReplayTriggerDeliveryRequest {
    pub event_id: String,
    pub expected_revision: i64,
    pub expected_attempts: u32,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RedeliverTriggerResponse {
    pub delivery: TriggerDeliveryResponse,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DeleteTriggerResponse {
    pub message: &'static str,
}

#[utoipa::path(
    post, path = "/api/v1/triggers",
    request_body = CreateTriggerRequest,
    description = "With Idempotency-Key a completed retry returns 409 with the original trigger ID. The response never repeats verification or signing secrets. Rotate any lost secret explicitly.",
    params(("Idempotency-Key" = Option<String>, Header, description = "One unique key per creation. Retry the same request for 24 hours. See HTTP 409.")),
    responses((status = 200, body = CreateTriggerResponse)),
    tag = "Triggers"
)]
pub async fn create_trigger(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Creation(body, attempt): Creation<CreateTriggerRequest>,
) -> AppResult<Json<CreateTriggerResponse>> {
    let actor = auth_user.user_id.to_string();
    if body.source == TriggerSource::Schedule
        || matches!(body.delivery, TriggerDelivery::Assistant { .. })
    {
        require_first_party_human(&auth_user)?;
        if body.target_org_id.is_some() {
            return Err(AppError::ValidationError(
                "Assistant automations belong to a person".into(),
            ));
        }
        super::trigger_scheduler::validate_delivery(&state, &actor, &body.delivery).await?;
    }
    let owner = resolve_target_owner(&state, &actor, body.target_org_id.as_deref(), true).await?;
    let claim = Box::pin(idempotency_service::begin(
        &state.db, "triggers", &auth_user, &owner, attempt,
    ))
    .await?;
    let created = trigger_service::create(
        &state.db,
        &state.encryption_keys,
        trigger_service::CreateInput {
            setup_watch_id: body.watch_id,
            source: body.source,
            schedule: body.schedule.map(Into::into),
            overlap: body.overlap,
            user_id: owner,
            label: body.label,
            user_service_id: body.user_service_id,
            verification: body.verification,
            delivery: body.delivery,
        },
    )
    .await?;
    if let Some(claim) = claim {
        claim
            .complete(
                &created.trigger.id,
                !created.raw_secret.is_empty() || created.delivery_signing_secret.is_some(),
            )
            .await;
    }
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "trigger_created",
        Some(serde_json::json!({
            "trigger_id": &created.trigger.id,
            "owner_user_id": &created.trigger.user_id,
            "user_service_id": &created.trigger.user_service_id,
            "delivery_type": delivery_name(&created.trigger.delivery),
        })),
    );
    Ok(Json(CreateTriggerResponse {
        trigger: response(
            &state,
            created.trigger.clone(),
            &owner_timezone(&state, &created.trigger.user_id).await?,
        ),
        secret: (!created.raw_secret.is_empty()).then_some(created.raw_secret),
        delivery_signing_secret: created.delivery_signing_secret,
        delivery_signing_key_id: created.delivery_signing_key_id,
    }))
}

#[utoipa::path(
    get, path = "/api/v1/triggers",
    params(ListTriggersQuery),
    responses((status = 200, body = ListTriggersResponse)),
    tag = "Triggers"
)]
pub async fn list_triggers(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<ListTriggersQuery>,
) -> AppResult<Json<ListTriggersResponse>> {
    let actor = auth_user.user_id.to_string();
    let owner = resolve_target_owner(&state, &actor, query.org_id.as_deref(), false).await?;
    let triggers = trigger_service::list_for_owner(&state.db, &owner).await?;
    let zone = owner_timezone(&state, &owner).await?;
    let is_first_party = require_first_party_human(&auth_user).is_ok();
    let triggers = triggers
        .into_iter()
        .filter(|t| {
            is_first_party
                || (t.source == TriggerSource::Webhook
                    && !matches!(t.delivery, TriggerDelivery::Assistant { .. }))
        })
        .collect::<Vec<_>>();
    Ok(Json(ListTriggersResponse {
        triggers: triggers
            .into_iter()
            .map(|item| response(&state, item, &zone))
            .collect(),
    }))
}

#[utoipa::path(
    get, path = "/api/v1/triggers/{id}",
    params(("id" = String, Path)),
    responses((status = 200, body = TriggerResponse)),
    tag = "Triggers"
)]
pub async fn get_trigger(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<TriggerResponse>> {
    let trigger =
        trigger_service::get_for_actor(&state.db, &auth_user.user_id.to_string(), &id).await?;
    if trigger.source == TriggerSource::Schedule
        || matches!(trigger.delivery, TriggerDelivery::Assistant { .. })
    {
        require_first_party_human(&auth_user)?;
    }
    Ok(Json(response(
        &state,
        trigger.clone(),
        &owner_timezone(&state, &trigger.user_id).await?,
    )))
}

#[utoipa::path(
    patch, path = "/api/v1/triggers/{id}",
    params(("id" = String, Path)),
    request_body = UpdateTriggerRequest,
    responses((status = 200, body = UpdateTriggerResponse)),
    tag = "Triggers"
)]
pub async fn update_trigger(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<UpdateTriggerRequest>,
) -> AppResult<Json<UpdateTriggerResponse>> {
    let current =
        trigger_service::ensure_actor_can_write(&state.db, &auth_user.user_id.to_string(), &id)
            .await?;
    if current.source == TriggerSource::Schedule
        || matches!(current.delivery, TriggerDelivery::Assistant { .. })
        || body
            .delivery
            .as_ref()
            .is_some_and(|d| matches!(d, TriggerDelivery::Assistant { .. }))
    {
        require_first_party_human(&auth_user)?;
        if current.user_id != auth_user.user_id.to_string() {
            return Err(AppError::TriggerNotFound);
        }
        if let Some(delivery) = &body.delivery {
            super::trigger_scheduler::validate_delivery(&state, &current.user_id, delivery).await?;
        }
    }
    let mut changed_fields = Vec::new();
    if body.schedule.is_some() {
        changed_fields.push("schedule");
    }
    if body.overlap.is_some() {
        changed_fields.push("overlap");
    }
    if body.label.is_some() {
        changed_fields.push("label");
    }
    if body.status.is_some() {
        changed_fields.push("status");
    }
    if body.delivery.is_some() {
        changed_fields.push("delivery");
    }
    let requested_status = body.status;
    let updated = trigger_service::update(
        &state.db,
        &state.encryption_keys,
        &current,
        trigger_service::UpdateInput {
            schedule: body.schedule.map(Into::into),
            overlap: body.overlap,
            label: body.label,
            status: body.status,
            delivery: body.delivery,
        },
    )
    .await?;
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        match requested_status {
            Some(TriggerStatus::Disabled) => "trigger_paused",
            Some(TriggerStatus::Active) => "trigger_resumed",
            None => "trigger_updated",
        },
        Some(serde_json::json!({
            "trigger_id": &updated.trigger.id,
            "owner_user_id": &updated.trigger.user_id,
            "changed_fields": changed_fields,
        })),
    );
    Ok(Json(UpdateTriggerResponse {
        trigger: response(
            &state,
            updated.trigger.clone(),
            &owner_timezone(&state, &updated.trigger.user_id).await?,
        ),
        delivery_signing_secret: updated.delivery_signing_secret,
        delivery_signing_key_id: updated.delivery_signing_key_id,
    }))
}

#[utoipa::path(
    delete, path = "/api/v1/triggers/{id}",
    params(("id" = String, Path)),
    responses((status = 200, body = DeleteTriggerResponse)),
    tag = "Triggers"
)]
pub async fn delete_trigger(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<DeleteTriggerResponse>> {
    let current =
        trigger_service::ensure_actor_can_write(&state.db, &auth_user.user_id.to_string(), &id)
            .await?;
    if current.source == TriggerSource::Schedule
        || matches!(current.delivery, TriggerDelivery::Assistant { .. })
    {
        require_first_party_human(&auth_user)?;
    }
    trigger_service::delete(&state.db, &current).await?;
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "trigger_deleted",
        Some(serde_json::json!({ "trigger_id": id })),
    );
    Ok(Json(DeleteTriggerResponse {
        message: "Trigger deleted",
    }))
}

#[utoipa::path(
    post, path = "/api/v1/triggers/{id}/rotate-secret",
    description = "Idempotency-Key cannot replay the new ingress secret. A second rotation replaces it again.",
    params(("id" = String, Path)),
    responses((status = 200, body = RotateTriggerSecretResponse)),
    tag = "Triggers"
)]
pub async fn rotate_trigger_secret(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<RotateTriggerSecretResponse>> {
    let current =
        trigger_service::ensure_actor_can_write(&state.db, &auth_user.user_id.to_string(), &id)
            .await?;
    if current.source == TriggerSource::Schedule
        || matches!(current.delivery, TriggerDelivery::Assistant { .. })
    {
        require_first_party_human(&auth_user)?;
    }
    let (trigger, secret) =
        trigger_service::rotate_secret(&state.db, &state.encryption_keys, &current).await?;
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "trigger_secret_rotated",
        Some(serde_json::json!({ "trigger_id": &trigger.id, "owner_user_id": &trigger.user_id })),
    );
    Ok(Json(RotateTriggerSecretResponse {
        trigger: response(
            &state,
            trigger.clone(),
            &owner_timezone(&state, &trigger.user_id).await?,
        ),
        secret,
    }))
}

#[utoipa::path(
    post, path = "/api/v1/triggers/{id}/rotate-delivery-secret",
    description = "Idempotency-Key cannot replay the new delivery signing secret. A second rotation replaces it again.",
    params(("id" = String, Path)),
    responses((status = 200, body = RotateTriggerDeliverySecretResponse)),
    tag = "Triggers"
)]
pub async fn rotate_trigger_delivery_secret(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<RotateTriggerDeliverySecretResponse>> {
    let current =
        trigger_service::ensure_actor_can_write(&state.db, &auth_user.user_id.to_string(), &id)
            .await?;
    if current.source == TriggerSource::Schedule
        || matches!(current.delivery, TriggerDelivery::Assistant { .. })
    {
        require_first_party_human(&auth_user)?;
    }
    let rotated =
        trigger_service::rotate_delivery_secret(&state.db, &state.encryption_keys, &current)
            .await?;
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "trigger_delivery_secret_rotated",
        Some(serde_json::json!({
            "trigger_id": &rotated.trigger.id,
            "owner_user_id": &rotated.trigger.user_id,
            "key_id": &rotated.key_id,
        })),
    );
    Ok(Json(RotateTriggerDeliverySecretResponse {
        trigger: response(
            &state,
            rotated.trigger.clone(),
            &owner_timezone(&state, &rotated.trigger.user_id).await?,
        ),
        delivery_signing_secret: rotated.raw_secret,
        key_id: rotated.key_id,
    }))
}

#[utoipa::path(
    get, path = "/api/v1/triggers/{id}/deliveries",
    params(("id" = String, Path), ListTriggerDeliveriesQuery),
    responses((status = 200, body = ListTriggerDeliveriesResponse)),
    tag = "Triggers"
)]
pub async fn list_trigger_deliveries(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(id): Path<String>,
    Query(query): Query<ListTriggerDeliveriesQuery>,
) -> AppResult<Json<ListTriggerDeliveriesResponse>> {
    let (trigger, access) =
        trigger_service::get_for_actor_with_access(&state.db, &auth_user.user_id.to_string(), &id)
            .await?;
    if trigger.source == TriggerSource::Schedule
        || matches!(trigger.delivery, TriggerDelivery::Assistant { .. })
    {
        require_first_party_human(&auth_user)?;
    }
    let page = query.page.max(1);
    let per_page = query.per_page.clamp(1, 100);
    let (deliveries, total) =
        trigger_service::list_deliveries(&state.db, &id, page, per_page).await?;
    let webhook = match &trigger.delivery {
        TriggerDelivery::Webhook { url } => {
            reqwest::Url::parse(url)
                .ok()
                .map(|destination| WebhookDeliveryContext {
                    trigger_label: trigger.label.clone(),
                    destination_origin: destination.origin().ascii_serialization(),
                    revision: trigger.updated_at.timestamp_millis(),
                    can_redeliver: access.can_write(),
                })
        }
        _ => None,
    };
    Ok(Json(ListTriggerDeliveriesResponse {
        deliveries: deliveries.into_iter().map(delivery_response).collect(),
        webhook,
        page,
        per_page,
        total,
    }))
}

#[utoipa::path(
    post, path = "/api/v1/triggers/{id}/deliveries/{event_id}/redeliver",
    params(("id" = String, Path), ("event_id" = String, Path)),
    responses((status = 200, body = RedeliverTriggerResponse)),
    tag = "Triggers"
)]
pub async fn redeliver_trigger_delivery(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path((id, event_id)): Path<(String, String)>,
) -> AppResult<Json<RedeliverTriggerResponse>> {
    replay_delivery(state, auth_user, id, event_id, None).await
}

#[utoipa::path(
    post, path = "/api/v1/triggers/{id}/deliveries/replay",
    params(("id" = String, Path)),
    request_body = ReplayTriggerDeliveryRequest,
    responses((status = 200, body = RedeliverTriggerResponse)),
    tag = "Triggers"
)]
pub async fn replay_trigger_delivery(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(id): Path<String>,
    Json(request): Json<ReplayTriggerDeliveryRequest>,
) -> AppResult<Json<RedeliverTriggerResponse>> {
    require_first_party_human(&auth_user)?;
    let actor = auth_user.user_id.to_string();
    replay_delivery(
        state,
        auth_user,
        id,
        request.event_id,
        Some(trigger_service::ReplayExpectation {
            actor_id: &actor,
            revision: request.expected_revision,
            attempts: request.expected_attempts,
        }),
    )
    .await
}

async fn replay_delivery(
    state: AppState,
    auth_user: AuthUser,
    id: String,
    event_id: String,
    expectation: Option<trigger_service::ReplayExpectation<'_>>,
) -> AppResult<Json<RedeliverTriggerResponse>> {
    let trigger =
        trigger_service::ensure_actor_can_write(&state.db, &auth_user.user_id.to_string(), &id)
            .await?;
    if trigger.source == TriggerSource::Schedule
        || matches!(trigger.delivery, TriggerDelivery::Assistant { .. })
    {
        require_first_party_human(&auth_user)?;
    }
    let delivery = trigger_service::redeliver(
        &state.db,
        &state.encryption_keys,
        &trigger,
        &event_id,
        state
            .config
            .trigger_payload_max_bytes
            .saturating_add(trigger_service::TRIGGER_ENVELOPE_OVERHEAD_BYTES),
        expectation,
    )
    .await?;
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "trigger_delivery_redelivered",
        Some(
            serde_json::json!({ "trigger_id": &id, "event_id": &event_id, "status": delivery.status }),
        ),
    );
    Ok(Json(RedeliverTriggerResponse {
        delivery: delivery_response(delivery),
    }))
}

async fn resolve_target_owner(
    state: &AppState,
    actor: &str,
    target: Option<&str>,
    require_write: bool,
) -> AppResult<String> {
    let Some(target) = target else {
        return Ok(actor.to_string());
    };
    let access = org_service::resolve_owner_access(&state.db, actor, target).await?;
    if (require_write && !access.can_write()) || (!require_write && !access.can_read()) {
        return Err(AppError::TriggerNotFound);
    }
    Ok(target.to_string())
}

pub(crate) fn response(state: &AppState, mut trigger: Trigger, zone: &str) -> TriggerResponse {
    schedules::reminder::project(&mut trigger);
    let next_runs = trigger
        .schedule
        .as_ref()
        .and_then(|spec| {
            schedules::compute::preview(
                spec,
                chrono::Utc::now(),
                zone,
                spec.max_runs.map_or(3, |max| {
                    max.saturating_sub(trigger.schedule_state.occurrences)
                }),
            )
            .ok()
        })
        .unwrap_or_default();
    TriggerResponse {
        last_run: trigger.schedule_state.last_run.map(run_response),
        next_runs,
        next_run_at: trigger.schedule_state.next_due_at.map(|t| t.to_rfc3339()),
        transfer_setup: trigger.schedule_state.transfer_setup,
        pause_reason: trigger.schedule_state.pause_reason,
        source: trigger.source,
        schedule: trigger.schedule.map(Into::into),
        overlap: trigger.overlap,
        id: trigger.id.clone(),
        user_id: trigger.user_id,
        label: trigger.label,
        user_service_id: trigger.user_service_id,
        status: trigger.status,
        verification: trigger.verification,
        delivery: trigger.delivery,
        delivery_signing_key_id: trigger.delivery_key_id,
        inbound_url: (trigger.source == TriggerSource::Webhook).then(|| {
            format!(
                "{}/api/v1/webhooks/triggers/{}",
                state.config.base_url.trim_end_matches('/'),
                trigger.id
            )
        }),
        created_at: trigger.created_at.to_rfc3339(),
        updated_at: trigger.updated_at.to_rfc3339(),
    }
}

fn delivery_response(record: TriggerDeliveryRecord) -> TriggerDeliveryResponse {
    TriggerDeliveryResponse {
        event_id: record.event_id,
        status: record.status,
        attempts: record.attempts,
        last_status_code: record.last_status_code,
        failure_reason: record.failure_reason,
        replay_available: record.envelope_encrypted.is_some()
            && record.expires_at > chrono::Utc::now(),
        created_at: record.created_at.to_rfc3339(),
        updated_at: record.updated_at.to_rfc3339(),
        delivered_at: record.delivered_at.map(|value| value.to_rfc3339()),
    }
}

const fn default_page() -> u64 {
    1
}

const fn default_per_page() -> u64 {
    20
}

fn delivery_name(delivery: &TriggerDelivery) -> &'static str {
    match delivery {
        TriggerDelivery::Webhook { .. } => "webhook",
        TriggerDelivery::Agent { .. } => "agent",
        TriggerDelivery::Notification => "notification",
        TriggerDelivery::Assistant { .. } => "assistant",
    }
}

fn default_verification() -> TriggerVerification {
    TriggerVerification::Token {
        location: crate::models::trigger::TriggerTokenLocation::Bearer,
    }
}

pub(crate) async fn owner_timezone(state: &AppState, owner: &str) -> AppResult<String> {
    Ok(
        crate::services::assistant_settings_service::get(&state.db, owner)
            .await?
            .timezone
            .unwrap_or_else(|| "UTC".into()),
    )
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = TriggerPreviewRequest)]
pub struct PreviewRequest {
    pub schedule: ScheduleDto,
}

#[derive(Serialize, utoipa::ToSchema)]
#[schema(as = TriggerPreviewResponse)]
pub struct PreviewResponse {
    pub description: String,
    pub next_runs: Vec<String>,
}

#[utoipa::path(
    post, path = "/api/v1/triggers/preview",
    operation_id = "trigger_preview",
    request_body = PreviewRequest,
    responses((status = 200, body = PreviewResponse)),
    tag = "Triggers"
)]
pub async fn preview(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<PreviewRequest>,
) -> AppResult<Json<PreviewResponse>> {
    require_first_party_human(&auth)?;
    let settings =
        crate::services::assistant_settings_service::get(&state.db, &auth.user_id.to_string())
            .await?;
    let schedule = body.schedule.into();
    schedules::compute::validate(&schedule, settings.schedule_minimum_minutes)?;
    Ok(Json(PreviewResponse {
        description: schedules::compute::description(&schedule),
        next_runs: schedules::compute::preview(
            &schedule,
            chrono::Utc::now(),
            settings.timezone.as_deref().unwrap_or("UTC"),
            schedule.max_runs.unwrap_or(3),
        )?,
    }))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RunsQuery {
    pub before_id: Option<String>,
    pub before: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Serialize, utoipa::ToSchema)]
#[schema(as = TriggerRunResponse)]
pub struct RunResponse {
    #[schema(required)]
    pub execution_outcome: Option<crate::models::trigger_run::RunOutcome>,
    #[schema(required)]
    pub notification_delivery: Option<NotificationDeliveryResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub coordinator_deadline: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub wait_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub can_cancel: Option<bool>,
    pub id: String,
    pub scheduled_at: String,
    #[schema(required)]
    pub started_at: Option<String>,
    #[schema(required)]
    pub finished_at: Option<String>,
    pub outcome: crate::models::trigger_run::RunOutcome,
    #[schema(required)]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub blocking_run_id: Option<String>,
    #[schema(required)]
    pub failure_reason: Option<RunFailureReasonResponse>,
    #[schema(required)]
    pub thread_id: Option<String>,
    #[schema(required)]
    pub duration_ms: Option<i64>,
    #[schema(required)]
    pub attempts: Option<u32>,
    #[schema(required)]
    pub capacity_wait_ms: Option<u64>,
    #[schema(required)]
    pub missed: Option<MissedResponse>,
}

#[derive(Serialize, utoipa::ToSchema)]
#[schema(as = TriggerNotificationDeliveryResponse)]
pub struct NotificationDeliveryResponse {
    pub state: String,
    #[schema(required)]
    pub reason: Option<String>,
    #[schema(required)]
    pub message: Option<String>,
    pub attempts: u32,
    #[schema(required)]
    pub http_status: Option<u16>,
    #[schema(required)]
    pub retry_at: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
#[schema(as = TriggerRunFailureReasonResponse)]
pub struct RunFailureReasonResponse {
    pub source: String,
    pub stage: String,
    pub code: String,
    #[schema(required)]
    pub http_status: Option<u16>,
    #[schema(required)]
    pub nyxid_error_code: Option<u32>,
}

#[derive(Serialize, utoipa::ToSchema)]
#[schema(as = TriggerMissedResponse)]
pub struct MissedResponse {
    pub count: u64,
    pub from: String,
    pub through: String,
}

pub(crate) fn run_response(run: crate::models::trigger_run::TriggerRun) -> RunResponse {
    RunResponse {
        execution_outcome: run.execution_outcome,
        notification_delivery: run.notification_delivery.map(|delivery| {
            NotificationDeliveryResponse {
                message: delivery.reason.as_deref().map(|code| {
                    crate::services::notification_service::automation::message(code).to_owned()
                }),
                state: delivery.state,
                reason: delivery.reason,
                attempts: delivery.attempts,
                http_status: delivery.http_status,
                retry_at: delivery.retry_at.map(|at| at.to_rfc3339()),
            }
        }),
        coordinator_deadline: run.coordinator.as_ref().map(|c| c.deadline.to_rfc3339()),
        wait_kind: run.coordinator.as_ref().and_then(|c| c.wait_kind.clone()),
        can_cancel: run.coordinator.as_ref().map(|c| {
            c.protocol == 2
                && matches!(
                    run.outcome,
                    crate::models::trigger_run::RunOutcome::Started
                        | crate::models::trigger_run::RunOutcome::Waiting
                )
        }),
        id: run.id,
        scheduled_at: run.scheduled_at.to_rfc3339(),
        started_at: run.started_at.map(|t| t.to_rfc3339()),
        finished_at: run.finished_at.map(|t| t.to_rfc3339()),
        outcome: run.outcome,
        reason: run.reason,
        blocking_run_id: run.blocking_run_id,
        failure_reason: run.failure_reason.map(|reason| RunFailureReasonResponse {
            source: reason.source,
            stage: reason.stage,
            code: reason.code,
            http_status: reason.http_status,
            nyxid_error_code: reason.nyxid_error_code,
        }),
        thread_id: run.thread_id,
        duration_ms: run.duration_ms,
        attempts: run.attempts,
        capacity_wait_ms: run.capacity_wait_ms,
        missed: run.missed.map(|missed| MissedResponse {
            count: missed.count,
            from: missed.from.to_rfc3339(),
            through: missed.through.to_rfc3339(),
        }),
    }
}

#[derive(Serialize, utoipa::ToSchema)]
#[schema(as = TriggerRunsResponse)]
pub struct RunsResponse {
    pub runs: Vec<RunResponse>,
    #[schema(required)]
    pub next_cursor: Option<RunsCursor>,
}

#[derive(Serialize, utoipa::ToSchema)]
#[schema(as = TriggerRunsCursor)]
pub struct RunsCursor {
    pub before: String,
    pub before_id: String,
}

#[utoipa::path(
    get, path = "/api/v1/triggers/{id}/runs",
    operation_id = "trigger_runs",
    params(("id" = String, Path), RunsQuery),
    responses((status = 200, body = RunsResponse)),
    tag = "Triggers"
)]
pub async fn runs(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Query(query): Query<RunsQuery>,
) -> AppResult<Json<RunsResponse>> {
    require_first_party_human(&auth)?;
    let trigger = trigger_service::get_for_actor(&state.db, &auth.user_id.to_string(), &id).await?;
    let runs = schedules::history(
        &state.db,
        &trigger,
        query.before,
        query.before_id.as_deref(),
    )
    .await?
    .into_iter()
    .map(run_response)
    .collect::<Vec<_>>();
    let next_cursor = if runs.len() == 100 {
        runs.last().map(|run| RunsCursor {
            before: run.scheduled_at.clone(),
            before_id: run.id.clone(),
        })
    } else {
        None
    };
    Ok(Json(RunsResponse { runs, next_cursor }))
}

#[utoipa::path(
    get, path = "/api/v1/triggers/{id}/runs/{run_id}",
    operation_id = "trigger_run_detail",
    params(("id" = String, Path), ("run_id" = String, Path)),
    responses((status = 200, body = RunResponse)),
    tag = "Triggers"
)]
pub async fn run_detail(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, run_id)): Path<(String, String)>,
) -> AppResult<Json<RunResponse>> {
    require_first_party_human(&auth)?;
    let trigger = trigger_service::get_for_actor(&state.db, &auth.user_id.to_string(), &id).await?;
    let run = schedules::get_run(&state.db, &trigger, &run_id).await?;
    Ok(Json(run_response(run)))
}

#[utoipa::path(
    post, path = "/api/v1/triggers/{id}/run",
    operation_id = "trigger_run_now",
    params(("id" = String, Path)),
    responses((status = 200, body = RunResponse)),
    tag = "Triggers"
)]
pub async fn run_now(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<RunResponse>> {
    require_first_party_human(&auth)?;
    let trigger =
        trigger_service::ensure_actor_can_write(&state.db, &auth.user_id.to_string(), &id).await?;
    Ok(Json(run_response(
        schedules::enqueue_now(&state.db, &trigger).await?,
    )))
}

/// The setup URL contains only an opaque watch id. Instructions never enter
/// browser history or access logs, and this endpoint returns them only to owner.
#[derive(Serialize, utoipa::ToSchema)]
#[schema(as = TriggerSetupResponse)]
pub struct SetupResponse {
    pub label: String,
    pub instruction: String,
    pub agent_id: String,
    #[schema(required)]
    pub thread_policy: Option<crate::models::trigger_schedule::ThreadPolicy>,
    pub confirmation_policy: crate::models::trigger_schedule::ConfirmationPolicy,
}

#[utoipa::path(
    get, path = "/api/v1/triggers/setup/{id}",
    operation_id = "trigger_setup",
    params(("id" = String, Path)),
    responses((status = 200, body = SetupResponse)),
    tag = "Triggers"
)]
pub async fn setup(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<SetupResponse>> {
    use crate::models::nyxbot_channel::{NyxbotWatch, WATCHES_COLLECTION_NAME};
    require_first_party_human(&auth)?;
    let watch = state
        .db
        .collection::<NyxbotWatch>(WATCHES_COLLECTION_NAME)
        .find_one(bson::doc! {
            "_id": id,
            "user_id": auth.user_id.to_string(),
            "kind": "trigger_created",
            "status": "pending",
            "trigger_id": null,
            "expires_at": { "$gt": bson::DateTime::now() },
        })
        .await?
        .ok_or(AppError::TriggerNotFound)?;
    let prefill = watch.trigger_prefill.ok_or(AppError::TriggerNotFound)?;
    Ok(Json(SetupResponse {
        label: prefill.label,
        instruction: prefill.instruction,
        agent_id: prefill.agent_id,
        thread_policy: prefill.thread_policy,
        confirmation_policy: prefill.confirmation_policy,
    }))
}

#[utoipa::path(
    post, path = "/api/v1/triggers/{id}/runs/{run_id}/cancel",
    operation_id = "trigger_cancel_run",
    params(("id" = String, Path), ("run_id" = String, Path)),
    responses((status = 200, body = RunResponse)),
    tag = "Triggers"
)]
pub async fn cancel_run(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, run_id)): Path<(String, String)>,
) -> AppResult<Json<RunResponse>> {
    require_first_party_human(&auth)?;
    let run = schedules::continuation::cancel(
        &state.db,
        &auth.user_id.to_string(),
        &id,
        &run_id,
        "cancelled",
        &state.config.frontend_url,
    )
    .await?;
    let targets =
        schedules::continuation::owned_targets(&state.db, &auth.user_id.to_string(), &id, &run_id)
            .await?;
    super::trigger_scheduler::cancel_transports(&state, &targets).await?;
    Ok(Json(run_response(run)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use uuid::Uuid;

    use crate::crypto::token::hash_token;
    use crate::models::trigger::{COLLECTION_NAME as TRIGGERS, TriggerTokenLocation};
    use crate::models::trigger_delivery::{
        COLLECTION_NAME as TRIGGER_DELIVERIES, TriggerDeliveryRecord,
    };
    use crate::test_utils::{connect_test_database, test_app_state, test_auth_user};

    #[tokio::test]
    async fn delivery_history_is_owner_scoped_and_metadata_only() {
        let Some(db) = connect_test_database("trigger_delivery_history_handler").await else {
            return;
        };
        let owner = Uuid::new_v4().to_string();
        let trigger_id = Uuid::new_v4().to_string();
        let now = Utc::now();
        db.collection::<Trigger>(TRIGGERS)
            .insert_one(Trigger {
                reminder: None,
                assistant_target_owner: None,
                secret_context_versions: Default::default(),
                source: Default::default(),
                setup_watch_id: None,
                schedule: None,
                schedule_state: Default::default(),
                overlap: Default::default(),
                id: trigger_id.clone(),
                user_id: owner.clone(),
                label: "Inbound event".to_string(),
                user_service_id: None,
                status: TriggerStatus::Active,
                secret_hash: hash_token("nyx_trg_fixture"),
                verification: TriggerVerification::Token {
                    location: TriggerTokenLocation::Bearer,
                },
                verification_secret_encrypted: None,
                delivery: TriggerDelivery::Webhook {
                    url: "https://receiver.example.test/events".to_string(),
                },
                delivery_secret_encrypted: Some(vec![1, 2, 3]),
                delivery_key_id: Some("key_fixture".to_string()),
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        db.collection::<TriggerDeliveryRecord>(TRIGGER_DELIVERIES)
            .insert_one(TriggerDeliveryRecord {
                secret_context_versions: Default::default(),
                id: "record-id".to_string(),
                trigger_id: trigger_id.clone(),
                user_id: owner.clone(),
                event_id: "event-id".to_string(),
                status: TriggerDeliveryRecordStatus::Failed,
                attempts: 1,
                source: Default::default(),
                dispatch_cycles: None,
                last_status_code: Some(503),
                failure_reason: None,
                envelope_encrypted: Some(vec![4, 5, 6]),
                created_at: now,
                updated_at: now,
                expires_at: now + chrono::Duration::hours(72),
                delivered_at: None,
            })
            .await
            .unwrap();
        let state = test_app_state(db);

        let Json(response) = list_trigger_deliveries(
            State(state.clone()),
            test_auth_user(&owner),
            Path(trigger_id.clone()),
            Query(ListTriggerDeliveriesQuery {
                page: 1,
                per_page: 20,
            }),
        )
        .await
        .expect("owner can list deliveries");
        crate::api_docs::contract_tests::check_json(
            "/api/v1/triggers/{id}/deliveries",
            "get",
            "200",
            &serde_json::to_value(&response).unwrap(),
        );
        let Json(detail) = super::get_trigger(
            State(state.clone()),
            test_auth_user(&owner),
            Path(trigger_id.clone()),
        )
        .await
        .unwrap();
        crate::api_docs::contract_tests::check_json(
            "/api/v1/triggers/{id}",
            "get",
            "200",
            &serde_json::to_value(&detail).unwrap(),
        );
        assert_eq!(response.total, 1);
        assert_eq!(response.deliveries[0].event_id, "event-id");
        assert!(response.deliveries[0].replay_available);
        let webhook = response.webhook.expect("webhook context");
        assert_eq!(webhook.destination_origin, "https://receiver.example.test");
        assert!(webhook.can_redeliver);
        let serialized = serde_json::to_value(&response.deliveries[0]).unwrap();
        assert!(serialized.get("envelope_encrypted").is_none());

        let unauthorized = list_trigger_deliveries(
            State(state.clone()),
            test_auth_user(&Uuid::new_v4().to_string()),
            Path(trigger_id.clone()),
            Query(ListTriggerDeliveriesQuery {
                page: 1,
                per_page: 20,
            }),
        )
        .await;
        assert!(matches!(unauthorized, Err(AppError::TriggerNotFound)));

        use crate::models::org_membership::{MemberScopeSource, OrgMembership, OrgRole};
        use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
        let viewer = Uuid::new_v4().to_string();
        state
            .db
            .collection::<User>(USERS)
            .insert_one(crate::test_utils::test_user(&owner, UserType::Org))
            .await
            .unwrap();
        state
            .db
            .collection::<OrgMembership>(crate::models::org_membership::COLLECTION_NAME)
            .insert_one(OrgMembership {
                id: Uuid::new_v4().to_string(),
                org_user_id: owner,
                member_user_id: viewer.clone(),
                role: OrgRole::Viewer,
                scope_source: MemberScopeSource::Override,
                allowed_service_ids: None,
                created_at: now,
                revoked_at: None,
                eligibility_revision: 0,
            })
            .await
            .unwrap();
        let Json(view) = list_trigger_deliveries(
            State(state.clone()),
            test_auth_user(&viewer),
            Path(trigger_id.clone()),
            Query(ListTriggerDeliveriesQuery {
                page: 1,
                per_page: 20,
            }),
        )
        .await
        .expect("viewer can list deliveries");
        let context = view.webhook.unwrap();
        assert!(!context.can_redeliver);
        let blocked = replay_trigger_delivery(
            State(state),
            test_auth_user(&viewer),
            Path(trigger_id),
            Json(ReplayTriggerDeliveryRequest {
                event_id: "event-id".into(),
                expected_revision: context.revision,
                expected_attempts: 1,
            }),
        )
        .await;
        assert!(matches!(blocked, Err(AppError::TriggerNotFound)));
    }
}
