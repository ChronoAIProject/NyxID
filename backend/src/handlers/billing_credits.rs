use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, Query, State},
};
use chrono::{DateTime, Utc};
use futures::{StreamExt, TryStreamExt};
use mongodb::bson::doc;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::handlers::admin_helpers::{
    require_admin, require_admin_or_operator, require_credit_grant_manager,
};
use crate::models::billing_target::{BillingServiceScope, BillingTargetKind};
use crate::models::credit_grant::{CreditGrant, CreditGrantStatus};
use crate::models::usage_allowance::{AllowanceRecurrence, UsageAllowance};
use crate::models::usage_allowance_period::UsageAllowancePeriod;
use crate::models::user::{COLLECTION_NAME as USERS, User};
use crate::mw::auth::AuthUser;
use crate::services::{audit_service, billing};

#[derive(Debug, Deserialize, ToSchema)]
pub struct IssueGrantRequest {
    #[serde(default)]
    pub allow_org_transfer: bool,
    /// Legacy whole-credit input. Exact `amount`, when present, takes precedence.
    #[serde(default)]
    pub amount_credits: i64,
    pub target_kind: BillingTargetKind,
    #[serde(default)]
    pub target_user_ids: Vec<String>,
    #[serde(default)]
    pub target_org_ids: Vec<String>,
    #[serde(default)]
    pub target_group_ids: Vec<String>,
    pub all_services: bool,
    #[serde(default)]
    pub service_refs: Vec<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub reason: Option<String>,
    pub amount: Option<crate::models::credits::Credits>,
    #[serde(default)]
    pub service_limits: Vec<crate::models::credit_service_limit::CreditServiceLimitInput>,
    pub request_id: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IssueGrantResponse {
    pub target_kind: BillingTargetKind,
    pub target_org_ids: Vec<String>,
    pub target_group_ids: Vec<String>,
    pub batch_id: String,
    pub created_count: usize,
    /// Recipients whose immutable issuance ledger entry was confirmed inline.
    pub activated_count: usize,
    /// Recipients that remain unspendable until the reconcile sweep journals
    /// their issuance. Large batches deliberately use this bounded path.
    pub pending_activation_count: usize,
    /// Per-recipient visibility and activation signals for the completed
    /// issuance. This lets the admin surface warn without consulting Lago.
    pub recipients: Vec<IssueGrantRecipientResponse>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IssueGrantRecipientResponse {
    pub recipient_user_id: String,
    pub recipient_billing_enabled: bool,
    pub activation_state: CreditGrantActivationState,
}

#[derive(Clone, Copy, Debug, Serialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CreditGrantActivationState {
    Active,
    PendingActivation,
}

#[derive(Debug, Deserialize)]
pub struct GrantListQuery {
    pub recipient_user_id: Option<String>,
    pub schedule_id: Option<String>,
    pub page: Option<u32>,
    pub per_page: Option<u32>,
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct BillingBenefitsQuery {
    /// Personal owner when omitted; organization user id for an authorized member.
    pub owner_id: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CreditGrantResponse {
    pub id: String,
    pub batch_id: String,
    pub schedule_id: Option<String>,
    pub period_start: Option<DateTime<Utc>>,
    pub recipient_user_id: String,
    pub recipient_email: Option<String>,
    pub recipient_display_name: Option<String>,
    /// Present on admin grant listings. User reads are already rollout-gated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient_billing_enabled: Option<bool>,
    pub activation_state: CreditGrantActivationState,
    pub target_kind: BillingTargetKind,
    pub target_org_ids: Vec<String>,
    pub target_group_ids: Vec<String>,
    pub amount_credits: i64,
    pub allow_org_transfer: bool,
    pub transferred_out: String,
    pub active_transferred_children_count: u64,
    pub transfer_source_grant_id: Option<String>,
    pub amount: String,
    pub remaining: String,
    pub reserved: String,
    pub amount_micros: i64,
    pub remaining_micros: i64,
    pub reserved_micros: i64,
    pub scope: BillingServiceScope,
    pub service_limits: Vec<ServiceLimitResponse>,
    pub reclaimed: String,
    pub terminal_amount: String,
    /// Exact net usage after all returns, including those sent to write-off.
    #[schema(required = false)]
    pub used: String,
    pub held: String,
    pub available: String,
    pub revoke_requested_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub reason: Option<String>,
    pub granted_by: String,
    pub status: CreditGrantStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub consumed_at: Option<DateTime<Utc>>,
    pub expired_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CreditGrantListResponse {
    pub grants: Vec<CreditGrantResponse>,
    pub page: u32,
    pub per_page: u32,
    pub total: u64,
}

fn present_allowance_field<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateAllowanceRequest {
    pub units: Option<Vec<billing::allowances::AllowanceUnitInput>>,
    pub service_ref: String,
    #[serde(default, deserialize_with = "present_allowance_field")]
    pub metric: Option<Option<crate::models::service_billing::BillingMetric>>,
    #[serde(default, deserialize_with = "present_allowance_field")]
    pub quantity: Option<Option<i64>>,
    #[serde(default, deserialize_with = "present_allowance_field")]
    pub recurrence: Option<Option<AllowanceRecurrence>>,
    pub target_kind: BillingTargetKind,
    #[serde(default)]
    pub target_user_ids: Vec<String>,
    #[serde(default)]
    pub target_org_ids: Vec<String>,
    #[serde(default)]
    pub target_group_ids: Vec<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ReplaceAllowanceBundleRequest {
    pub service_ref: String,
    pub units: Vec<billing::allowances::AllowanceUnitInput>,
    pub target_kind: BillingTargetKind,
    #[serde(default)]
    pub target_user_ids: Vec<String>,
    #[serde(default)]
    pub target_org_ids: Vec<String>,
    #[serde(default)]
    pub target_group_ids: Vec<String>,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct SetAllowanceBundleActiveRequest {
    pub is_active: bool,
}
#[derive(Debug, Serialize, ToSchema)]
pub struct AllowanceBundleResponse {
    pub bundle_id: String,
    pub allowances: Vec<UsageAllowanceResponse>,
}
#[derive(Debug, Serialize, ToSchema)]
#[serde(untagged)]
pub enum CreateAllowanceResponse {
    Single(UsageAllowanceResponse),
    Bundle(AllowanceBundleResponse),
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct UpdateAllowanceRequest {
    pub service_ref: Option<String>,
    pub metric: Option<crate::models::service_billing::BillingMetric>,
    pub quantity: Option<i64>,
    pub recurrence: Option<AllowanceRecurrence>,
    pub target_kind: Option<BillingTargetKind>,
    pub target_user_ids: Option<Vec<String>>,
    pub target_org_ids: Option<Vec<String>>,
    pub target_group_ids: Option<Vec<String>>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UsageAllowanceResponse {
    pub id: String,
    pub bundle_id: Option<String>,
    pub service_id: String,
    pub service_slug: String,
    pub metric: crate::models::service_billing::BillingMetric,
    pub quantity: i64,
    pub recurrence: AllowanceRecurrence,
    pub target_kind: BillingTargetKind,
    pub target_user_ids: Vec<String>,
    pub target_org_ids: Vec<String>,
    pub target_group_ids: Vec<String>,
    pub is_active: bool,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UsageAllowanceListResponse {
    pub allowances: Vec<UsageAllowanceResponse>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UserAllowanceBalanceResponse {
    pub allowance: UsageAllowanceResponse,
    pub period_start: DateTime<Utc>,
    pub period_end: Option<DateTime<Utc>>,
    pub consumed_quantity: i64,
    pub reserved_quantity: i64,
    pub remaining_quantity: i64,
    pub held_quantity: i64,
    pub total_quantity: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UserAllowanceListResponse {
    pub allowances: Vec<UserAllowanceBalanceResponse>,
}

#[utoipa::path(
    post,
    path = "/api/v1/admin/credits/grants",
    tag = "Admin Credits",
    request_body = IssueGrantRequest,
    responses((status = 200, body = IssueGrantResponse)),
    security(("bearer_auth" = []))
)]
/// Issue a grant batch. At most 50 recipients are activated inline; larger
/// batches are fully created but report pending activation until reconciliation
/// confirms each remaining hash-chain ledger entry.
pub async fn issue_grant(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<IssueGrantRequest>,
) -> AppResult<Json<IssueGrantResponse>> {
    require_credit_grant_manager(&state, &auth_user).await?;
    if !body.service_limits.is_empty() {
        require_allocation_capability(&state)?;
    }
    let target_org_ids = body.target_org_ids.clone();
    let target_group_ids = body.target_group_ids.clone();
    let grants = billing::grants::issue_grants(
        &state.db,
        billing::grants::IssueCreditGrantInput {
            allow_org_transfer: body.allow_org_transfer,
            amount: body.amount,
            service_limits: body.service_limits,
            request_id: body.request_id,
            amount_credits: body.amount_credits,
            target_kind: body.target_kind,
            target_user_ids: body.target_user_ids,
            target_org_ids: body.target_org_ids,
            target_group_ids: body.target_group_ids,
            all_services: body.all_services,
            service_refs: body.service_refs,
            expires_at: body.expires_at,
            reason: body.reason,
            granted_by: auth_user.user_id.to_string(),
        },
    )
    .await?;
    let batch_id = grants
        .first()
        .map(|grant| grant.batch_id.clone())
        .ok_or_else(|| AppError::Internal("credit grant batch was empty".to_string()))?;
    let activated_count = grants
        .iter()
        .filter(|grant| grant.issued_ledgered_at.is_some())
        .count();
    let rollout_by_recipient = match rollout_for_grants(&state.db, &grants).await {
        Ok(values) => values,
        Err(error) => {
            // The grants already exist at this point. Return a conservative
            // warning signal instead of turning a successful mutation into a
            // retryable-looking error that could duplicate the batch.
            tracing::warn!(%error, "credit grant recipient rollout lookup failed");
            HashMap::new()
        }
    };
    let recipients = grants
        .iter()
        .map(|grant| IssueGrantRecipientResponse {
            recipient_user_id: grant.recipient_user_id.clone(),
            recipient_billing_enabled: rollout_by_recipient
                .get(&grant.recipient_user_id)
                .copied()
                .unwrap_or(false),
            activation_state: activation_state(grant),
        })
        .collect();
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "billing.credit_grant.issued",
        Some(serde_json::json!({
            "batch_id": batch_id,
            "recipient_count": grants.len(),
            "target_kind": body.target_kind,
            "target_org_count": target_org_ids.len(),
            "target_group_count": target_group_ids.len(),
            "amount_credits_each": body.amount_credits,
            "amount_each": grants.first().map(|grant| grant.amount.to_string()),
        })),
    );
    Ok(Json(IssueGrantResponse {
        target_kind: body.target_kind,
        target_org_ids,
        target_group_ids,
        batch_id,
        created_count: grants.len(),
        activated_count,
        pending_activation_count: grants.len().saturating_sub(activated_count),
        recipients,
    }))
}

#[utoipa::path(
    get,
    path = "/api/v1/admin/credits/grants",
    tag = "Admin Credits",
    params(
        ("recipient_user_id" = Option<String>, Query),
        ("schedule_id" = Option<String>, Query),
        ("page" = Option<u32>, Query),
        ("per_page" = Option<u32>, Query)
    ),
    responses((status = 200, body = CreditGrantListResponse)),
    security(("bearer_auth" = []))
)]
pub async fn admin_list_grants(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<GrantListQuery>,
) -> AppResult<Json<CreditGrantListResponse>> {
    require_admin_or_operator(&state, &auth_user, "admin.credits.grants.list").await?;
    let page = query.page.unwrap_or(1).max(1);
    let per_page = query.per_page.unwrap_or(50).clamp(1, 500);
    let (grants, total) = billing::grants::list_grants(
        &state.db,
        query.recipient_user_id.as_deref(),
        query.schedule_id.as_deref(),
        i64::from(per_page),
        u64::from((page - 1).saturating_mul(per_page)),
    )
    .await?;
    let now = billing::database_now(&state.db).await?;
    let users = users_for_grants(&state.db, &grants).await?;
    let rollout_by_recipient = rollout_for_users(&state.db, &users).await?;
    let parent_ids: Vec<_> = grants
        .iter()
        .filter(|grant| grant.transferred_out > crate::models::credits::Credits::ZERO)
        .map(|grant| grant.id.clone())
        .collect();
    let mut child_counts = HashMap::new();
    if !parent_ids.is_empty() {
        let mut cursor=state.db.collection::<mongodb::bson::Document>(crate::models::credit_grant::COLLECTION_NAME)
            .aggregate([doc! {"$match":{"transfer_origin.source_grant_id":{"$in":parent_ids},"status":"active"}},doc! {"$group":{"_id":"$transfer_origin.source_grant_id","count":{"$sum":1_i64}}}]).await?;
        while let Some(row) = cursor.try_next().await? {
            if let (Ok(id), Ok(count)) = (row.get_str("_id"), row.get_i64("count")) {
                child_counts.insert(id.to_owned(), count as u64);
            }
        }
    }
    Ok(Json(CreditGrantListResponse {
        grants: grants
            .into_iter()
            .map(|grant| {
                let user = users.get(&grant.recipient_user_id);
                let recipient_billing_enabled = Some(
                    rollout_by_recipient
                        .get(&grant.recipient_user_id)
                        .copied()
                        .unwrap_or(false),
                );
                let count = child_counts.get(&grant.id).copied().unwrap_or(0);
                let mut response = grant_response(grant, user, recipient_billing_enabled, now)?;
                response.active_transferred_children_count = count;
                Ok(response)
            })
            .collect::<AppResult<Vec<_>>>()?,
        page,
        per_page,
        total,
    }))
}

#[utoipa::path(
    delete,
    path = "/api/v1/admin/credits/grants/{grant_id}",
    tag = "Admin Credits",
    params(("grant_id" = String, Path)),
    responses((status = 200, body = CreditGrantResponse)),
    security(("bearer_auth" = []))
)]
pub async fn revoke_grant(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(grant_id): Path<String>,
) -> AppResult<Json<CreditGrantResponse>> {
    require_credit_grant_manager(&state, &auth_user).await?;
    let before = state
        .db
        .collection::<CreditGrant>(crate::models::credit_grant::COLLECTION_NAME)
        .find_one(doc! { "_id": &grant_id })
        .await?
        .ok_or_else(|| {
            AppError::BadRequest("credit grant is not active or has an in-flight settlement".into())
        })?;
    let grant = if state.config.billing_allocations_enabled {
        billing::grants::request_revoke_grant(
            &state.db,
            &grant_id,
            Some(&auth_user.user_id.to_string()),
        )
        .await?
    } else {
        billing::grants::revoke_grant_immediate(&state.db, &grant_id).await?
    };
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        if before.status == grant.status && before.revoke_requested_at == grant.revoke_requested_at
        {
            "billing.credit_grant.reclaim_unchanged"
        } else if grant.status == CreditGrantStatus::Revoked {
            "billing.credit_grant.revoked"
        } else {
            "billing.credit_grant.reclaim_requested"
        },
        Some(
            serde_json::json!({ "grant_id": grant_id, "status": grant.status,
            "revoke_requested_at": grant.revoke_requested_at, "requested_by": grant.revoke_requested_by }),
        ),
    );
    let count = state
        .db
        .collection::<CreditGrant>(crate::models::credit_grant::COLLECTION_NAME)
        .count_documents(doc! {"transfer_origin.source_grant_id":&grant.id,"status":"active"})
        .await?;
    let now = billing::database_now(&state.db).await?;
    let mut response = grant_response(grant, None, None, now)?;
    response.active_transferred_children_count = count;
    Ok(Json(response))
}

#[utoipa::path(
    get,
    path = "/api/v1/billing/grants",
    tag = "Billing",
    params(("owner_id" = Option<String>, Query, description = "Billing owner id; authorized organization members may select an organization")),
    responses((status = 200, body = CreditGrantListResponse)),
    security(("bearer_auth" = []))
)]
pub async fn user_list_grants(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<BillingBenefitsQuery>,
) -> AppResult<Json<CreditGrantListResponse>> {
    let actor_id = auth_user.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_benefit_read(&actor_id, query.owner_id.as_deref())
        .await?;
    super::billing::ensure_billing_rollout(&state, &owner.owner_id, &actor_id).await?;
    let now = billing::database_now(&state.db).await?;
    let grants = billing::grants::list_active_for_user(&state.db, &owner.owner_id, now).await?;
    let total = grants.len() as u64;
    Ok(Json(CreditGrantListResponse {
        grants: grants
            .into_iter()
            .map(|grant| grant_response(grant, None, None, now))
            .collect::<AppResult<Vec<_>>>()?,
        page: 1,
        per_page: total.min(u64::from(u32::MAX)) as u32,
        total,
    }))
}

#[utoipa::path(
    post,
    path = "/api/v1/admin/credits/allowances",
    tag = "Admin Credits",
    request_body = CreateAllowanceRequest,
    responses((status = 200, body = CreateAllowanceResponse)),
    security(("bearer_auth" = []))
)]
pub async fn create_allowance(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<CreateAllowanceRequest>,
) -> AppResult<Json<CreateAllowanceResponse>> {
    require_admin(&state, &auth_user).await?;
    if let Some(units) = body.units {
        if body.metric.is_some() || body.quantity.is_some() || body.recurrence.is_some() {
            return Err(AppError::ValidationError(
                "units cannot be combined with metric, quantity, or recurrence".into(),
            ));
        }
        let rows = billing::allowances::create_allowance_bundle(
            &state.db,
            billing::allowances::AllowanceBundleInput {
                service_ref: body.service_ref,
                units,
                target_kind: body.target_kind,
                target_user_ids: body.target_user_ids,
                target_org_ids: body.target_org_ids,
                target_group_ids: body.target_group_ids,
                created_by: auth_user.user_id.to_string(),
            },
        )
        .await?;
        audit_bundle(
            &state,
            &auth_user,
            "billing.usage_allowance_bundle.created",
            &rows,
        );
        return Ok(Json(CreateAllowanceResponse::Bundle(bundle_response(rows))));
    }
    let allowance = billing::allowances::create_allowance(
        &state.db,
        billing::allowances::CreateAllowanceInput {
            metric: body.metric.flatten(),
            service_ref: body.service_ref,
            quantity: body
                .quantity
                .flatten()
                .ok_or_else(|| AppError::ValidationError("quantity is required".into()))?,
            recurrence: body
                .recurrence
                .flatten()
                .ok_or_else(|| AppError::ValidationError("recurrence is required".into()))?,
            target_kind: body.target_kind,
            target_user_ids: body.target_user_ids,
            target_org_ids: body.target_org_ids,
            target_group_ids: body.target_group_ids,
            created_by: auth_user.user_id.to_string(),
        },
    )
    .await?;
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "billing.usage_allowance.created",
        Some(serde_json::json!({ "allowance_id": allowance.id,
            "target_kind": allowance.target_kind,
            "target_user_count": allowance.target_user_ids.len(),
            "target_org_count": allowance.target_org_ids.len(),
            "target_group_count": allowance.target_group_ids.len(),
        })),
    );
    Ok(Json(CreateAllowanceResponse::Single(allowance_response(
        allowance,
    ))))
}

fn bundle_response(rows: Vec<UsageAllowance>) -> AllowanceBundleResponse {
    AllowanceBundleResponse {
        bundle_id: rows[0]
            .bundle_id
            .clone()
            .unwrap_or_else(|| rows[0].id.clone()),
        allowances: rows.into_iter().map(allowance_response).collect(),
    }
}
fn audit_bundle(state: &AppState, auth: &AuthUser, event: &str, rows: &[UsageAllowance]) {
    audit_service::log_for_user(
        state.db.clone(),
        auth,
        event,
        Some(serde_json::json!({
            "bundle_id": rows[0].bundle_id.as_ref().unwrap_or(&rows[0].id),
            "allowance_ids": rows.iter().map(|r| &r.id).collect::<Vec<_>>(), "count": rows.len(),
            "metrics": rows.iter().map(|r| r.metric).collect::<Vec<_>>(),
            "active_count": rows.iter().filter(|r| r.is_active).count(),
        })),
    );
}
#[utoipa::path(put, path = "/api/v1/admin/credits/allowances/bundles/{bundle_key}", tag = "Admin Credits",
    params(("bundle_key" = String, Path)), request_body = ReplaceAllowanceBundleRequest,
    responses((status = 200, body = AllowanceBundleResponse)), security(("bearer_auth" = [])))]
pub async fn replace_allowance_bundle(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(key): Path<String>,
    Json(body): Json<ReplaceAllowanceBundleRequest>,
) -> AppResult<Json<AllowanceBundleResponse>> {
    require_admin(&state, &auth).await?;
    let rows = billing::allowances::replace_allowance_bundle(
        &state.db,
        &key,
        billing::allowances::AllowanceBundleInput {
            service_ref: body.service_ref,
            units: body.units,
            target_kind: body.target_kind,
            target_user_ids: body.target_user_ids,
            target_org_ids: body.target_org_ids,
            target_group_ids: body.target_group_ids,
            created_by: auth.user_id.to_string(),
        },
    )
    .await?;
    audit_bundle(
        &state,
        &auth,
        "billing.usage_allowance_bundle.replaced",
        &rows,
    );
    Ok(Json(bundle_response(rows)))
}
#[utoipa::path(patch, path = "/api/v1/admin/credits/allowances/bundles/{bundle_key}", tag = "Admin Credits",
    params(("bundle_key" = String, Path)), request_body = SetAllowanceBundleActiveRequest,
    responses((status = 200, body = AllowanceBundleResponse)), security(("bearer_auth" = [])))]
pub async fn set_allowance_bundle_active(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(key): Path<String>,
    Json(body): Json<SetAllowanceBundleActiveRequest>,
) -> AppResult<Json<AllowanceBundleResponse>> {
    require_admin(&state, &auth).await?;
    let rows = billing::allowances::set_bundle_active(&state.db, &key, body.is_active).await?;
    audit_bundle(
        &state,
        &auth,
        "billing.usage_allowance_bundle.toggled",
        &rows,
    );
    Ok(Json(bundle_response(rows)))
}

#[utoipa::path(
    get,
    path = "/api/v1/admin/credits/allowances",
    tag = "Admin Credits",
    responses((status = 200, body = UsageAllowanceListResponse)),
    security(("bearer_auth" = []))
)]
pub async fn admin_list_allowances(
    State(state): State<AppState>,
    auth_user: AuthUser,
) -> AppResult<Json<UsageAllowanceListResponse>> {
    require_admin_or_operator(&state, &auth_user, "admin.credits.allowances.list").await?;
    let allowances = billing::allowances::list_allowances(&state.db, true).await?;
    Ok(Json(UsageAllowanceListResponse {
        allowances: allowances.into_iter().map(allowance_response).collect(),
    }))
}

#[utoipa::path(
    patch,
    path = "/api/v1/admin/credits/allowances/{allowance_id}",
    tag = "Admin Credits",
    params(("allowance_id" = String, Path)),
    request_body = UpdateAllowanceRequest,
    responses((status = 200, body = UsageAllowanceResponse)),
    security(("bearer_auth" = []))
)]
pub async fn update_allowance(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(allowance_id): Path<String>,
    Json(body): Json<UpdateAllowanceRequest>,
) -> AppResult<Json<UsageAllowanceResponse>> {
    require_admin(&state, &auth_user).await?;
    let allowance = billing::allowances::update_allowance(
        &state.db,
        &allowance_id,
        billing::allowances::UpdateAllowanceInput {
            metric: body.metric,
            service_ref: body.service_ref,
            quantity: body.quantity,
            recurrence: body.recurrence,
            target_kind: body.target_kind,
            target_user_ids: body.target_user_ids,
            target_org_ids: body.target_org_ids,
            target_group_ids: body.target_group_ids,
            is_active: body.is_active,
        },
    )
    .await?;
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "billing.usage_allowance.updated",
        Some(serde_json::json!({
            "allowance_id": allowance_id,
            "target_kind": allowance.target_kind,
            "target_user_count": allowance.target_user_ids.len(),
            "target_org_count": allowance.target_org_ids.len(),
            "target_group_count": allowance.target_group_ids.len(),
            "is_active": allowance.is_active,
        })),
    );
    Ok(Json(allowance_response(allowance)))
}

#[utoipa::path(
    get,
    path = "/api/v1/billing/allowances",
    tag = "Billing",
    params(("owner_id" = Option<String>, Query, description = "Billing owner id; authorized organization members may select an organization")),
    responses((status = 200, body = UserAllowanceListResponse)),
    security(("bearer_auth" = []))
)]
pub async fn user_list_allowances(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<BillingBenefitsQuery>,
) -> AppResult<Json<UserAllowanceListResponse>> {
    let actor_id = auth_user.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_benefit_read(&actor_id, query.owner_id.as_deref())
        .await?;
    super::billing::ensure_billing_rollout(&state, &owner.owner_id, &actor_id).await?;
    let balances =
        billing::allowances::list_current_for_user(&state.db, &owner.owner_id, Utc::now()).await?;
    Ok(Json(UserAllowanceListResponse {
        allowances: balances
            .into_iter()
            .map(|(allowance, period)| user_allowance_response(allowance, period))
            .collect(),
    }))
}

pub(super) fn grant_response(
    grant: CreditGrant,
    user: Option<&User>,
    recipient_billing_enabled: Option<bool>,
    now: DateTime<Utc>,
) -> AppResult<CreditGrantResponse> {
    let activation_state = activation_state(&grant);
    let schedule_id = grant
        .schedule_origin
        .as_ref()
        .map(|origin| origin.schedule_id.clone());
    let period_start = grant
        .schedule_origin
        .as_ref()
        .map(|origin| origin.period_start);
    let held = billing::service_limits::held(&grant)?.to_string();
    let available = if grant.status == CreditGrantStatus::Active
        && grant.issued_ledgered_at.is_some()
        && grant.revoke_requested_at.is_none()
        && grant.expires_at.is_none_or(|expiry| expiry > now)
    {
        billing::service_limits::realizable(&grant)?
    } else {
        crate::models::credits::Credits::ZERO
    }
    .to_string();
    let service_limits = grant
        .service_limits
        .iter()
        .map(|rule| {
            let mut response = ServiceLimitResponse::from(rule);
            let extra = if grant
                .active_settlement
                .as_ref()
                .and_then(|lock| lock.service_limit_key.as_deref())
                == Some(rule.key.as_str())
            {
                billing::service_limits::unapplied_extra(grant.active_settlement.as_ref())?
            } else {
                crate::models::credits::Credits::ZERO
            };
            response.held = rule.reserved.checked_add(extra)?.to_string();
            Ok(response)
        })
        .collect::<AppResult<Vec<_>>>()?;
    Ok(CreditGrantResponse {
        used: grant.net_consumption()?.to_string(),
        id: grant.id,
        batch_id: grant.batch_id,
        schedule_id,
        period_start,
        recipient_user_id: grant.recipient_user_id,
        recipient_email: user.map(|value| value.email.clone()),
        recipient_display_name: user.and_then(|value| value.display_name.clone()),
        recipient_billing_enabled,
        activation_state,
        target_kind: grant.target_kind,
        target_org_ids: grant.target_org_ids,
        target_group_ids: grant.target_group_ids,
        amount_credits: grant.amount_credits,
        allow_org_transfer: grant.allow_org_transfer,
        transferred_out: grant.transferred_out.to_string(),
        active_transferred_children_count: 0,
        transfer_source_grant_id: grant
            .transfer_origin
            .as_ref()
            .map(|origin| origin.source_grant_id.clone()),
        reclaimed: if grant.status == CreditGrantStatus::Revoked {
            grant.terminal_amount.to_string()
        } else {
            "0".into()
        },
        terminal_amount: grant.terminal_amount.to_string(),
        held,
        available,
        revoke_requested_at: grant.revoke_requested_at,
        service_limits,
        amount: grant.amount.to_string(),
        remaining: grant.remaining.to_string(),
        reserved: grant.reserved.to_string(),
        amount_micros: grant.amount.display_micros(),
        remaining_micros: grant.remaining.display_micros(),
        reserved_micros: grant.reserved.display_micros(),
        scope: grant.scope,
        expires_at: grant.expires_at,
        reason: grant.reason,
        granted_by: grant.granted_by,
        status: grant.status,
        created_at: grant.created_at,
        updated_at: grant.updated_at,
        consumed_at: grant.consumed_at,
        expired_at: grant.expired_at,
        revoked_at: grant.revoked_at,
    })
}

fn allowance_response(allowance: UsageAllowance) -> UsageAllowanceResponse {
    UsageAllowanceResponse {
        id: allowance.id,
        bundle_id: allowance.bundle_id,
        service_id: allowance.service_id,
        service_slug: allowance.service_slug,
        metric: allowance.metric,
        quantity: allowance.quantity,
        recurrence: allowance.recurrence,
        target_kind: allowance.target_kind,
        target_user_ids: allowance.target_user_ids,
        target_org_ids: allowance.target_org_ids,
        target_group_ids: allowance.target_group_ids,
        is_active: allowance.is_active,
        created_by: allowance.created_by,
        created_at: allowance.created_at,
        updated_at: allowance.updated_at,
    }
}

pub(super) fn user_allowance_response(
    allowance: UsageAllowance,
    period: UsageAllowancePeriod,
) -> UserAllowanceBalanceResponse {
    let extra = period
        .active_settlement
        .as_ref()
        .filter(|l| !l.applied)
        .map_or(0, |l| {
            l.consume_quantity
                .saturating_sub(l.reserved_quantity)
                .max(0)
        });
    let remaining = billing::allowances::available_period_quantity(&period)
        .saturating_sub(extra)
        .max(0);
    UserAllowanceBalanceResponse {
        total_quantity: period.total_quantity,
        held_quantity: period.reserved_quantity.saturating_add(extra),
        allowance: allowance_response(allowance),
        period_start: period.period_start,
        period_end: period.period_end,
        consumed_quantity: period.consumed_quantity,
        reserved_quantity: period.reserved_quantity,
        remaining_quantity: remaining,
    }
}

async fn users_for_grants(
    db: &mongodb::Database,
    grants: &[CreditGrant],
) -> AppResult<HashMap<String, User>> {
    let ids: Vec<&str> = grants
        .iter()
        .map(|grant| grant.recipient_user_id.as_str())
        .collect();
    let mut users = HashMap::new();
    if ids.is_empty() {
        return Ok(users);
    }
    let mut cursor = db
        .collection::<User>(USERS)
        .find(doc! { "_id": { "$in": ids } })
        .await?;
    while let Some(user) = cursor.try_next().await? {
        users.insert(user.id.clone(), user);
    }
    Ok(users)
}

fn activation_state(grant: &CreditGrant) -> CreditGrantActivationState {
    if grant.issued_ledgered_at.is_some() {
        CreditGrantActivationState::Active
    } else {
        CreditGrantActivationState::PendingActivation
    }
}

async fn rollout_for_grants(
    db: &mongodb::Database,
    grants: &[CreditGrant],
) -> AppResult<HashMap<String, bool>> {
    let users = users_for_grants(db, grants).await?;
    rollout_for_users(db, &users).await
}

async fn rollout_for_users(
    db: &mongodb::Database,
    users: &HashMap<String, User>,
) -> AppResult<HashMap<String, bool>> {
    let pairs: Vec<(String, bool)> = futures::stream::iter(users.values().cloned())
        .map(|user| {
            let db = db.clone();
            async move {
                let enabled =
                    crate::services::feature_flag_service::billing_recipient_rollout_enabled(
                        &db, &user,
                    )
                    .await?;
                Ok::<_, AppError>((user.id, enabled))
            }
        })
        .buffer_unordered(16)
        .try_collect()
        .await?;
    Ok(pairs.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::user::{COLLECTION_NAME as USERS, UserType};
    use crate::services::feature_flag_service::{self, BILLING_FLAG_KEY, FlagTarget};
    use crate::services::role_service;
    use crate::test_utils::{connect_test_database, test_app_state, test_auth_user, test_user};
    use axum::extract::{Path, Query, State};
    use uuid::Uuid;

    #[test]
    fn allowance_preview_counts_unapplied_extra_holds_against_frozen_period_limit() {
        let now = bson::DateTime::now();
        let allowance: UsageAllowance = bson::from_document(doc! {
            "_id": "allowance", "service_id": "svc", "service_slug": "svc", "metric": "requests",
            "quantity": 200_i64, "recurrence": "daily", "target_kind": "all_users",
            "is_active": true, "created_by": "admin", "created_at": now, "updated_at": now,
        })
        .unwrap();
        let mut period: UsageAllowancePeriod = bson::from_document(doc! {
            "_id": "period", "allowance_id": "allowance", "owner_user_id": "owner",
            "total_quantity": 100_i64, "consumed_quantity": 20_i64, "reserved_quantity": 10_i64,
            "period_start": now, "created_at": now, "updated_at": now,
            "active_settlement": {"operation_id": "op", "usage_row_id": "row", "reserved_quantity": 10_i64,
                "consume_quantity": 15_i64, "applied": false, "updated_at": now},
        }).unwrap();
        let pending = user_allowance_response(allowance.clone(), period.clone());
        assert_eq!(
            (
                pending.total_quantity,
                pending.held_quantity,
                pending.remaining_quantity
            ),
            (100, 15, 65)
        );
        period.active_settlement.as_mut().unwrap().applied = true;
        let applied = user_allowance_response(allowance, period);
        assert_eq!(
            (applied.held_quantity, applied.remaining_quantity),
            (10, 70)
        );
    }

    pub(super) async fn setup(prefix: &str) -> Option<(AppState, String, String, String)> {
        let db = connect_test_database(prefix).await?;
        role_service::seed_system_roles(&db).await.ok()?;
        let role_ids = role_service::get_platform_role_ids(&db).await.ok()?;
        let admin_id = Uuid::new_v4().to_string();
        let operator_id = Uuid::new_v4().to_string();
        let user_id = Uuid::new_v4().to_string();
        let mut admin = test_user(&admin_id, UserType::Person);
        admin.role_ids.push(role_ids.admin);
        let mut operator = test_user(&operator_id, UserType::Person);
        operator.role_ids.push(role_ids.operator);
        db.collection(USERS)
            .insert_many([admin, operator, test_user(&user_id, UserType::Person)])
            .await
            .ok()?;
        Some((test_app_state(db), admin_id, operator_id, user_id))
    }

    #[tokio::test]
    async fn allowance_bundles_reject_mixed_fields_and_non_admin_writes() {
        let (state, admin_id, operator_id, user_id) = setup("bundle_handler_validation")
            .await
            .expect("MongoDB required");
        let body = serde_json::json!({
            "service_ref": "service", "target_kind": "all_users",
            "units": [{ "metric": "tokens", "quantity": 100, "recurrence": "daily" }],
        });
        for (field, value) in [
            ("metric", serde_json::json!("tokens")),
            ("quantity", serde_json::json!(100)),
            ("recurrence", serde_json::json!("daily")),
        ] {
            for value in [value, serde_json::Value::Null] {
                let mut mixed = body.clone();
                mixed[field] = value;
                let error = create_allowance(
                    State(state.clone()),
                    test_auth_user(&admin_id),
                    Json(serde_json::from_value(mixed).unwrap()),
                )
                .await
                .unwrap_err();
                assert!(
                    matches!(error, AppError::ValidationError(ref message) if message.contains("cannot be combined"))
                );
            }
        }
        for actor in [operator_id, user_id] {
            let auth = test_auth_user(&actor);
            let create = create_allowance(
                State(state.clone()),
                auth.clone(),
                Json(serde_json::from_value(body.clone()).unwrap()),
            )
            .await
            .unwrap_err();
            let replace = replace_allowance_bundle(
                State(state.clone()),
                auth.clone(),
                Path("bundle".into()),
                Json(serde_json::from_value(body.clone()).unwrap()),
            )
            .await
            .unwrap_err();
            let toggle = set_allowance_bundle_active(
                State(state.clone()),
                auth,
                Path("bundle".into()),
                Json(SetAllowanceBundleActiveRequest { is_active: false }),
            )
            .await
            .unwrap_err();
            for error in [create, replace, toggle] {
                assert!(matches!(error, AppError::Forbidden(_)));
            }
        }
        assert_eq!(
            state
                .db
                .collection::<UsageAllowance>(crate::models::usage_allowance::COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn operator_reads_credit_admin_surfaces_but_cannot_mutate_them() {
        let Some((state, _admin_id, operator_id, _user_id)) =
            setup("billing_credits_operator_access").await
        else {
            return;
        };
        let operator = test_auth_user(&operator_id);

        let _ = admin_list_grants(
            State(state.clone()),
            operator.clone(),
            Query(GrantListQuery {
                recipient_user_id: None,
                schedule_id: None,
                page: None,
                per_page: None,
            }),
        )
        .await
        .expect("operator grant GET should succeed");
        let _ = admin_list_allowances(State(state.clone()), operator.clone())
            .await
            .expect("operator allowance GET should succeed");

        let issue = issue_grant(
            State(state.clone()),
            operator.clone(),
            Json(IssueGrantRequest {
                allow_org_transfer: false,
                amount: None,
                service_limits: Vec::new(),
                request_id: None,
                amount_credits: 1,
                target_kind: BillingTargetKind::AllUsers,
                target_user_ids: Vec::new(),
                target_org_ids: Vec::new(),
                target_group_ids: Vec::new(),
                all_services: true,
                service_refs: Vec::new(),
                expires_at: None,
                reason: None,
            }),
        )
        .await
        .expect_err("operator grant POST should be forbidden");
        let revoke = revoke_grant(
            State(state.clone()),
            operator.clone(),
            Path("grant-1".to_string()),
        )
        .await
        .expect_err("operator grant DELETE should be forbidden");
        let create = create_allowance(
            State(state.clone()),
            operator.clone(),
            Json(CreateAllowanceRequest {
                metric: None,
                service_ref: "service-1".to_string(),
                quantity: Some(Some(1)),
                recurrence: Some(Some(AllowanceRecurrence::Daily)),
                target_kind: BillingTargetKind::AllUsers,
                target_user_ids: Vec::new(),
                target_org_ids: Vec::new(),
                target_group_ids: Vec::new(),
                units: None,
            }),
        )
        .await
        .expect_err("operator allowance POST should be forbidden");
        let update = update_allowance(
            State(state),
            operator,
            Path("allowance-1".to_string()),
            Json(UpdateAllowanceRequest {
                metric: None,
                is_active: Some(false),
                ..Default::default()
            }),
        )
        .await
        .expect_err("operator allowance PATCH should be forbidden");

        for error in [issue, revoke, create, update] {
            assert!(matches!(error, AppError::Forbidden(_)));
        }
    }

    #[tokio::test]
    async fn credits_manager_operator_issues_and_revokes_grants_only() {
        let Some((state, _admin_id, operator_id, user_id)) =
            setup("billing_credits_manager_access").await
        else {
            return;
        };
        let credits_manager = state
            .db
            .collection::<crate::models::role::Role>(crate::models::role::COLLECTION_NAME)
            .find_one(doc! { "slug": crate::models::role::CREDITS_MANAGER_ROLE_SLUG })
            .await
            .unwrap()
            .expect("credits manager role is seeded");
        for id in [&operator_id, &user_id] {
            role_service::assign_role_to_user(&state.db, id, &credits_manager.id)
                .await
                .unwrap();
        }
        // amount 0 passes authorization and then fails validation.
        let issue_body = || {
            Json(IssueGrantRequest {
                allow_org_transfer: false,
                amount: None,
                service_limits: Vec::new(),
                request_id: None,
                amount_credits: 0,
                target_kind: BillingTargetKind::AllUsers,
                target_user_ids: Vec::new(),
                target_org_ids: Vec::new(),
                target_group_ids: Vec::new(),
                all_services: true,
                service_refs: Vec::new(),
                expires_at: None,
                reason: None,
            })
        };

        let operator = test_auth_user(&operator_id);
        let issue = issue_grant(State(state.clone()), operator.clone(), issue_body())
            .await
            .expect_err("invalid amount");
        assert!(matches!(issue, AppError::ValidationError(_)), "{issue:?}");
        let revoke = revoke_grant(
            State(state.clone()),
            operator.clone(),
            Path("missing-grant".to_string()),
        )
        .await
        .expect_err("grant does not exist");
        assert!(!matches!(revoke, AppError::Forbidden(_)), "{revoke:?}");
        let create = create_allowance(
            State(state.clone()),
            operator,
            Json(CreateAllowanceRequest {
                metric: None,
                service_ref: "service-1".to_string(),
                quantity: Some(Some(1)),
                recurrence: Some(Some(AllowanceRecurrence::Daily)),
                target_kind: BillingTargetKind::AllUsers,
                target_user_ids: Vec::new(),
                target_org_ids: Vec::new(),
                target_group_ids: Vec::new(),
                units: None,
            }),
        )
        .await
        .expect_err("allowances stay admin-only");
        assert!(matches!(create, AppError::Forbidden(_)));

        // The role alone does nothing for a regular user.
        let user = test_auth_user(&user_id);
        let issue = issue_grant(State(state.clone()), user.clone(), issue_body())
            .await
            .expect_err("regular user");
        let revoke = revoke_grant(State(state.clone()), user, Path("missing-grant".into()))
            .await
            .expect_err("regular user");
        for error in [issue, revoke] {
            assert!(matches!(error, AppError::Forbidden(_)), "{error:?}");
        }
        state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn user_benefit_reads_enforce_billing_rollout() {
        let Some((state, admin_id, _operator_id, user_id)) =
            setup("billing_credits_rollout_gate").await
        else {
            return;
        };
        feature_flag_service::set_platform_override(
            &state.db,
            BILLING_FLAG_KEY,
            &FlagTarget::User(user_id.clone()),
            false,
            &admin_id,
        )
        .await
        .expect("disable billing for user");
        let user = test_auth_user(&user_id);

        let grants = user_list_grants(
            State(state.clone()),
            user.clone(),
            Query(BillingBenefitsQuery::default()),
        )
        .await
        .expect_err("unflagged user grant read should be forbidden");
        let allowances =
            user_list_allowances(State(state), user, Query(BillingBenefitsQuery::default()))
                .await
                .expect_err("unflagged user allowance read should be forbidden");

        assert!(matches!(grants, AppError::Forbidden(_)));
        assert!(matches!(allowances, AppError::Forbidden(_)));
    }

    #[tokio::test]
    async fn handler_validation_rejects_invalid_grant_and_allowance_payloads() {
        let Some((state, admin_id, _operator_id, _user_id)) =
            setup("billing_credits_handler_validation").await
        else {
            return;
        };
        let admin = test_auth_user(&admin_id);

        let grant = issue_grant(
            State(state.clone()),
            admin.clone(),
            Json(IssueGrantRequest {
                allow_org_transfer: false,
                amount: None,
                service_limits: Vec::new(),
                request_id: None,
                amount_credits: 0,
                target_kind: BillingTargetKind::AllUsers,
                target_user_ids: Vec::new(),
                target_org_ids: Vec::new(),
                target_group_ids: Vec::new(),
                all_services: true,
                service_refs: Vec::new(),
                expires_at: None,
                reason: None,
            }),
        )
        .await
        .expect_err("zero-credit grant should fail validation");
        let allowance = create_allowance(
            State(state),
            admin,
            Json(CreateAllowanceRequest {
                metric: None,
                service_ref: "service-1".to_string(),
                quantity: Some(Some(0)),
                recurrence: Some(Some(AllowanceRecurrence::Monthly)),
                target_kind: BillingTargetKind::AllUsers,
                target_user_ids: Vec::new(),
                target_org_ids: Vec::new(),
                target_group_ids: Vec::new(),
                units: None,
            }),
        )
        .await
        .expect_err("zero-unit allowance should fail validation");

        assert!(matches!(grant, AppError::ValidationError(_)));
        assert!(matches!(allowance, AppError::ValidationError(_)));
    }
}

#[cfg(test)]
mod target_tests;

#[derive(Debug, Serialize, ToSchema)]
pub struct ServiceLimitResponse {
    pub key: String,
    pub service_ids: Vec<String>,
    pub service_slugs: Vec<String>,
    pub label: Option<String>,
    pub limit: String,
    pub consumed: String,
    pub reserved: String,
    pub held: String,
}
impl From<&crate::models::credit_service_limit::CreditServiceLimit> for ServiceLimitResponse {
    fn from(rule: &crate::models::credit_service_limit::CreditServiceLimit) -> Self {
        Self {
            key: rule.key.clone(),
            service_ids: rule.service_ids.clone(),
            service_slugs: rule.service_slugs.clone(),
            label: rule.label.clone(),
            limit: rule.limit.to_string(),
            consumed: rule.consumed.to_string(),
            reserved: rule.reserved.to_string(),
            held: rule.reserved.to_string(),
        }
    }
}
pub(super) fn require_allocation_capability(state: &AppState) -> AppResult<()> {
    if !state.config.billing_allocations_enabled {
        return Err(AppError::Conflict(
            "Credit allocation policies are not enabled on this deployment".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AllocationOverviewResponse {
    pub allocations_v1: bool,
    pub recipient_schedules: bool,
    pub schedule_seeding: bool,
    pub summary: billing::summaries::AllocationSummary,
}
#[utoipa::path(get, path = "/api/v1/admin/credits/allocations/summary", tag = "Admin Credits", responses((status = 200, body = AllocationOverviewResponse)), security(("bearer_auth" = [])))]
pub async fn allocation_summary(
    State(state): State<AppState>,
    auth: AuthUser,
) -> AppResult<Json<AllocationOverviewResponse>> {
    require_admin_or_operator(&state, &auth, "admin.credits.allocations.summary").await?;
    Ok(Json(AllocationOverviewResponse {
        allocations_v1: state.config.billing_allocations_enabled,
        recipient_schedules: state.config.billing_allocations_enabled
            && crate::services::security_readiness_service::require_serving(
                &state.db,
                billing::schedules::recipients::READINESS,
            )
            .await
            .is_ok(),
        schedule_seeding: true,
        summary: billing::summaries::allocations(
            &state.db,
            None,
            billing::database_now(&state.db).await?,
        )
        .await?,
    }))
}
#[utoipa::path(post, path = "/api/v1/admin/credits/allocations", tag = "Admin Credits", request_body = IssueGrantRequest, responses((status = 200, body = IssueGrantResponse)), security(("bearer_auth" = [])))]
pub async fn allocate(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<IssueGrantRequest>,
) -> AppResult<Json<IssueGrantResponse>> {
    require_allocation_capability(&state)?;
    issue_grant(State(state), auth, Json(body)).await
}
#[utoipa::path(delete, path = "/api/v1/admin/credits/allocations/{grant_id}", tag = "Admin Credits", params(("grant_id" = String, Path)), responses((status = 200, body = CreditGrantResponse)), security(("bearer_auth" = [])))]
pub async fn reclaim(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<CreditGrantResponse>> {
    require_allocation_capability(&state)?;
    revoke_grant(State(state), auth, Path(id)).await
}

#[cfg(test)]
mod allocation_tests;
