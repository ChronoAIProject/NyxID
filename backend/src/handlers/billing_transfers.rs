use axum::{
    Json,
    extract::{Path, Query, State},
};
use chrono::{DateTime, Duration, Utc};
use futures::TryStreamExt;
use mongodb::bson::{self, Document, doc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        billing_credit_transfer::{
            BillingCreditTransfer, COLLECTION_NAME as TRANSFERS, CreditTransferSourceKind,
            CreditTransferStatus, CreditTransferTriggerKind,
        },
        billing_target::BillingServiceScope,
        credits::Credits,
        org_membership::OrgRole,
        user::{COLLECTION_NAME as USERS, User},
    },
    mw::auth::{AuthUser, require_first_party_human},
    services::billing::{
        grants,
        transfers::{self, TransferInput},
    },
};

pub(super) async fn human_actor(state: &AppState, auth: &AuthUser) -> AppResult<String> {
    require_first_party_human(auth)?;
    let actor = auth.user_id.to_string();
    if state.db.collection::<Document>(USERS).find_one(doc! {
        "_id":&actor,"user_type":{"$ne":"org"},"is_active":true,"platform_personal_deleting":{"$ne":true},
        "platform_personal_retirement_pending":{"$ne":true}
    }).await?.is_none() {
        return Err(AppError::Forbidden("An active personal account is required".into()));
    }
    Ok(actor)
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateTransferRequest {
    pub destination_org_id: String,
    pub source_kind: CreditTransferSourceKind,
    pub source_grant_id: Option<String>,
    pub amount: Credits,
    pub idempotency_key: String,
    pub note: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TransferResponse {
    pub id: String,
    pub idempotency_key: String,
    pub actor_user_id: String,
    pub trigger_kind: CreditTransferTriggerKind,
    pub funding_link_id: Option<String>,
    pub source_owner_id: String,
    pub destination_owner_id: String,
    pub source_kind: CreditTransferSourceKind,
    pub source_grant_id: Option<String>,
    pub destination_grant_id: Option<String>,
    pub amount: Credits,
    pub status: CreditTransferStatus,
    pub note: Option<String>,
    pub grant_expires_at: Option<DateTime<Utc>>,
    pub grant_scope: Option<BillingServiceScope>,
    pub failure_code: Option<String>,
    pub failure_message: Option<String>,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
    pub earliest_lot_expiry_at: Option<DateTime<Utc>>,
    pub reused: bool,
}

impl TransferResponse {
    fn from_row(row: BillingCreditTransfer, reused: bool, actor: &str) -> Self {
        let earliest_lot_expiry_at = row
            .provider_receipt
            .as_deref()
            .and_then(|receipt| {
                serde_json::from_str::<
                        crate::services::billing::lago_client::WalletTransferReceipt,
                    >(receipt)
                    .ok()
            })
            .and_then(|receipt| {
                receipt
                    .allocated_lots
                    .into_iter()
                    .map(|lot| lot.original_settled_at + Duration::days(365))
                    .min()
            });
        let donor = row.source_owner_id == actor;
        Self {
            id: row.id,
            idempotency_key: row.idempotency_key,
            actor_user_id: row.actor_user_id,
            trigger_kind: row.trigger_kind,
            funding_link_id: row.funding_link_id,
            source_owner_id: row.source_owner_id,
            destination_owner_id: row.destination_owner_id,
            source_kind: row.source_kind,
            source_grant_id: if donor { row.source_grant_id } else { None },
            destination_grant_id: row.destination_grant_id,
            amount: row.amount,
            status: row.status,
            note: row.note,
            grant_expires_at: row.grant_expires_at,
            grant_scope: row.grant_scope,
            failure_code: row.failure_code,
            failure_message: if donor { row.failure_message } else { None },
            created_at: row.created_at,
            completed_at: row.completed_at,
            updated_at: row.updated_at,
            earliest_lot_expiry_at,
            reused,
        }
    }
}

async fn admission(state: &AppState, actor: &str, org: &str) -> AppResult<()> {
    if !state.billing.billing_enabled() {
        return Err(AppError::Forbidden(
            "Organization credit funding is unavailable".into(),
        ));
    }
    let role = transfers::member_role(&state.db, actor, org).await?;
    transfers::check_rollout(&state.db, actor, org, role).await
}

#[utoipa::path(post, operation_id = "billing_transfers_create",path="/api/v1/billing/transfers",tag="Billing",request_body=CreateTransferRequest,
    responses((status=200,body=TransferResponse)),security(("bearer_auth"=[])))]
pub async fn create(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<CreateTransferRequest>,
) -> AppResult<Json<TransferResponse>> {
    let actor = human_actor(&state, &auth).await?;
    admission(&state, &actor, &body.destination_org_id).await?;
    let input = TransferInput {
        destination_org_id: body.destination_org_id,
        source_kind: body.source_kind,
        source_grant_id: body.source_grant_id,
        amount: body.amount,
        idempotency_key: body.idempotency_key,
        note: body.note,
    };
    let (row, reused) = match input.source_kind {
        CreditTransferSourceKind::Grant => {
            transfers::submit_grant(
                &state.db,
                &actor,
                input,
                state.config.billing_allocations_enabled,
            )
            .await?
        }
        CreditTransferSourceKind::Wallet => {
            let lago = state.billing.lago_client().ok_or_else(|| {
                AppError::CreditTransferUnsupported(
                    "A compatible atomic provider is required".into(),
                )
            })?;
            transfers::wallet::submit(&state.db, lago.as_ref(), &actor, input).await?
        }
    };
    Ok(Json(TransferResponse::from_row(row, reused, &actor)))
}

#[derive(Debug, Deserialize)]
pub struct TransferSourcesQuery {
    pub destination_org_id: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TransferGrantSource {
    pub grant_id: String,
    pub reason: Option<String>,
    pub available: Credits,
    pub remaining: Credits,
    pub scope: BillingServiceScope,
    pub expires_at: Option<DateTime<Utc>>,
    pub full_transfer_only: bool,
    pub full_transfer_blocked_by_holds: bool,
    pub eligible_for_auto_link: bool,
    pub service_limits: Vec<super::billing_credits::ServiceLimitResponse>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TransferWalletSource {
    pub available: Credits,
    pub transferable: Credits,
    pub suspended: bool,
    pub busy: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TransferSourcesResponse {
    pub source_owner_id: String,
    pub wallet: Option<TransferWalletSource>,
    pub destination_org_id: String,
    pub destination_org_name: String,
    pub destination_ready: bool,
    pub destination_unready_reason: Option<String>,
    pub wallet_transfer_unavailable_reason: Option<String>,
    pub wallet_transfer_supported: bool,
    pub wallet_transfer_step_credits: Credits,
    pub grants: Vec<TransferGrantSource>,
    pub total_transferable_grants: Credits,
}

#[utoipa::path(get,path="/api/v1/billing/transfers/sources",tag="Billing",
    params(("destination_org_id"=String,Query)),responses((status=200,body=TransferSourcesResponse)),security(("bearer_auth"=[])))]
pub async fn sources(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<TransferSourcesQuery>,
) -> AppResult<Json<TransferSourcesResponse>> {
    let actor = human_actor(&state, &auth).await?;
    admission(&state, &actor, &query.destination_org_id).await?;
    let org = state
        .db
        .collection::<User>(USERS)
        .find_one(doc! {"_id":&query.destination_org_id})
        .await?
        .ok_or_else(|| AppError::NotFound("Organization not found".into()))?;
    let now = Utc::now();
    let mut available = Vec::new();
    for grant in grants::list_active_for_user(&state.db, &actor, now).await? {
        if !transfers::grant_eligible(&grant, now, &org.id) {
            continue;
        }
        if !grant.service_limits.is_empty()
            && (!state.config.billing_allocations_enabled
                || crate::services::billing::service_limits::realizable(&grant)? <= Credits::ZERO)
        {
            continue;
        }
        let amount = grants::available_grant(&grant)?;
        if amount <= Credits::ZERO {
            continue;
        }
        available.push(TransferGrantSource {
            grant_id: grant.id,
            reason: grant.reason,
            available: amount,
            remaining: grant.remaining,
            eligible_for_auto_link: grant.scope.all_services && grant.service_limits.is_empty(),
            service_limits: grant
                .service_limits
                .iter()
                .map(super::billing_credits::ServiceLimitResponse::from)
                .collect(),
            scope: grant.scope,
            expires_at: grant.expires_at,
            full_transfer_only: !grant.service_limits.is_empty(),
            full_transfer_blocked_by_holds: !grant.service_limits.is_empty()
                && (grant.reserved != Credits::ZERO
                    || grant.active_settlement.is_some()
                    || grant
                        .service_limits
                        .iter()
                        .any(|rule| rule.reserved != Credits::ZERO)),
        });
    }
    let destination = state.billing.get_wallet(&org.id).await?;
    let ready = destination.as_ref().is_some_and(transfers::wallet_ready);
    let lago = state.billing.lago_client();
    let supported = transfers::wallet::supported(lago.as_deref());
    let mut unavailable = if supported {
        None
    } else {
        Some("provider_wallet_transfer_unsupported".to_owned())
    };
    if supported
        && ready
        && let (Some(lago), Some(destination)) = (lago.as_deref(), destination.as_ref())
    {
        match lago
            .wallet_transfer_eligible(destination.lago_wallet_id.as_deref().unwrap_or(""))
            .await
        {
            Ok(true) => {}
            Ok(false) => unavailable = Some("destination_wallet_ineligible".into()),
            Err(_) => unavailable = Some("provider_wallet_transfer_unavailable".into()),
        }
    }
    let wallet = match state.billing.get_wallet(&actor).await? {
        Some(wallet) => {
            let busy = !transfers::wallet::unencumbered(&wallet);
            let mut transferable = Credits::ZERO;
            if unavailable.is_none() {
                if !transfers::wallet_ready(&wallet) || busy {
                    unavailable = Some("source_wallet_unavailable".into());
                } else if let Some(lago) = lago.as_deref() {
                    match lago
                        .wallet_transfer_eligible(wallet.lago_wallet_id.as_deref().unwrap_or(""))
                        .await
                    {
                        Ok(true) => {
                            match transfers::wallet::transferable_balance(lago, &wallet, now).await
                            {
                                Ok(amount) => transferable = amount,
                                Err(_) => {
                                    unavailable =
                                        Some("provider_wallet_transfer_unavailable".into())
                                }
                            }
                        }
                        Ok(false) => unavailable = Some("source_wallet_ineligible".into()),
                        Err(_) => unavailable = Some("provider_wallet_transfer_unavailable".into()),
                    }
                }
            }
            Some(TransferWalletSource {
                available: wallet.available_credits()?.max(Credits::ZERO),
                transferable,
                suspended: wallet.is_suspended(),
                busy,
            })
        }
        None => {
            if unavailable.is_none() {
                unavailable = Some("source_wallet_unavailable".into());
            }
            None
        }
    };
    let total_transferable_grants = Credits::checked_sum(
        available
            .iter()
            .filter(|grant| !grant.full_transfer_blocked_by_holds)
            .map(|grant| grant.available),
    )?;
    Ok(Json(TransferSourcesResponse {
        source_owner_id: actor,
        wallet,
        destination_org_id: org.id,
        destination_org_name: org.display_name.unwrap_or_else(|| "Organization".into()),
        destination_ready: ready,
        destination_unready_reason: (!ready).then(|| "destination_wallet_unavailable".into()),
        wallet_transfer_unavailable_reason: unavailable,
        wallet_transfer_supported: supported,
        wallet_transfer_step_credits: Credits::from_pico(10_000_000_000)?,
        grants: available,
        total_transferable_grants,
    }))
}

#[derive(Debug, Deserialize)]
pub struct TransferListQuery {
    pub owner_id: Option<String>,
    pub destination_org_id: Option<String>,
    pub mine_only: Option<bool>,
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub period: Option<String>,
}
#[derive(Debug, Serialize, ToSchema)]
pub struct TransferListResponse {
    pub transfers: Vec<TransferResponse>,
    pub page: u32,
    pub per_page: u32,
    pub total: u64,
}

#[utoipa::path(get, operation_id = "billing_transfers_list",path="/api/v1/billing/transfers",tag="Billing",
    params(("owner_id"=Option<String>,Query,description="Organization incoming contributions (admin only)"),
        ("destination_org_id"=Option<String>,Query,description="Filter personal contributions by organization"),
        ("mine_only"=Option<bool>,Query,description="Required when using destination_org_id"),
        ("period"=Option<String>,Query),("page"=Option<u32>,Query),("per_page"=Option<u32>,Query)),
    responses((status=200,body=TransferListResponse)),security(("bearer_auth"=[])))]
pub async fn list(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<TransferListQuery>,
) -> AppResult<Json<TransferListResponse>> {
    let actor = human_actor(&state, &auth).await?;
    if query.owner_id.is_some() && query.destination_org_id.is_some() {
        return Err(AppError::ValidationError("Select one history scope".into()));
    }
    let mut filter = doc! {"source_owner_id":&actor};
    if let Some(org) = query.owner_id.as_deref() {
        if transfers::member_role(&state.db, &actor, org).await? != OrgRole::Admin {
            return Err(AppError::Forbidden(
                "Organization administrator is required".into(),
            ));
        }
        filter = doc! {"destination_owner_id":org};
    } else if let Some(org) = query.destination_org_id.as_deref() {
        if query.mine_only != Some(true) {
            return Err(AppError::Forbidden(
                "Only your contributions are available".into(),
            ));
        }
        transfers::member_role(&state.db, &actor, org).await?;
        filter.insert("destination_owner_id", org);
    }
    let period = match query.period.as_deref().unwrap_or("30d") {
        "24h" => Some(Duration::days(1)),
        "7d" => Some(Duration::days(7)),
        "30d" => Some(Duration::days(30)),
        "90d" => Some(Duration::days(90)),
        "all" => None,
        _ => return Err(AppError::ValidationError("Invalid history period".into())),
    };
    if let Some(period) = period {
        filter.insert(
            "created_at",
            doc! {"$gte":bson::DateTime::from_chrono(Utc::now()-period)},
        );
    }
    let rows = state.db.collection::<BillingCreditTransfer>(TRANSFERS);
    let page = query.page.unwrap_or(1).max(1);
    let per_page = query.per_page.unwrap_or(20).clamp(1, 50);
    let total = rows.count_documents(filter.clone()).await?;
    let transfers = rows
        .find(filter)
        .sort(doc! {"created_at":-1,"_id":-1})
        .skip(u64::from(page - 1) * u64::from(per_page))
        .limit(i64::from(per_page))
        .await?
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .map(|row| TransferResponse::from_row(row, false, &actor))
        .collect();
    Ok(Json(TransferListResponse {
        transfers,
        page,
        per_page,
        total,
    }))
}

#[utoipa::path(get,path="/api/v1/billing/transfers/{id}",tag="Billing",params(("id"=String,Path)),
    responses((status=200,body=TransferResponse)),security(("bearer_auth"=[])))]
pub async fn detail(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<TransferResponse>> {
    let actor = human_actor(&state, &auth).await?;
    let row = state
        .db
        .collection::<BillingCreditTransfer>(TRANSFERS)
        .find_one(doc! {"_id":id})
        .await?
        .ok_or_else(|| AppError::NotFound("Credit transfer not found".into()))?;
    if row.source_owner_id != actor
        && !matches!(
            transfers::member_role(&state.db, &actor, &row.destination_owner_id).await,
            Ok(OrgRole::Admin)
        )
    {
        return Err(AppError::NotFound("Credit transfer not found".into()));
    }
    Ok(Json(TransferResponse::from_row(row, false, &actor)))
}
