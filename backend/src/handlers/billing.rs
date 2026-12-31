use crate::crypto::hmac_keys::HmacKeyInit;
use crate::models::credits::Credits;
use crate::services::billing::amounts::credit_expr;
use crate::services::billing::webhook::MAX_BILLING_WEBHOOK_BODY_BYTES;
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use futures::TryStreamExt;
use hmac::{Hmac, Mac};
use mongodb::bson::{self, Bson, Document, doc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use utoipa::ToSchema;

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::billing_rate_cache::BillingRateCache;
use crate::models::billing_topup_session::BillingTopUpStatus;
use crate::models::billing_wallet::{BillingWallet, CollectionState, PlanKind};
use crate::models::service_billing::BillingMetric;
use crate::models::usage_meter::COLLECTION_NAME as USAGE_METER;
use crate::mw::auth::AuthUser;

#[path = "billing_usage_groups.rs"]
mod usage_groups;
#[path = "billing_usage_window.rs"]
mod usage_window;
#[path = "billing_work_export.rs"]
pub mod work_export;

type HmacSha256 = Hmac<Sha256>;

const LAGO_SIGNATURE_HEADER: &str = "x-lago-signature";
const LAGO_SIGNATURE_ALGORITHM_HEADER: &str = "x-lago-signature-algorithm";
const LAGO_UNIQUE_KEY_HEADER: &str = "x-lago-unique-key";
const LAGO_HMAC_SHA256_ALGORITHM: &str = "hmac";

#[derive(Debug, Default, Deserialize)]
pub struct UsageQuery {
    pub from: Option<String>,
    pub to: Option<String>,
    pub group_by: Option<String>,
    pub owner_id: Option<String>,
    pub machine_id: Option<String>,
    pub job_id: Option<String>,
    pub period: Option<String>,
    /// `day` additionally splits rows by UTC calendar day for usage charts.
    pub bucket: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BillingUsageResponse {
    pub machine_id: Option<String>,
    pub job_id: Option<String>,
    pub owner_id: String,
    pub period: String,
    pub covers_from: DateTime<Utc>,
    pub rows: Vec<BillingUsageRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub covers_to: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<usage_groups::UsageGroup>>,
    pub totals: BillingUsageTotals,
    pub billing: BillingReadOnlyBlock,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BillingUsageRow {
    pub conversation_id: Option<String>,
    pub model_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_id: Option<String>,
    pub model_calls: i64,
    pub tool_calls: i64,
    #[serde(skip)]
    model_tokens: Option<crate::models::service_billing::TokenBreakdown>,
    /// A verified organization channel guest, never a platform sender ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org_channel_guest: Option<crate::models::org_channel::GuestUsage>,
    /// Verified gateway origin, independent of the runtime running-seconds SKU.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_usage: Option<crate::models::usage_meter::MachineUsageAttribution>,
    pub operation: Option<String>,
    pub service_slug: Option<String>,
    pub service_id: Option<String>,
    pub metric: BillingMetric,
    pub lago_metric_code: String,
    pub layer: String,
    /// Selection on detail rows, folded model on recent volume summaries.
    pub model: Option<String>,
    /// Agent (API key) the usage is attributed to; None for session auth.
    pub api_key_id: Option<String>,
    /// Resolved display name for `api_key_id`. The ledger stores only the id,
    /// so this is looked up per response — never render the bare UUID.
    pub api_key_name: Option<String>,
    pub quantity: i64,
    pub requests: i64,
    pub bytes: i64,
    pub events: i64,
    pub lago_acked: bool,
    pub detail_retained: bool,
    /// Recent usage summarized to keep the owner report bounded.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub summarized_for_volume: bool,
    /// False for observability-only usage without a chargeable wallet,
    /// including owners outside rollout: no cost, never pushed to Lago.
    pub billable: bool,
    /// The funding split is provisional until all contributing meters settle.
    pub funding_pending: bool,
    pub estimated_credits_micros: Option<i64>,
    pub estimated_credits: Option<Credits>,
    pub wallet_credits_micros: Option<i64>,
    pub wallet_credits: Option<Credits>,
    pub grant_credits_micros: Option<i64>,
    pub grant_credits: Option<Credits>,
    pub allowance_credits_micros: Option<i64>,
    pub allowance_credits: Option<Credits>,
    pub allowance_quantity: i64,
    /// Provider-reported token classes summed over the group (LLM traffic
    /// only). None when no row in the group carried a breakdown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_breakdown: Option<crate::models::service_billing::TokenBreakdown>,
    /// UTC day start; present only when requested with `bucket=day`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day: Option<chrono::DateTime<Utc>>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BillingUsageTotals {
    /// Any included row still has provisional funding.
    pub funding_pending: bool,
    pub quantity: i64,
    pub requests: i64,
    pub bytes: i64,
    pub events: i64,
    pub estimated_credits_micros: Option<i64>,
    pub estimated_credits: Option<Credits>,
    pub wallet_credits_micros: Option<i64>,
    pub wallet_credits: Option<Credits>,
    pub grant_credits_micros: Option<i64>,
    pub grant_credits: Option<Credits>,
    pub allowance_credits_micros: Option<i64>,
    pub allowance_credits: Option<Credits>,
    pub allowance_quantity: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BillingReadOnlyBlock {
    pub org_credit_funding_available: bool,
    pub charging_enabled: bool,
    pub lago_configured: bool,
    pub source: String,
    pub rates_are_approximate: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ProvisionWalletRequest {
    pub owner_id: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TopUpRequest {
    pub amount_credits: i64,
    pub idempotency_key: String,
    pub owner_id: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BillingWalletResponse {
    pub owner_id: String,
    pub plan_kind: PlanKind,
    pub collection_state: CollectionState,
    pub balance_credits: i64,
    pub reserved_credits: i64,
    pub pending_lago_debits: i64,
    pub pending_topup_expiry_credits: i64,
    pub pending_transfer_out_credits: i64,
    pub available_credits: i64,
    pub available_with_overdraft_credits: i64,
    pub has_payment_instrument: bool,
    pub overdraft_cap_credits: i64,
    pub suspended: bool,
    pub lago_customer_id: String,
    pub lago_subscription_id: Option<String>,
    pub lago_wallet_id: Option<String>,
    pub balance_synced_at: chrono::DateTime<Utc>,
    pub created_at: chrono::DateTime<Utc>,
    pub updated_at: chrono::DateTime<Utc>,
    pub created: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stripe_purchase_offer: Option<crate::services::billing::purchases::PurchaseOffer>,
    pub stripe_funded: bool,
    pub balance: Credits,
    pub reserved: Credits,
    pub pending_debits: Credits,
    pub pending_expiry: Credits,
    pub pending_transfers: Credits,
    pub available: Credits,
    pub available_with_overdraft: Credits,
    pub overdraft_cap: Credits,
}

/// Stored exact balances for the native personal balance card.
#[derive(Debug, Serialize, ToSchema)]
pub struct WalletViewResponse {
    pub balance: Credits,
    pub reserved: Credits,
    pub pending_debits: Credits,
    pub pending_expiry: Credits,
    pub pending_transfers: Credits,
    pub available: Credits,
    pub overdraft_cap: Credits,
    pub unit: &'static str,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WalletReadinessResponse {
    pub status: &'static str,
    pub reason: Option<&'static str>,
    pub retryable: bool,
    pub retry_after_seconds: Option<i64>,
    pub wallet: Option<BillingWalletResponse>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TopUpResponse {
    pub owner_id: String,
    pub amount_credits: i64,
    pub idempotency_key: String,
    pub checkout_url: String,
    pub payment_provider: Option<String>,
    pub stripe_funded: bool,
    pub lago_wallet_transaction_id: Option<String>,
    pub lago_invoice_id: Option<String>,
    pub status: BillingTopUpStatus,
    pub reused: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LagoWebhookResponse {
    pub ok: bool,
    pub action: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TopUpHistoryEntry {
    pub id: String,
    pub created_at: chrono::DateTime<Utc>,
    pub amount_credits: i64,
    /// paid | pending | expired | failed | voided
    pub status: String,
    pub invoice_number: Option<String>,
    pub lago_invoice_id: Option<String>,
    /// Present while the checkout can still be completed.
    pub checkout_url: Option<String>,
    /// True when a receipt PDF can be downloaded for this top-up.
    pub receipt_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stripe: Option<StripePurchaseHistory>,
    pub paid_at: Option<chrono::DateTime<Utc>>,
    pub credits_expire_at: Option<chrono::DateTime<Utc>>,
    pub expired_credits_micros: i64,
    pub expired_credits: Credits,
    pub transferred_out_credits: Credits,
    pub credits_expired_at: Option<chrono::DateTime<Utc>>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct StripePurchaseHistory {
    pub currency: String,
    pub subtotal_minor: i64,
    pub total_minor: Option<i64>,
    pub document_available: bool,
    pub refunded_minor: i64,
    pub reversals: Vec<StripePurchaseReversalHistory>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct StripePurchaseReversalHistory {
    pub kind: String,
    pub amount_minor: i64,
    pub returned_credits: i64,
    pub provider_status: String,
    pub resolution_status: Option<crate::models::billing_topup_session::StripeReversalState>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TopUpHistoryResponse {
    pub owner_id: String,
    pub topups: Vec<TopUpHistoryEntry>,
    pub page: u32,
    pub per_page: u32,
    pub total: u64,
}

#[derive(Debug, Deserialize)]
pub struct TopUpHistoryQuery {
    pub owner_id: Option<String>,
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub period: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct InvoiceDownloadResponse {
    pub file_url: String,
}

#[utoipa::path(
    get, operation_id = "billing_get_usage",
    path = "/api/v1/billing/usage",
    tag = "Billing",
    params(
        ("owner_id" = Option<String>, Query, description = "Organization owner; requires org admin"),
        ("period" = Option<String>, Query, description = "Usage period: 24h, 7d, 30d, 90d, or all; periods longer than 30 days align to whole UTC days and use permanent rollups; high-volume windows also use summaries within retention"),
        ("from" = Option<String>, Query, description="Inclusive RFC3339 start, paired with to"),
        ("to" = Option<String>, Query, description="Exclusive RFC3339 end, up to 31 days after from"),
        ("group_by" = Option<String>, Query, description="Comma-separated day, turn, conversation, agent, trigger"),
        ("bucket" = Option<String>, Query, description = "`day` splits rows by UTC day")
    ),
    responses(
        (status = 200, description = "Billing usage summary", body = BillingUsageResponse)
    ),
    security(("bearer_auth" = []))
)]
pub async fn get_usage(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<UsageQuery>,
) -> AppResult<Json<BillingUsageResponse>> {
    if query.group_by.is_some() || query.from.is_some() || query.to.is_some() {
        return tokio::time::timeout(
            std::time::Duration::from_secs(20),
            owner_usage(&state, &auth_user, query),
        )
        .await
        .map_err(|_| AppError::AdminUsageQueryTimeout)?;
    }
    owner_usage(&state, &auth_user, query).await
}

/// Use the billing page's owner checks, exact amounts and coverage. Never provision a wallet.
pub(super) async fn account_spending(
    state: &AppState,
    auth: &AuthUser,
    args: &serde_json::Value,
) -> AppResult<serde_json::Value> {
    use super::billing_credits::{grant_response, user_allowance_response};
    use crate::services::billing::{allowances, grants};
    use serde_json::json;
    let actor = auth.user_id.to_string();
    let org = args["org_id"].as_str();
    if let Some(id) = org {
        let (org, _) =
            crate::services::org_service::get_org_for_read(&state.db, &actor, id).await?;
        if !org.is_active {
            return Err(AppError::OrgMembershipRequired);
        }
    }
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_benefit_read(&actor, org)
        .await?
        .owner_id;
    ensure_billing_rollout(state, &owner, &actor).await?;
    let page = args["page"].as_u64().unwrap_or(1) as usize;
    const SIZE: usize = 10;
    let offset = (page - 1) * SIZE;
    let now = crate::services::billing::database_now(&state.db).await?;
    let grants = grants::list_active_for_user(&state.db, &owner, now).await?;
    let allowances = allowances::list_current_for_user(&state.db, &owner, Utc::now()).await?;
    let more = grants.len().max(allowances.len()) > offset + SIZE;
    let mut credits = Vec::new();
    for g in grants.into_iter().skip(offset).take(SIZE) {
        let g = grant_response(g, None, None, now)?;
        let limits = g
            .service_limits
            .iter()
            .map(|l| {
                json!({"services":l.service_slugs,"label":l.label,
            "limit":l.limit,"consumed":l.consumed,"held":l.held})
            })
            .collect::<Vec<_>>();
        credits.push(json!({"available":g.available,"expires_at":g.expires_at,"all_services":g.scope.all_services,
            "services":g.scope.service_slugs,"service_limits":limits}));
    }
    let mut limits = Vec::new();
    for (allowance, period) in allowances.into_iter().skip(offset).take(SIZE) {
        let a = user_allowance_response(allowance, period);
        limits.push(json!({
            "service":a.allowance.service_slug, "metric":a.allowance.metric, "period_end":a.period_end,
            "total":a.total_quantity, "held":a.held_quantity, "remaining":a.remaining_quantity
        }));
    }
    let mut value = json!({"unit":"credits","grants":credits,"allowances":limits,"more":more});
    match state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor, org)
        .await
    {
        Ok(_) => {}
        Err(AppError::Forbidden(_)) => {
            value["wallet_and_usage"] = json!("Unavailable without organization admin access.");
            return Ok(value);
        }
        Err(error) => return Err(error),
    }
    let wallet = state.billing.get_wallet(&owner).await?;
    value["wallet"] = json!(wallet.map(WalletViewResponse::from_wallet).transpose()?);
    // Show the same dated paid lots as top-up history, without checkout
    // identifiers, payment links, or a provider call. The amount purchased
    // is not the amount still available after use.
    let topups: Vec<Document> = state
        .db
        .collection::<Document>(crate::models::billing_topup_session::COLLECTION_NAME)
        .find(doc! {
            "owner_id": &owner, "paid_at": {"$type":"date"}, "credits_expired_at": null,
            "credits_expire_at": {"$gt": bson::DateTime::now()}
        })
        .projection(doc! {"_id":0,"credits_expire_at":1,"paid_at":1,"amount_credits":1})
        .sort(doc! {"credits_expire_at":1,"_id":1})
        .skip(offset as u64)
        .limit((SIZE + 1) as i64)
        .await?
        .try_collect()
        .await?;
    let more = more || topups.len() > SIZE;
    let mut dated = Vec::new();
    for row in topups.into_iter().take(SIZE) {
        dated.push(json!({
            "purchased_credits":doc_i64(&row,"amount_credits"),
            "paid_at":row.get_datetime("paid_at").ok().map(|t| t.to_chrono()),
            "expires_at":row.get_datetime("credits_expire_at").ok().map(|t| t.to_chrono())
        }));
    }
    value["dated_purchases"] = json!(dated);
    let Json(usage) = owner_usage(
        state,
        auth,
        UsageQuery {
            owner_id: Some(owner),
            period: args["period"].as_str().map(str::to_owned),
            from: None,
            to: None,
            group_by: None,
            machine_id: None,
            job_id: None,
            bucket: None,
        },
    )
    .await?;
    let mut groups = std::collections::BTreeMap::new();
    for row in &usage.rows {
        groups
            .entry(row.service_slug.as_deref().unwrap_or("unattributed"))
            .or_insert_with(Vec::new)
            .push(row.estimated_credits);
    }
    let mut services = Vec::new();
    value["more"] = json!(more || groups.len() > offset + SIZE);
    for (service, costs) in groups.into_iter().skip(offset).take(SIZE) {
        services.push(
            json!({"service":service,"unpriced_rows":costs.iter().filter(|c|c.is_none()).count(),
            "estimated_credits":sum_optional(costs.into_iter())?}),
        );
    }
    value["usage"] = json!({"period":usage.period,"from":usage.covers_from,"to":usage.covers_to,"by_service":services,
        "estimated_credits":usage.totals.estimated_credits,"wallet_credits":usage.totals.wallet_credits,
        "funding_pending":usage.totals.funding_pending,"rates_are_approximate":usage.billing.rates_are_approximate,
        "instructions":"Report estimates in credits. Missing cost is unknown. Dated purchases show original amounts, not remaining credits. Allowance quantities use the stated metric."});
    Ok(value)
}

async fn owner_usage(
    state: &AppState,
    auth_user: &AuthUser,
    query: UsageQuery,
) -> AppResult<Json<BillingUsageResponse>> {
    let actor_id = auth_user.user_id.to_string();
    let owner_id = if let Some(owner_id) = query.owner_id.as_deref() {
        let owner = state
            .billing
            .owner_resolver()
            .resolve_for_wallet_management(&actor_id, Some(owner_id))
            .await?;
        ensure_billing_rollout(state, &owner.owner_id, &actor_id).await?;
        owner.owner_id
    } else {
        actor_id.clone()
    };
    let window = if query.from.is_some() || query.to.is_some() {
        Some(
            crate::services::admin_usage_service::AdminUsageQuery {
                from: query.from,
                to: query.to,
                period: query.period.clone(),
                ..Default::default()
            }
            .validate(Utc::now())?
            .window,
        )
    } else {
        None
    };
    let period = window
        .as_ref()
        .map(|w| w.period.clone())
        .or(query.period)
        .unwrap_or_else(|| "30d".to_string());
    let group = usage_groups::Grouping::parse(query.group_by.as_deref())?;
    let machine_id = query
        .machine_id
        .map(|id| {
            uuid::Uuid::parse_str(&id)
                .map(|id| id.to_string())
                .map_err(|_| AppError::ValidationError("machine_id must be a UUID".into()))
        })
        .transpose()?;
    let job_id = query
        .job_id
        .map(|id| {
            uuid::Uuid::parse_str(&id)
                .map(|id| id.to_string())
                .map_err(|_| AppError::ValidationError("job_id must be a UUID".into()))
        })
        .transpose()?;
    let by_day = match query.bucket.as_deref() {
        None => false,
        Some("day") => true,
        Some(_) => {
            return Err(AppError::ValidationError(
                "bucket must be `day` when supplied".to_string(),
            ));
        }
    };
    let by_day = by_day || group.day;
    let requested_since = window
        .as_ref()
        .map_or_else(|| period_start(&period), |w| w.from);
    let until = window.as_ref().map(|w| w.to);
    let long_period = matches!(period.as_str(), "90d" | "all");
    let filtered_long = long_period && (machine_id.is_some() || job_id.is_some());
    let now = Utc::now();
    let boundary = usage_rollup_boundary(now);
    let historical = window.is_some() && requested_since < now - Duration::days(30);
    let permanent = (long_period && !filtered_long) || historical;
    let eligible = !long_period && !group.enabled() && machine_id.is_none() && job_id.is_none();
    let recent = if eligible {
        usage_window::Window::new(
            if historical {
                boundary.max(requested_since)
            } else {
                requested_since
            },
            until,
            now,
        )
    } else {
        None
    };
    let read = |context, volume| {
        Box::pin(read_usage_rows(
            &state.db,
            &owner_id,
            &period,
            requested_since,
            boundary,
            machine_id.as_deref(),
            job_id.as_deref(),
            by_day,
            context,
            until,
            group,
            historical,
            volume,
        ))
    };
    let tiered = async |volume: Option<usage_window::Window>| {
        use crate::services::billing::usage_rollup::allowance_index;
        if volume.is_some() && !allowance_index::ready(&state.db).await {
            return Ok(None);
        }
        let result = crate::services::admin_usage_service::with_rollup_read(
            &state.db,
            volume.map_or(boundary, |w| w.to),
            |context| async move {
                if volume.is_some() && !context.daily_ready {
                    return Ok(None);
                }
                read(context, volume).await.map(Some)
            },
        )
        .await;
        // The catalog can change between inspection and the hinted command.
        if volume.is_some()
            && matches!(result, Err(AppError::DatabaseError(_)))
            && !allowance_index::ready(&state.db).await
        {
            return Ok(None);
        }
        let (rows, _, validated) = result?;
        // An unvalidated handover cannot replace retained detail.
        Ok::<_, AppError>(if volume.is_none() || validated {
            rows
        } else {
            None
        })
    };
    let detailed = async || {
        if permanent {
            tiered(None).await?.ok_or(AppError::AdminUsageQueryTimeout)
        } else {
            read(
                crate::services::admin_usage_service::RollupReadContext {
                    use_snapshot: false,
                    folded_before: None,
                    daily_ready: false,
                    rollup_normalized: false,
                    fallback: false,
                },
                None,
            )
            .await
        }
    };
    let (mut rows, use_rollups, since) = if let Some(range) = recent {
        if range.large(&state.db, &owner_id).await? {
            match tiered(Some(range)).await? {
                Some(rows) => rows,
                None => detailed().await?,
            }
        } else {
            match detailed().await {
                Err(AppError::AdminUsageQueryTimeout) => tiered(Some(range))
                    .await?
                    .ok_or(AppError::AdminUsageQueryTimeout)?,
                result => result?,
            }
        }
    } else {
        detailed().await?
    };

    resolve_api_key_names(&state.db, &owner_id, &mut rows).await?;
    let totals = BillingUsageTotals {
        funding_pending: rows.iter().any(|row| row.funding_pending),
        quantity: rows.iter().map(|row| row.quantity).sum(),
        requests: rows.iter().map(|row| row.requests).sum(),
        bytes: rows.iter().map(|row| row.bytes).sum(),
        events: rows.iter().map(|row| row.events).sum(),
        estimated_credits_micros: sum_optional(rows.iter().map(|row| row.estimated_credits))?
            .map(Credits::display_micros),
        estimated_credits: sum_optional(rows.iter().map(|row| row.estimated_credits))?,
        wallet_credits_micros: sum_optional(rows.iter().map(|row| row.wallet_credits))?
            .map(Credits::display_micros),
        wallet_credits: sum_optional(rows.iter().map(|row| row.wallet_credits))?,
        grant_credits_micros: sum_optional(rows.iter().map(|row| row.grant_credits))?
            .map(Credits::display_micros),
        grant_credits: sum_optional(rows.iter().map(|row| row.grant_credits))?,
        allowance_credits_micros: sum_optional(rows.iter().map(|row| row.allowance_credits))?
            .map(Credits::display_micros),
        allowance_credits: sum_optional(rows.iter().map(|row| row.allowance_credits))?,
        allowance_quantity: rows.iter().map(|row| row.allowance_quantity).sum(),
    };

    let org_credit_funding_available = if crate::mw::auth::require_first_party_human(auth_user)
        .is_ok()
        && state.billing.billing_enabled()
    {
        use crate::services::billing::transfers;
        if owner_id == actor_id {
            crate::services::feature_flag_service::personal_flag_enabled(
                &state.db,
                &actor_id,
                transfers::FLAG,
            )
            .await
            .unwrap_or(false)
                && crate::services::security_readiness_service::require_serving(
                    &state.db,
                    transfers::READINESS,
                )
                .await
                .is_ok()
        } else if let Ok(role) = transfers::member_role(&state.db, &actor_id, &owner_id).await {
            transfers::check_rollout(&state.db, &actor_id, &owner_id, role)
                .await
                .is_ok()
        } else {
            false
        }
    } else {
        false
    };
    Ok(Json(BillingUsageResponse {
        machine_id,
        job_id,
        owner_id,
        period,
        covers_from: if use_rollups {
            since
        } else if long_period {
            boundary
        } else {
            requested_since
        },
        covers_to: until,
        groups: group.summarize(&rows)?,
        rows,
        totals,
        billing: BillingReadOnlyBlock {
            org_credit_funding_available,
            charging_enabled: state.billing.billing_enabled() && state.billing.lago_configured(),
            lago_configured: state.billing.lago_configured(),
            source: "usage_meter".to_string(),
            rates_are_approximate: true,
        },
    }))
}

#[utoipa::path(get,path="/api/v1/billing/usage/turns",tag="Billing",
    params(("owner_id"=Option<String>,Query),("period"=Option<String>,Query),("from"=Option<String>,Query),("to"=Option<String>,Query)),
    responses((status=200,body=BillingUsageResponse)),security(("bearer_auth"=[])))]
pub async fn get_turn_usage(
    state: State<AppState>,
    auth: AuthUser,
    Query(mut query): Query<UsageQuery>,
) -> AppResult<Json<BillingUsageResponse>> {
    query.group_by = Some("turn".into());
    get_usage(state, auth, Query(query)).await
}

#[allow(clippy::too_many_arguments)]
async fn read_usage_rows(
    db: &mongodb::Database,
    owner_id: &str,
    period: &str,
    requested_since: DateTime<Utc>,
    boundary: DateTime<Utc>,
    machine_id: Option<&str>,
    job_id: Option<&str>,
    by_day: bool,
    context: crate::services::admin_usage_service::RollupReadContext,
    until: Option<DateTime<Utc>>,
    group: usage_groups::Grouping,
    historical: bool,
    volume: Option<usage_window::Window>,
) -> AppResult<(Vec<BillingUsageRow>, bool, DateTime<Utc>)> {
    #[cfg(test)]
    if context.use_snapshot
        && TEST_USAGE_SNAPSHOT_EXPIRED
            .try_with(|expired| *expired)
            .unwrap_or(false)
    {
        let command: mongodb::error::CommandError =
            bson::from_document(doc! {"code": 239}).unwrap();
        return Err(AppError::DatabaseError(
            mongodb::error::ErrorKind::Command(command).into(),
        ));
    }
    let long_period = matches!(period, "90d" | "all");
    let use_rollups = ((long_period && context.daily_ready) || historical)
        && machine_id.is_none()
        && job_id.is_none();
    let since = if use_rollups && !historical {
        utc_midnight_at_or_before(requested_since)
    } else {
        requested_since
    };
    use crate::services::billing::usage_rollup::hour;
    let (summary_from, summary_to) = if historical {
        let start = hour(since);
        (
            start + Duration::hours(i64::from(start < since)),
            hour(until.unwrap_or(boundary).min(boundary)),
        )
    } else {
        (since, boundary)
    };
    let mut match_doc = doc! {
        "billing_owner_id": owner_id,
        "quantity": { "$ne": null },
        "created_at": { "$gte": bson::DateTime::from_chrono(since) },
        "status": { "$in": ["finalized", "dead_letter"] },
    };
    if let Some(end) = until {
        match_doc
            .get_document_mut("created_at")
            .expect("date range")
            .insert("$lt", bson::DateTime::from_chrono(end));
    }
    if use_rollups {
        // Keep the owner and created_at equality/range prefix usable by the
        // existing {billing_owner_id: 1, created_at: -1} index. The residual
        // selects the retained tail and rows still awaiting their fold mark.
        match_doc.insert(
            "$and",
            vec![doc! { "$or": [
                { "created_at": { "$gte": bson::DateTime::from_chrono(summary_to) } },
                { "created_at": { "$lt": bson::DateTime::from_chrono(summary_from) } },
                { "rollup_pending": { "$in": [true, null] } },
            ] }],
        );
    }
    if let Some(id) = machine_id {
        match_doc.insert("machine_usage.node_id", id);
    }
    if let Some(id) = job_id {
        match_doc.insert("machine_usage.job_id", id);
    }
    match_doc.insert(
        "$or",
        vec![
            doc! { "status": "finalized" },
            doc! { "status": "dead_letter", "forwarded": true },
        ],
    );

    let mut pipeline = vec![
        doc! { "$set": {
            "primary": { "$eq": ["$transaction_id", { "$concat": ["$billing_request_id", ":platform"] }] },
            "exact_cost": crate::services::billing::amounts::funding_cost_present(),
            "consumed_grant_micros": { "$sum": { "$map": {
                "input": { "$ifNull": ["$funding.grant_consumptions", []] },
                "as": "allocation", "in": credit_expr("$$allocation.amount"),
            } } },
            "consumed_allowance_quantity": { "$sum": { "$map": {
                "input": { "$ifNull": ["$funding.allowance_consumptions", []] },
                "as": "allocation", "in": "$$allocation.quantity",
            } } },
        } },
        // The rate each historical meter reserved at, in exact Decimal128 pico.
        // Null when the row recorded none.
        doc! { "$set": {
            "reservation_rate_pico": { "$switch": {
                "branches": [
                    { "case": "$exact_cost", "then": null },
                    {
                        "case": { "$ne": [{ "$ifNull": ["$funding.credits_per_unit_pico", null] }, null] },
                        "then": { "$toDecimal": "$funding.credits_per_unit_pico" },
                    },
                    // `credits_per_unit_micros` is serde-defaulted, so 0 without pico is
                    // indistinguishable from a row written before rates were recorded;
                    // unknown is safer than a fabricated free price.
                    {
                        "case": { "$gt": ["$funding.credits_per_unit_micros", 0] },
                        "then": { "$multiply": [{ "$toDecimal": "$funding.credits_per_unit_micros" }, 1_000_000_i64] },
                    },
                ],
                "default": null,
            } },
        } },
        doc! {
            "$group": {
                "_id": {
                    "service_slug": "$service_slug",
                    "service_id": "$service_id",
                    "metric": "$metric",
                    "lago_metric_code": "$lago_metric_code",
                    "operation": "$operation",
                    "layer": "$layer",
                    "lago_acked": "$lago_acked",
                    // Model and agent split the per-service total into the
                    // breakdown the billing page expands into. Both are
                    // optional on the ledger, so absent values group together.
                    "model": "$model",
                    "api_key_id": "$api_key_id",
                    "model_label": {"$cond": [
                        {"$eq": ["$assistant_source","other"]},
                        "$requested_model_label",
                        "$turn_usage.model_label"
                    ]},
                    "conversation_id": "$turn_usage.conversation_id",
                    "turn_id": group.turn_key(),
                    "agent_id": "$turn_usage.agent_id",
                    "run_id": group.run_key(),
                    "org_channel_guest": "$org_channel_guest",
                    "machine_usage": "$machine_usage",
                    // Rows without a wallet were metered for observability
                    // only (service not platform_billable); they carry no
                    // cost and are never pushed to Lago.
                    "billable": { "$ne": [{ "$ifNull": ["$wallet_id", null] }, null] },
                    "day": if by_day {
                        bson::Bson::Document(doc! { "$dateTrunc": {
                            "date": "$created_at", "unit": "day", "timezone": "UTC",
                        } })
                    } else {
                        bson::Bson::Null
                    },
                },
                "quantity": { "$sum": "$quantity" },
                // Final quantity can precede the funding commit. Released legacy
                // meters with no funding snapshot have no further settlement.
                "funding_complete": { "$min": { "$or": [
                    { "$eq": ["$funding.settled", true] },
                    { "$and": [
                        { "$eq": [{ "$ifNull": ["$funding", null] }, null] },
                        { "$eq": ["$released", true] },
                    ] },
                ] } },
                // Keep exact settlements separate from historical estimates.
                // Reductions happen in MongoDB, never by loading individual meters.
                "exact_rows": { "$sum": { "$cond": ["$exact_cost", 1, 0] } },
                "total_charge": { "$sum": credit_expr("$funding.total_charge") },
                "wallet_funded": { "$sum": credit_expr("$funding.wallet_funded") },
                "grant_funded": { "$sum": credit_expr("$funding.grant_funded") },
                "allowance_funded": { "$sum": credit_expr("$funding.allowance_funded") },
                "allowance_quantity": { "$sum": { "$ifNull": [
                    "$funding.allowance_funded_quantity", "$consumed_allowance_quantity",
                ] } },
                "legacy_quantity": { "$sum": { "$cond": ["$exact_cost", 0, "$quantity"] } },
                "legacy_rows": { "$sum": { "$cond": ["$exact_cost", 0, 1] } },
                "legacy_grant_only_rows": { "$sum": { "$cond": [
                    { "$and": [
                        { "$not": ["$exact_cost"] },
                        { "$eq": ["$funding.settled", true] },
                        // Numeric equality: a legacy Int64 whole-credit zero and
                        // a Decimal128 zero both match.
                        { "$eq": ["$funding.wallet_charge_credits", 0] },
                        { "$eq": ["$consumed_allowance_quantity", 0] },
                    ] }, 1, 0,
                ] } },
                "legacy_reservation_rows": { "$sum": { "$cond": [
                    { "$eq": [{ "$ifNull": ["$reservation_rate_pico", null] }, null] }, 0, 1,
                ] } },
                "legacy_reservation_gross": { "$sum": reservation_cost("$quantity") },
                // Exact cost is linear in quantity, so settlement's allowance
                // share cost(q) - cost(q - a) is exactly rate x a.
                "legacy_reservation_allowance": { "$sum": reservation_cost("$consumed_allowance_quantity") },
                "legacy_grant_micros": { "$sum": { "$cond": ["$exact_cost", 0, "$consumed_grant_micros"] } },
                "legacy_allowance_quantity": { "$sum": { "$cond": ["$exact_cost", 0, "$consumed_allowance_quantity"] } },
                "model_calls": {"$sum":{"$cond":[{"$and":["$primary",{"$eq":["$assistant_source","model"]}]},1,0]}},
                "tool_calls": {"$sum":{"$cond":[{"$and":["$primary",{"$eq":["$assistant_source","tool"]}]},1,0]}},
                "model_input": usage_groups::model_tokens("prompt_tokens"),
                "model_cached": usage_groups::model_tokens("cached_tokens"),
                "model_output": usage_groups::model_tokens("completion_tokens"),
                "events": { "$sum": 1 },
                // Token-class observability sums; absent on non-LLM rows
                // and rows written before breakdown capture shipped.
                "prompt_tokens": { "$sum": { "$ifNull": ["$token_breakdown.prompt_tokens", 0] } },
                "completion_tokens": { "$sum": { "$ifNull": ["$token_breakdown.completion_tokens", 0] } },
                "cached_tokens": { "$sum": { "$ifNull": ["$token_breakdown.cached_tokens", 0] } },
                "cache_creation_tokens": { "$sum": { "$ifNull": ["$token_breakdown.cache_creation_tokens", 0] } },
            }
        },
        doc! { "$sort": { "_id.service_slug": 1, "_id.layer": 1, "_id.metric": 1, "_id.day": 1 } },
    ];
    if group.trigger {
        pipeline.push(doc! {"$lookup":{
            "from":crate::models::trigger_run::COLLECTION_NAME, "localField":"_id.run_id",
            "foreignField":"_id", "pipeline":[{"$match":{"user_id":owner_id}},{"$project":{"trigger_id":1}}],"as":"run"
        }});
        pipeline.push(doc! {"$set":{"_id.trigger_id":{"$first":"$run.trigger_id"}}});
    }
    if group.enabled() || until.is_some() {
        pipeline.push(doc! {"$limit": usage_groups::ROW_LIMIT + 1});
    }
    // Both aggregates must use one atClusterTime when a fold is active.
    let mut snapshot = if context.use_snapshot {
        Some(db.client().start_session().snapshot(true).await?)
    } else {
        None
    };
    if historical {
        let edge_hours: std::collections::BTreeSet<_> = [Some(since), until]
            .into_iter()
            .flatten()
            .filter(|time| *time < boundary && *time != hour(*time))
            .map(hour)
            .collect();
        for edge in edge_hours {
            usage_groups::verify_raw_hour(db, owner_id, edge, snapshot.as_mut()).await?;
        }
    }
    #[cfg(test)]
    if volume.is_none() && TEST_USAGE_TIMEOUT.try_with(|v| *v).unwrap_or(false) {
        return Err(AppError::AdminUsageQueryTimeout);
    }
    let mut documents = if let Some(range) = volume {
        let mut raw = range.raw(&match_doc, since, until);
        raw.extend_from_slice(&pipeline);
        usage_documents_hinted(
            db,
            USAGE_METER,
            raw,
            snapshot.as_mut(),
            Some(crate::services::billing::usage_rollup::PENDING_INDEX),
        )
        .await?
    } else {
        pipeline.insert(0, doc! { "$match": match_doc.clone() });
        usage_documents(
            db,
            USAGE_METER,
            std::mem::take(&mut pipeline),
            snapshot.as_mut(),
        )
        .await?
    };
    #[cfg(test)]
    if let Ok(Some((read, resume))) =
        TEST_USAGE_READ_PAUSE.try_with(|pause| pause.borrow_mut().take())
    {
        read.notify_one();
        resume.notified().await;
    }
    let mut summarized = Vec::new();
    if let Some(range) = volume {
        let mut summaries = rollup_documents(
            db,
            USAGE_METER,
            range.accounting(owner_id),
            by_day,
            context.rollup_normalized,
            true,
            snapshot.as_mut(),
        )
        .await?;
        usage_window::retain_legacy_pricing(
            db,
            &mut documents,
            &mut summaries,
            match_doc,
            pipeline,
            snapshot.as_mut(),
        )
        .await?;
        summarized = rollup_rows(db, summaries, true).await?;
    }
    if (group.enabled() || until.is_some()) && documents.len() > usage_groups::ROW_LIMIT as usize {
        return Err(AppError::ValidationError(
            "Too many usage rows. Choose a narrower window".into(),
        ));
    }
    let mut rows = Vec::new();
    for doc in documents {
        let Some(id_doc) = doc.get_document("_id").ok() else {
            continue;
        };
        let metric = id_doc
            .get_str("metric")
            .ok()
            .and_then(parse_metric)
            .unwrap_or_default();
        let quantity = doc_i64(&doc, "quantity").unwrap_or(0);
        let lago_metric_code = id_doc.get_str("lago_metric_code").unwrap_or("").to_string();
        let billable = id_doc.get_bool("billable").unwrap_or(false);
        let model = id_doc.get_str("model").ok().map(ToString::to_string);
        let pricing = legacy_pricing(
            &doc,
            billable,
            crate::services::billing::reservation::find_rate(
                db,
                &lago_metric_code,
                model.as_deref(),
            ),
        )
        .await?;
        let costs = usage_costs(&doc, billable, pricing)?;
        let label = id_doc.get_str("model_label").ok().map(str::to_owned);
        rows.push(BillingUsageRow {
            conversation_id: id_doc.get_str("conversation_id").ok().map(str::to_owned),
            turn_id: id_doc.get_str("turn_id").ok().map(str::to_owned),
            agent_id: id_doc.get_str("agent_id").ok().map(str::to_owned),
            trigger_id: id_doc.get_str("trigger_id").ok().map(str::to_owned),
            model_calls: doc_i64(&doc, "model_calls").unwrap_or(0),
            tool_calls: doc_i64(&doc, "tool_calls").unwrap_or(0),
            model_tokens: Some(crate::models::service_billing::TokenBreakdown {
                prompt_tokens: doc_i64(&doc, "model_input").unwrap_or(0),
                cached_tokens: doc_i64(&doc, "model_cached").unwrap_or(0),
                completion_tokens: doc_i64(&doc, "model_output").unwrap_or(0),
                cache_creation_tokens: 0,
            }),
            model_label: label.clone(),
            org_channel_guest: id_doc
                .get_document("org_channel_guest")
                .ok()
                .map(|d| bson::from_document(d.clone()))
                .transpose()
                .map_err(|_| AppError::Internal("Invalid guest usage attribution".into()))?,
            machine_usage: id_doc
                .get("machine_usage")
                .filter(|value| !matches!(value, bson::Bson::Null))
                .map(|value| bson::from_bson(value.clone()))
                .transpose()
                .map_err(|_| AppError::Internal("Invalid Machine usage attribution".into()))?,
            operation: id_doc.get_str("operation").ok().map(ToString::to_string),
            service_slug: id_doc.get_str("service_slug").ok().map(ToString::to_string),
            service_id: id_doc.get_str("service_id").ok().map(ToString::to_string),
            metric,
            lago_metric_code,
            layer: id_doc.get_str("layer").unwrap_or("platform").to_string(),
            model: label,
            api_key_id: id_doc.get_str("api_key_id").ok().map(ToString::to_string),
            api_key_name: None,
            quantity,
            requests: if metric == BillingMetric::Requests {
                quantity
            } else {
                0
            },
            bytes: if metric == BillingMetric::Bytes {
                quantity
            } else {
                0
            },
            events: doc_i64(&doc, "events").unwrap_or(0),
            lago_acked: id_doc.get_bool("lago_acked").unwrap_or(false),
            detail_retained: true,
            summarized_for_volume: false,
            billable,
            funding_pending: billable && !doc.get_bool("funding_complete").unwrap_or(false),
            estimated_credits_micros: costs.total.map(Credits::display_micros),
            estimated_credits: costs.total,
            wallet_credits_micros: costs.wallet.map(Credits::display_micros),
            wallet_credits: costs.wallet,
            grant_credits_micros: costs.grant.map(Credits::display_micros),
            grant_credits: costs.grant,
            allowance_credits_micros: costs.allowance.map(Credits::display_micros),
            allowance_credits: costs.allowance,
            allowance_quantity: if billable {
                doc_i64(&doc, "allowance_quantity").unwrap_or(0)
            } else {
                0
            },
            token_breakdown: usage_row_breakdown(&doc),
            day: id_doc.get_datetime("day").ok().map(|day| day.to_chrono()),
        });
    }
    rows.append(&mut summarized);
    if use_rollups && summary_from < summary_to {
        let (collection, bucket) = if historical {
            (crate::models::usage_rollup_hourly::COLLECTION_NAME, "hour")
        } else {
            (crate::models::usage_rollup_daily::COLLECTION_NAME, "day")
        };
        let stages = vec![doc! { "$match": { "owner": owner_id, bucket: {
            "$gte": bson::DateTime::from_chrono(summary_from), "$lt": bson::DateTime::from_chrono(summary_to)
        } } }];
        let docs = rollup_documents(
            db,
            collection,
            stages,
            by_day,
            context.rollup_normalized,
            false,
            snapshot.as_mut(),
        )
        .await?;
        rows.extend(rollup_rows(db, docs, false).await?);
    }
    Ok((rows, use_rollups, since))
}

#[derive(Serialize, ToSchema)]
pub struct BillingAddressResponse {
    pub line1: Option<String>,
    pub line2: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub postal_code: Option<String>,
    pub country: String,
}
impl From<crate::models::billing_profile::BillingAddress> for BillingAddressResponse {
    fn from(a: crate::models::billing_profile::BillingAddress) -> Self {
        Self {
            line1: a.line1,
            line2: a.line2,
            city: a.city,
            state: a.state,
            postal_code: a.postal_code,
            country: a.country,
        }
    }
}
#[derive(Serialize, ToSchema)]
pub struct BillingProfileResponse {
    pub owner_id: String,
    pub version: i64,
    pub customer_type: crate::models::billing_profile::BillingCustomerType,
    pub legal_name: Option<String>,
    pub registration_number: Option<String>,
    pub tax_id: Option<String>,
    pub address: Option<BillingAddressResponse>,
    pub updated_at: Option<DateTime<Utc>>,
    pub source: String,
    pub lago_sync_status: crate::models::billing_profile::BillingProfileSyncStatus,
    pub lago_synced_version: i64,
    pub lago_synced_at: Option<DateTime<Utc>>,
}
impl BillingProfileResponse {
    fn project(
        owner_id: String,
        p: Option<crate::models::billing_profile::BillingProfile>,
    ) -> Self {
        if let Some(p) = p {
            Self {
                owner_id,
                version: p.version,
                customer_type: p.customer_type,
                legal_name: p.legal_name,
                registration_number: p.registration_number,
                tax_id: p.tax_id,
                address: p.address.map(Into::into),
                updated_at: Some(p.updated_at),
                source: p.source,
                lago_sync_status: p.lago_sync_status,
                lago_synced_version: p.lago_synced_version,
                lago_synced_at: p.lago_synced_at,
            }
        } else {
            Self {
                owner_id,
                version: 0,
                customer_type: Default::default(),
                legal_name: None,
                registration_number: None,
                tax_id: None,
                address: None,
                updated_at: None,
                source: "user_profile".into(),
                lago_sync_status:
                    crate::models::billing_profile::BillingProfileSyncStatus::NotProvisioned,
                lago_synced_version: 0,
                lago_synced_at: None,
            }
        }
    }
}
#[utoipa::path(get, path="/api/v1/billing/profile", tag="Billing", params(("owner_id"=Option<String>, Query)), responses((status=200,body=BillingProfileResponse)), security(("bearer_auth"=[])))]
pub async fn get_profile(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ProvisionWalletRequest>,
) -> AppResult<Json<BillingProfileResponse>> {
    let actor = auth.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor, query.owner_id.as_deref())
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &actor).await?;
    let p = crate::services::billing::profile::get(&state.db, &owner.owner_id).await?;
    Ok(Json(BillingProfileResponse::project(owner.owner_id, p)))
}
#[utoipa::path(put, path="/api/v1/billing/profile", tag="Billing", params(("owner_id"=Option<String>, Query)), request_body=crate::services::billing::profile::ProfileUpdate, responses((status=200,body=BillingProfileResponse)), security(("bearer_auth"=[])))]
pub async fn put_profile(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ProvisionWalletRequest>,
    Json(body): Json<crate::services::billing::profile::ProfileUpdate>,
) -> AppResult<Json<BillingProfileResponse>> {
    let actor = auth.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor, query.owner_id.as_deref())
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &actor).await?;
    crate::services::billing::profile::save_with_country(
        &state.db,
        &owner.owner_id,
        body,
        &crate::services::audit_service::AuditActor::from_auth_user(&auth),
        state.audit_chain_hmac_key.as_slice(),
        state.config.billing_country_tax.enabled,
    )
    .await?;
    let p = state.billing.sync_profile(&owner.owner_id).await?;
    Ok(Json(BillingProfileResponse::project(owner.owner_id, p)))
}
#[utoipa::path(post, path="/api/v1/billing/profile/sync", tag="Billing", params(("owner_id"=Option<String>, Query)), responses((status=200,body=BillingProfileResponse)), security(("bearer_auth"=[])))]
pub async fn sync_profile(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ProvisionWalletRequest>,
) -> AppResult<Json<BillingProfileResponse>> {
    let actor = auth.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor, query.owner_id.as_deref())
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &actor).await?;
    let p = state.billing.sync_profile(&owner.owner_id).await?;
    if state.billing.get_wallet(&owner.owner_id).await?.is_some() {
        crate::services::audit_service::log_actor_event(state.db.clone(),&crate::services::audit_service::AuditActor::from_auth_user(&auth),"billing_profile_sync_requested",Some(serde_json::json!({"owner_id":owner.owner_id,"version":p.as_ref().map_or(0,|p|p.version)}))).await?;
    }
    Ok(Json(BillingProfileResponse::project(owner.owner_id, p)))
}

/// Reject wallet surfaces for owners outside the staged billing rollout.
pub(crate) async fn ensure_billing_rollout(
    state: &AppState,
    owner_id: &str,
    actor_id: &str,
) -> AppResult<()> {
    if crate::services::feature_flag_service::billing_rollout_enabled(&state.db, owner_id, actor_id)
        .await?
    {
        return Ok(());
    }
    Err(AppError::Forbidden(
        "Billing is not enabled for this account".to_string(),
    ))
}

#[utoipa::path(
    get,
    path = "/api/v1/billing/wallet",
    tag = "Billing",
    params(("owner_id" = Option<String>, Query, description = "Organization wallet; requires org admin and never auto-provisions")),
    responses(
        (status = 200, description = "Billing wallet, or null for an unprovisioned organization wallet", body = Option<BillingWalletResponse>)
    ),
    security(("bearer_auth" = []))
)]
pub async fn get_wallet(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<ProvisionWalletRequest>,
) -> AppResult<Json<Option<BillingWalletResponse>>> {
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&auth_user.user_id.to_string(), query.owner_id.as_deref())
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &auth_user.user_id.to_string()).await?;
    if let Some(wallet) = state.billing.get_wallet(&owner.owner_id).await? {
        return Ok(Json(Some(BillingWalletResponse::from_wallet(
            wallet,
            false,
            &state.billing,
        )?)));
    }
    // Explicit owner views are read-only, even when an organization-owned
    // key resolves its own owner as Direct/Personal in the shared ACL.
    // Only the historical omitted-owner GET retains auto-provisioning.
    if query.owner_id.is_some() {
        return Ok(Json(None));
    }
    let provisioned = state.billing.ensure_wallet(&owner.owner_id).await?;

    Ok(Json(Some(BillingWalletResponse::from_wallet(
        provisioned.wallet,
        provisioned.created,
        &state.billing,
    )?)))
}

/// Native billing views must not provision a wallet as a read side effect.
#[utoipa::path(
    get,
    path = "/api/v1/billing/wallet/readiness",
    tag = "Billing",
    responses(
        (status = 200, description = "Read-only personal wallet readiness; private, no-store", body = WalletReadinessResponse),
        (status = 400, description = "owner_id is unsupported"),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "First-party person required")
    ),
    security(("bearer_auth" = []))
)]
pub async fn wallet_readiness(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<ProvisionWalletRequest>,
) -> AppResult<impl axum::response::IntoResponse> {
    super::login_client_context::require_first_party_human(&auth_user)?;
    if auth_user.mfa_enabled.is_none() {
        return Err(AppError::Forbidden(
            "A first-party person account is required".into(),
        ));
    }
    if query.owner_id.is_some() {
        return Err(AppError::ValidationError(
            "owner_id is unsupported for personal readiness".into(),
        ));
    }
    let observation = crate::services::billing::wallet_setup::readiness(
        &state.db,
        &state.billing,
        &auth_user.user_id.to_string(),
    )
    .await?;
    let wallet = observation
        .wallet
        .map(|wallet| BillingWalletResponse::from_wallet(wallet, false, &state.billing))
        .transpose()?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "private, no-store")],
        Json(WalletReadinessResponse {
            status: observation.status,
            reason: observation.reason,
            retryable: observation.retry_after_seconds.is_some(),
            retry_after_seconds: observation.retry_after_seconds,
            wallet,
        }),
    ))
}

/// Native billing views must not provision a wallet as a read side effect.
#[utoipa::path(
    get,
    path = "/api/v1/billing/wallet/view",
    tag = "Billing",
    responses(
        (status = 200, description = "Stored personal balances, or null if absent; first-party people only; never provisions", body = Option<WalletViewResponse>),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Credential or billing rollout does not permit wallet access")
    ),
    security(("bearer_auth" = []))
)]
pub async fn view_wallet(
    State(state): State<AppState>,
    auth_user: AuthUser,
) -> AppResult<Json<Option<WalletViewResponse>>> {
    super::login_client_context::require_first_party_human(&auth_user)?;
    if auth_user.mfa_enabled.is_none() {
        return Err(AppError::Forbidden(
            "A first-party person account is required".into(),
        ));
    }
    let actor_id = auth_user.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor_id, None)
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &actor_id).await?;
    let wallet = state.billing.get_wallet(&owner.owner_id).await?;
    Ok(Json(
        wallet.map(WalletViewResponse::from_wallet).transpose()?,
    ))
}

#[utoipa::path(
    post,
    path = "/api/v1/billing/wallet",
    tag = "Billing",
    request_body = ProvisionWalletRequest,
    responses(
        (status = 200, description = "Provisioned billing wallet", body = BillingWalletResponse)
    ),
    security(("bearer_auth" = []))
)]
pub async fn provision_wallet(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<ProvisionWalletRequest>,
) -> AppResult<Json<BillingWalletResponse>> {
    let actor_id = auth_user.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor_id, body.owner_id.as_deref())
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &actor_id).await?;
    let provisioned = state.billing.ensure_wallet(&owner.owner_id).await?;
    if !provisioned.created {
        // Explicit payer setup can repair a concurrent pre-insert profile save;
        // warm charged admission keeps returning before all profile work.
        let _ = state.billing.sync_profile(&owner.owner_id).await;
    }
    let wallet = if matches!(
        owner.pays,
        crate::services::billing::owner_resolver::PaysFrom::OrgWallet { .. }
    ) {
        state
            .billing
            .ensure_org_wallet_subscription(&provisioned.wallet)
            .await?
    } else {
        provisioned.wallet
    };

    Ok(Json(BillingWalletResponse::from_wallet(
        wallet,
        provisioned.created,
        &state.billing,
    )?))
}

#[utoipa::path(
    post,
    path = "/api/v1/billing/topup",
    tag = "Billing",
    request_body = TopUpRequest,
    responses(
        (status = 200, description = "Hosted top-up checkout session", body = TopUpResponse)
    ),
    security(("bearer_auth" = []))
)]
pub async fn create_topup(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<TopUpRequest>,
) -> AppResult<Json<TopUpResponse>> {
    let actor_id = auth_user.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor_id, body.owner_id.as_deref())
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &actor_id).await?;
    let checkout = state
        .billing
        .create_topup_checkout_for_actor(
            &owner.owner_id,
            body.amount_credits,
            &body.idempotency_key,
            &actor_id,
        )
        .await?;
    let checkout_url = checkout.session.payment_url.clone().ok_or_else(|| {
        AppError::BillingProviderUnavailable(
            "Billing top-up session does not have a hosted checkout URL".to_string(),
        )
    })?;

    Ok(Json(TopUpResponse {
        owner_id: checkout.session.owner_id,
        amount_credits: checkout.session.amount_credits,
        idempotency_key: checkout.session.idempotency_key,
        checkout_url,
        payment_provider: checkout.session.payment_provider,
        stripe_funded: checkout.session.stripe_purchase.is_some(),
        lago_wallet_transaction_id: checkout.session.lago_wallet_transaction_id,
        lago_invoice_id: checkout.session.lago_invoice_id,
        status: checkout.session.status,
        reused: checkout.reused,
    }))
}

#[utoipa::path(
    get,
    path = "/api/v1/billing/topups",
    tag = "Billing",
    params(("owner_id" = Option<String>, Query, description = "Organization owner; requires org admin")),
    responses(
        (status = 200, description = "Top-up history", body = TopUpHistoryResponse)
    ),
    security(("bearer_auth" = []))
)]
pub async fn list_topups(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<TopUpHistoryQuery>,
) -> AppResult<Json<TopUpHistoryResponse>> {
    let actor_id = auth_user.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor_id, query.owner_id.as_deref())
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &actor_id).await?;

    let page = query.page.unwrap_or(1).max(1);
    let per_page = query.per_page.unwrap_or(10).clamp(1, 50);
    let mut filter = doc! { "owner_id": &owner.owner_id };
    if let Some(period) = query.period.as_deref().filter(|period| *period != "all") {
        filter.insert(
            "created_at",
            doc! { "$gte": bson::DateTime::from_chrono(period_start(period)) },
        );
    }
    let collection = state
        .db
        .collection::<crate::models::billing_topup_session::BillingTopUpSession>(
            crate::models::billing_topup_session::COLLECTION_NAME,
        );
    let total = collection.count_documents(filter.clone()).await?;
    let sessions: Vec<crate::models::billing_topup_session::BillingTopUpSession> = collection
        .find(filter)
        .sort(doc! { "created_at": -1 })
        .skip(u64::from((page - 1) * per_page))
        .limit(i64::from(per_page))
        .await?
        .try_collect()
        .await?;

    // One Lago call resolves payment outcomes for every session: the
    // local store only tracks checkout creation, while paid/voided live
    // on the credit invoice. Lago being unreachable degrades to local
    // statuses rather than failing the page.
    let invoices = match state.billing.lago_client() {
        Some(lago)
            if sessions
                .iter()
                .any(|session| session.stripe_purchase.is_none()) =>
        {
            lago.credit_invoices(&owner.owner_id)
                .await
                .unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let invoices_by_id: std::collections::HashMap<
        &str,
        &crate::services::billing::lago_client::InvoiceSummary,
    > = invoices
        .iter()
        .map(|invoice| (invoice.lago_id.as_str(), invoice))
        .collect();

    // Sessions written before the invoice id was captured at creation
    // (invoice attachment is asynchronous) carry no invoice link. Lago's
    // wallet transactions do, so backfill the mapping with one call per
    // distinct wallet on this page.
    let mut txn_invoices: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    if let Some(lago) = state.billing.lago_client() {
        let wallets_needing_backfill: std::collections::BTreeSet<&str> = sessions
            .iter()
            .filter(|session| {
                session.stripe_purchase.is_none()
                    && session.lago_invoice_id.is_none()
                    && session.lago_wallet_transaction_id.is_some()
            })
            .map(|session| session.lago_wallet_id.as_str())
            .collect();
        for wallet_id in wallets_needing_backfill {
            if let Ok(pairs) = lago.wallet_transaction_invoices(wallet_id).await {
                txn_invoices.extend(pairs);
            }
        }
    }

    let checkout_expiry_cutoff = Utc::now() - Duration::hours(24);
    let topups = sessions
        .into_iter()
        .map(|session| {
            let lago_invoice_id = session.lago_invoice_id.clone().or_else(|| {
                session
                    .lago_wallet_transaction_id
                    .as_deref()
                    .and_then(|txn| txn_invoices.get(txn).cloned())
            });
            let invoice = lago_invoice_id
                .as_deref()
                .and_then(|id| invoices_by_id.get(id).copied());
            let status = if let Some(purchase) = &session.stripe_purchase {
                match () {
                    _ if purchase.reversal_review_required => "reversal_review",
                    _ if purchase.reversals.iter().any(|event| event.decision.as_ref().is_some_and(|d|
                        d.state == crate::models::billing_topup_session::StripeReversalState::Applied)) => "payment_reversed",
                    _ if purchase.credits_available_at.is_some() => "credits_available",
                    _ if session.paid_at.is_some() => "paid_credits_pending",
                    _ if purchase.expired => "expired",
                    _ if purchase.async_failed => "failed",
                    _ => "pending",
                }
            } else {
                match invoice {
                    Some(invoice) if invoice.status == "voided" => "voided",
                    Some(invoice) if invoice.payment_status == "succeeded" => "paid",
                    Some(invoice) if invoice.payment_status == "failed" => "failed",
                    _ if matches!(
                        session.status,
                        crate::models::billing_topup_session::BillingTopUpStatus::Failed
                    ) =>
                    {
                        "failed"
                    }
                    // Stripe checkout sessions expire after 24 hours and Lago
                    // returns the same cached session per transaction, so an
                    // old pending checkout can no longer be completed.
                    _ if session.created_at < checkout_expiry_cutoff => "expired",
                    _ => "pending",
                }
            };
            TopUpHistoryEntry {
                id: session.id,
                created_at: session.created_at,
                amount_credits: session.amount_credits,
                status: status.to_string(),
                invoice_number: invoice.map(|invoice| invoice.number.clone()),
                lago_invoice_id,
                checkout_url: (status == "pending"
                    && session
                        .stripe_purchase
                        .as_ref()
                        .is_none_or(|p| p.checkout_expires_at > Utc::now()))
                .then_some(session.payment_url)
                .flatten(),
                receipt_available: status == "paid",
                stripe: session
                    .stripe_purchase
                    .map(|purchase| StripePurchaseHistory {
                        currency: purchase.currency,
                        subtotal_minor: purchase.subtotal_minor,
                    refunded_minor: purchase.refunded_minor,
                    reversals: purchase.reversals.into_iter().map(|event| {
                        let resolution_status = event.decision.as_ref().map(|d| d.state);
                        StripePurchaseReversalHistory {
                            kind: if event.provider_id.starts_with("re_") {"refund"} else {"dispute"}.into(),
                            amount_minor: event.amount_minor,
                            returned_credits: event.decision.filter(|d| d.state == crate::models::billing_topup_session::StripeReversalState::Applied)
                                .map(|d| d.credits).unwrap_or_default(),
                            provider_status: event.status,
                            resolution_status,
                        }
                    }).collect(),
                        total_minor: purchase.total_minor,
                        document_available: purchase.stripe_invoice_id.is_some()
                            && session.paid_at.is_some(),
                    }),
                paid_at: session.paid_at,
                credits_expire_at: session.credits_expire_at,
                expired_credits_micros: session.expired_credits.display_micros(),
                expired_credits: session.expired_credits,
                transferred_out_credits: session.transferred_out_credits,
                credits_expired_at: session.credits_expired_at,
            }
        })
        .collect();

    Ok(Json(TopUpHistoryResponse {
        owner_id: owner.owner_id,
        topups,
        page,
        per_page,
        total,
    }))
}

#[derive(Debug, Default, Deserialize)]
pub struct BillQuery {
    pub owner_id: Option<String>,
    pub page: Option<u32>,
    pub per_page: Option<u32>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BillTaxResponse {
    pub code: String,
    pub name: String,
    pub rate_percent: Credits,
    pub amount: Credits,
}
impl From<crate::services::billing::bill::BillTax> for BillTaxResponse {
    fn from(tax: crate::services::billing::bill::BillTax) -> Self {
        Self {
            code: tax.code,
            name: tax.name,
            rate_percent: tax.rate_percent,
            amount: tax.amount,
        }
    }
}
#[derive(Debug, Serialize, ToSchema)]
pub struct BillChargeResponse {
    pub metric_code: String,
    pub name: String,
    pub units: String,
    pub amount: Credits,
}
#[derive(Debug, Serialize, ToSchema)]
pub struct CurrentBillResponse {
    pub owner_id: String,
    pub currency: String,
    pub from: String,
    pub to: String,
    pub charges: Vec<BillChargeResponse>,
    pub subtotal: Credits,
    pub taxes: Vec<BillTaxResponse>,
    pub tax_breakdown_available: bool,
    pub tax_total: Credits,
    pub rounding: Credits,
    pub total: Credits,
}
#[derive(Debug, Serialize, ToSchema)]
pub struct SgdInvoiceEquivalentResponse {
    pub currency: String,
    pub fx_rate_id: String,
    pub fx_rate: String,
    pub fx_effective_date: String,
    pub fx_source: String,
    pub rounding_mode: String,
    pub subtotal_cents: String,
    pub tax_cents: String,
    pub rounding_adjustment_cents: String,
    pub total_cents: String,
    pub prepaid_credits_applied_cents: String,
    pub amount_due_cents: String,
}
impl From<crate::models::billing_fx::SgdInvoiceEquivalent> for SgdInvoiceEquivalentResponse {
    fn from(s: crate::models::billing_fx::SgdInvoiceEquivalent) -> Self {
        Self {
            currency: s.currency,
            fx_rate_id: s.fx_rate_id,
            fx_rate: s.fx_rate,
            fx_effective_date: s.fx_effective_date,
            fx_source: s.fx_source,
            rounding_mode: s.rounding_mode,
            subtotal_cents: s.subtotal_cents.to_string(),
            tax_cents: s.tax_cents.to_string(),
            rounding_adjustment_cents: s.rounding_adjustment_cents.to_string(),
            total_cents: s.total_cents.to_string(),
            prepaid_credits_applied_cents: s.prepaid_credits_applied_cents.to_string(),
            amount_due_cents: s.amount_due_cents.to_string(),
        }
    }
}
#[derive(Debug, Serialize, ToSchema)]
pub struct UsageInvoiceResponse {
    pub sgd_equivalent: Option<SgdInvoiceEquivalentResponse>,
    pub id: String,
    pub number: String,
    pub issuing_date: String,
    pub currency: String,
    pub payment_status: String,
    pub subtotal: Credits,
    pub taxes: Vec<BillTaxResponse>,
    pub tax_total: Credits,
    pub total: Credits,
    pub prepaid_credits_applied: Credits,
    pub amount_due: Credits,
}
#[derive(Debug, Serialize, ToSchema)]
pub struct UsageInvoicesResponse {
    pub owner_id: String,
    pub page: u32,
    pub per_page: u32,
    pub total: u64,
    pub invoices: Vec<UsageInvoiceResponse>,
}

#[utoipa::path(get, path = "/api/v1/billing/bill", tag = "Billing",
    params(("owner_id" = Option<String>, Query, description = "Personal or authorized organization owner")),
    responses((status = 200, body = CurrentBillResponse)), security(("bearer_auth" = [])))]
pub async fn get_bill(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<BillQuery>,
) -> AppResult<Json<CurrentBillResponse>> {
    let actor = auth.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor, query.owner_id.as_deref())
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &actor).await?;
    let wallet = state
        .billing
        .get_wallet(&owner.owner_id)
        .await?
        .ok_or_else(|| AppError::BillingNotConfigured("Billing wallet is not configured".into()))?;
    let lago = state
        .billing
        .lago_client()
        .ok_or_else(|| AppError::BillingNotConfigured("Lago client is not configured".into()))?;
    let bill = crate::services::billing::bill::current_with_country(
        &state.db,
        lago.as_ref(),
        &wallet,
        state.config.billing_rate_cache_ttl_secs,
        state.config.billing_country_tax.enabled,
    )
    .await?;
    Ok(Json(CurrentBillResponse {
        owner_id: owner.owner_id,
        currency: bill.currency,
        from: bill.from,
        to: bill.to,
        charges: bill
            .charges
            .into_iter()
            .map(|c| BillChargeResponse {
                metric_code: c.metric_code,
                name: c.name,
                units: c.units,
                amount: c.amount,
            })
            .collect(),
        subtotal: bill.subtotal,
        taxes: bill.taxes.into_iter().map(Into::into).collect(),
        tax_breakdown_available: bill.tax_breakdown_available,
        tax_total: bill.tax_total,
        rounding: bill.rounding,
        total: bill.total,
    }))
}

#[utoipa::path(get, path = "/api/v1/billing/invoices", tag = "Billing",
    params(("owner_id" = Option<String>, Query), ("page" = Option<u32>, Query), ("per_page" = Option<u32>, Query)),
    responses((status = 200, body = UsageInvoicesResponse)), security(("bearer_auth" = [])))]
pub async fn list_invoices(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<BillQuery>,
) -> AppResult<Json<UsageInvoicesResponse>> {
    let actor = auth.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor, query.owner_id.as_deref())
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &actor).await?;
    let page = query.page.unwrap_or(1);
    let per_page = query.per_page.unwrap_or(10);
    if page == 0 || !(1..=100).contains(&per_page) {
        return Err(AppError::BadRequest("Invalid invoice pagination".into()));
    }
    let wallet = state
        .billing
        .get_wallet(&owner.owner_id)
        .await?
        .ok_or_else(|| AppError::BillingNotConfigured("Billing wallet is not configured".into()))?;
    let lago = state
        .billing
        .lago_client()
        .ok_or_else(|| AppError::BillingNotConfigured("Lago client is not configured".into()))?;
    let result =
        crate::services::billing::bill::past(lago.as_ref(), &wallet, page, per_page).await?;
    let mut summaries = std::collections::HashMap::new();
    for invoice in &result.invoices {
        match crate::services::billing::invoice_fx::snapshot(
            &state.db,
            &owner.owner_id,
            invoice,
            &state.config,
        )
        .await
        {
            Ok(Some(snapshot)) => {
                summaries.insert(invoice.id.clone(), snapshot.current.sgd);
            }
            Ok(None) => {}
            Err(AppError::BillingProviderUnavailable(_) | AppError::ValidationError(_)) => {
                tracing::warn!(invoice_id=%invoice.id,"Invoice SGD summary unavailable; retaining original amounts");
            }
            Err(error) => return Err(error),
        }
    }
    Ok(Json(UsageInvoicesResponse {
        owner_id: owner.owner_id,
        page,
        per_page,
        total: result.total,
        invoices: result
            .invoices
            .into_iter()
            .map(|i| UsageInvoiceResponse {
                sgd_equivalent: summaries.remove(&i.id).map(Into::into),
                id: i.id,
                number: i.number,
                issuing_date: i.issuing_date,
                currency: i.currency,
                payment_status: i.payment_status,
                subtotal: i.subtotal,
                taxes: i.taxes.into_iter().map(Into::into).collect(),
                tax_total: i.tax_total,
                total: i.total,
                prepaid_credits_applied: i.prepaid_credits_applied,
                amount_due: i.amount_due,
            })
            .collect(),
    }))
}

#[utoipa::path(
    get,
    path = "/api/v1/billing/invoices/{invoice_id}/download",
    tag = "Billing",
    params(
        ("invoice_id" = String, Path, description = "Lago invoice id"),
        ("owner_id" = Option<String>, Query, description = "Personal or authorized organization owner")
    ),
    responses(
        (status = 200, description = "Signed receipt download URL", body = InvoiceDownloadResponse)
    ),
    security(("bearer_auth" = []))
)]
pub async fn download_invoice(
    State(state): State<AppState>,
    auth_user: AuthUser,
    axum::extract::Path(invoice_id): axum::extract::Path<String>,
    Query(query): Query<BillQuery>,
) -> AppResult<Json<InvoiceDownloadResponse>> {
    let actor_id = auth_user.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor_id, query.owner_id.as_deref())
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &actor_id).await?;

    let lago = state.billing.lago_client().ok_or_else(|| {
        AppError::BillingNotConfigured("Lago client is not configured".to_string())
    })?;
    // Ownership check before touching the document: the invoice's Lago
    // customer must be the resolved billing owner. Foreign or unknown
    // invoices 404 identically so existence is not leaked.
    let invoice = lago
        .invoice_summary(&invoice_id)
        .await?
        .filter(|invoice| invoice.external_customer_id.as_deref() == Some(owner.owner_id.as_str()))
        .ok_or_else(|| AppError::NotFound("Invoice not found".to_string()))?;

    let file_url = lago
        .invoice_download_url(&invoice.lago_id)
        .await?
        .ok_or_else(|| {
            AppError::BillingProviderUnavailable(
                "The receipt is still being generated; try again shortly".to_string(),
            )
        })?;

    Ok(Json(InvoiceDownloadResponse { file_url }))
}

pub async fn lago_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<(StatusCode, Json<LagoWebhookResponse>)> {
    let expected_secret = state.config.lago_webhook_secret.as_deref().ok_or_else(|| {
        tracing::warn!("Lago webhook received but LAGO_WEBHOOK_SECRET is not configured");
        AppError::Unauthorized("Lago webhook signature verification failed".to_string())
    })?;

    let payload = parse_signed_lago_webhook(&headers, &body, expected_secret)?;
    let event_type = lago_event_type(&payload).ok_or_else(|| {
        AppError::BadRequest("Lago webhook payload is missing webhook_type".to_string())
    })?;
    let unique_key = headers
        .get(LAGO_UNIQUE_KEY_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");

    let lago = state.billing.lago_client();
    let outcome = crate::services::billing::webhook::handle_lago_webhook_event(
        &state.db,
        lago.as_deref(),
        event_type,
        &payload,
        state.config.billing_rate_cache_ttl_secs,
    )
    .await?;

    tracing::info!(
        event_type,
        unique_key,
        action = outcome.action.as_str(),
        owner_id = outcome.owner_id.as_deref().unwrap_or(""),
        customer_id = outcome.customer_id.as_deref().unwrap_or(""),
        "Lago webhook processed"
    );

    Ok((
        StatusCode::OK,
        Json(LagoWebhookResponse {
            ok: true,
            action: outcome.action.as_str().to_string(),
        }),
    ))
}

pub async fn create_stripe_portal(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<ProvisionWalletRequest>,
) -> AppResult<Json<InvoiceDownloadResponse>> {
    let actor_id = auth_user.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor_id, body.owner_id.as_deref())
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &actor_id).await?;
    let file_url = state.billing.stripe_portal(&owner.owner_id).await?;
    Ok(Json(InvoiceDownloadResponse { file_url }))
}

pub async fn download_stripe_purchase(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(order_id): Path<String>,
    Query(query): Query<ProvisionWalletRequest>,
) -> AppResult<Json<InvoiceDownloadResponse>> {
    let actor_id = auth_user.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor_id, query.owner_id.as_deref())
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &actor_id).await?;
    let file_url = state
        .billing
        .stripe_purchase_document(&owner.owner_id, &order_id)
        .await?;
    Ok(Json(InvoiceDownloadResponse { file_url }))
}

pub async fn stripe_billing_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<StatusCode> {
    let signature = headers
        .get("stripe-signature")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| AppError::BadRequest("Stripe webhook signature is required".into()))?;
    match state
        .billing
        .stripe_billing_webhook(signature, &body, state.audit_chain_hmac_key.as_slice())
        .await
    {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(AppError::BillingProviderUnavailable(error)) => {
            tracing::warn!(%error, "Stripe billing webhook requires retry");
            Ok(StatusCode::SERVICE_UNAVAILABLE)
        }
        Err(error) => Err(error),
    }
}

fn parse_signed_lago_webhook(
    headers: &HeaderMap,
    body: &[u8],
    secret: &str,
) -> AppResult<serde_json::Value> {
    if body.len() > MAX_BILLING_WEBHOOK_BODY_BYTES {
        return Err(AppError::RequestBodyTooLarge {
            max_bytes: MAX_BILLING_WEBHOOK_BODY_BYTES,
            context: "Lago billing webhook".into(),
        });
    }
    verify_lago_signature(headers, body, secret).map_err(|error| {
        tracing::warn!(error = %error, "Lago webhook signature verification failed");
        AppError::Unauthorized("Lago webhook signature verification failed".to_string())
    })?;
    let invalid_payload = |_: serde_json::Error| {
        AppError::BadRequest("Lago webhook payload must be valid JSON".to_string())
    };
    // Parse only JSON values within the byte budget and consume the whole document.
    let mut deserializer = serde_json::Deserializer::from_slice(body);
    let payload = serde_json::Value::deserialize(&mut deserializer).map_err(invalid_payload)?;
    deserializer.end().map_err(invalid_payload)?;
    Ok(payload)
}

fn verify_lago_signature(
    headers: &HeaderMap,
    body: &[u8],
    secret: &str,
) -> Result<(), &'static str> {
    if secret.trim().is_empty() {
        return Err("missing expected secret");
    }

    let algorithm =
        header_str(headers, LAGO_SIGNATURE_ALGORITHM_HEADER).unwrap_or(LAGO_HMAC_SHA256_ALGORITHM);
    if !algorithm.eq_ignore_ascii_case(LAGO_HMAC_SHA256_ALGORITHM) {
        return Err("unsupported signature algorithm");
    }

    let received = header_str(headers, LAGO_SIGNATURE_HEADER).ok_or("missing signature")?;
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).map_err(|_| "invalid expected secret")?;
    mac.update(body);
    let expected = BASE64_STANDARD.encode(mac.finalize().into_bytes());
    if constant_time_str_eq(received.trim(), &expected) {
        Ok(())
    } else {
        Err("signature mismatch")
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn constant_time_str_eq(received: &str, expected: &str) -> bool {
    let received_hash = Sha256::digest(received.as_bytes());
    let expected_hash = Sha256::digest(expected.as_bytes());
    received_hash.ct_eq(&expected_hash).into()
}

fn lago_event_type(payload: &serde_json::Value) -> Option<&str> {
    payload
        .get("webhook_type")
        .or_else(|| payload.get("event_type"))
        .or_else(|| payload.get("event"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn period_start(period: &str) -> chrono::DateTime<Utc> {
    let now = Utc::now();
    match period {
        "24h" | "1d" => now - Duration::days(1),
        "7d" => now - Duration::days(7),
        "90d" => now - Duration::days(90),
        "all" => now - Duration::days(3650),
        _ => now - Duration::days(30),
    }
}

/// The first UTC midnight at or after now minus 29 days. Every raw row at or
/// after this boundary still exists under the 30-day retention policy.
fn usage_rollup_boundary(now: DateTime<Utc>) -> DateTime<Utc> {
    let candidate = now - Duration::days(29);
    let midnight = utc_midnight_at_or_before(candidate);
    if midnight < candidate {
        midnight + Duration::days(1)
    } else {
        midnight
    }
}

fn utc_midnight_at_or_before(time: DateTime<Utc>) -> DateTime<Utc> {
    NaiveDate::from_ymd_opt(time.year(), time.month(), time.day())
        .expect("valid UTC date")
        .and_hms_opt(0, 0, 0)
        .expect("valid UTC midnight")
        .and_utc()
}

async fn usage_documents(
    db: &mongodb::Database,
    collection: &str,
    pipeline: Vec<Document>,
    session: Option<&mut mongodb::ClientSession>,
) -> AppResult<Vec<Document>> {
    usage_documents_hinted(db, collection, pipeline, session, None).await
}

async fn usage_documents_hinted(
    db: &mongodb::Database,
    collection: &str,
    pipeline: Vec<Document>,
    session: Option<&mut mongodb::ClientSession>,
    index: Option<&str>,
) -> AppResult<Vec<Document>> {
    let collection = db.collection::<Document>(collection);
    use crate::services::admin_usage_service::query_error;
    let aggregate = collection
        .aggregate(pipeline)
        .allow_disk_use(true)
        .max_time(std::time::Duration::from_secs(10));
    let aggregate = if let Some(index) = index {
        aggregate.hint(mongodb::options::Hint::Name(index.into()))
    } else {
        aggregate
    };
    match session {
        Some(session) => Ok(aggregate
            .session(&mut *session)
            .await
            .map_err(query_error)?
            .stream(session)
            .try_collect()
            .await
            .map_err(query_error)?),
        None => aggregate
            .await
            .map_err(query_error)?
            .try_collect()
            .await
            .map_err(query_error),
    }
}

async fn rollup_documents(
    db: &mongodb::Database,
    collection: &str,
    mut pipeline: Vec<Document>,
    by_day: bool,
    rollup_normalized: bool,
    volume: bool,
    session: Option<&mut mongodb::ClientSession>,
) -> AppResult<Vec<Document>> {
    let day_key = if by_day {
        Bson::Document(doc! {"$dateTrunc":{"date":{"$ifNull":["$hour","$day"]},"unit":"day"}})
    } else {
        Bson::Null
    };
    pipeline.extend([
        // The admin tier reader selects exact mirrors after normalization and
        // handles nested/legacy mirrors before the marker. Keep this user
        // reader on that same expression so both tiers remain parity-safe.
        doc! { "$set": {
            "rollup_gross": crate::services::admin_usage_service::rollup_credit_expr("gross_cost", rollup_normalized),
            "rollup_wallet": crate::services::admin_usage_service::rollup_credit_expr("wallet_cost", rollup_normalized),
            "rollup_grant": crate::services::admin_usage_service::rollup_credit_expr("grant_cost", rollup_normalized),
            "rollup_allowance": crate::services::admin_usage_service::rollup_credit_expr("allowance_cost", rollup_normalized),
            "rollup_legacy_grant": crate::services::admin_usage_service::rollup_credit_expr("legacy_grant_cost", rollup_normalized),
        } },
        doc! { "$group": {
            "_id": { "service_slug": "$service_slug", "service_id": "$service_id", "metric": "$metric", "lago_metric_code": "$code", "layer": "$layer", "model": "$model", "billable": "$billable", "day": day_key },
            "quantity": { "$sum": "$quantity" }, "requests": { "$sum": "$requests" }, "events": { "$sum": "$events" },
            "allowance_quantity": { "$sum": "$allowance_quantity" },
            "exact_rows": { "$sum": "$exact_cost_events" }, "legacy_quantity": { "$sum": "$legacy_quantity" }, "legacy_rows": { "$sum": "$legacy_cost_events" },
            "legacy_allowance_quantity": { "$sum": "$legacy_allowance_quantity" }, "legacy_grant_micros": { "$sum": "$rollup_legacy_grant" },
            "total_charge": { "$sum": "$rollup_gross" }, "wallet_funded": { "$sum": "$rollup_wallet" }, "grant_funded": { "$sum": "$rollup_grant" }, "allowance_funded": { "$sum": "$rollup_allowance" },
            "prompt_tokens": { "$sum": "$prompt_tokens" }, "completion_tokens": { "$sum": "$completion_tokens" }, "cached_tokens": { "$sum": "$cached_tokens" }, "cache_creation_tokens": { "$sum": "$cache_creation_tokens" },
        } },
    ]);
    usage_documents_hinted(
        db,
        collection,
        pipeline,
        session,
        volume.then_some(crate::services::billing::usage_rollup::allowance_index::NAME),
    )
    .await
}

async fn rollup_rows(
    db: &mongodb::Database,
    documents: Vec<Document>,
    volume: bool,
) -> AppResult<Vec<BillingUsageRow>> {
    let mut rows = Vec::new();
    for doc in documents {
        let id = doc
            .get_document("_id")
            .map_err(|_| AppError::Internal("Invalid daily usage key".into()))?;
        let metric = id
            .get_str("metric")
            .ok()
            .and_then(parse_metric)
            .unwrap_or_default();
        let billable = id.get_bool("billable").unwrap_or(false);
        let pricing = legacy_pricing(
            &doc,
            billable,
            crate::services::billing::reservation::find_rate(
                db,
                id.get_str("lago_metric_code").unwrap_or(""),
                id.get_str("model").ok(),
            ),
        )
        .await?;
        let costs = usage_costs(&doc, billable, pricing)?;
        rows.push(BillingUsageRow {
            model_label: None,
            conversation_id: None,
            agent_id: None,
            turn_id: None,
            trigger_id: None,
            model_calls: 0,
            tool_calls: 0,
            model_tokens: None,
            org_channel_guest: None,
            machine_usage: None,
            operation: None,
            service_slug: id.get_str("service_slug").ok().map(ToString::to_string),
            service_id: id.get_str("service_id").ok().map(ToString::to_string),
            metric,
            lago_metric_code: id.get_str("lago_metric_code").unwrap_or("").to_string(),
            layer: id.get_str("layer").unwrap_or("platform").to_string(),
            model: if volume {
                id.get_str("model").ok().map(str::to_owned)
            } else {
                None
            },
            api_key_id: None,
            api_key_name: None,
            quantity: doc_i64(&doc, "quantity").unwrap_or(0),
            requests: if metric == BillingMetric::Requests {
                doc_i64(&doc, "quantity").unwrap_or(0)
            } else {
                0
            },
            bytes: if metric == BillingMetric::Bytes {
                doc_i64(&doc, "quantity").unwrap_or(0)
            } else {
                0
            },
            events: doc_i64(&doc, "events").unwrap_or(0),
            lago_acked: false,
            detail_retained: false,
            summarized_for_volume: volume,
            billable,
            // The fold excludes wallet-backed meters still awaiting settlement.
            funding_pending: false,
            estimated_credits_micros: costs.total.map(Credits::display_micros),
            estimated_credits: costs.total,
            wallet_credits_micros: costs.wallet.map(Credits::display_micros),
            wallet_credits: costs.wallet,
            grant_credits_micros: costs.grant.map(Credits::display_micros),
            grant_credits: costs.grant,
            allowance_credits_micros: costs.allowance.map(Credits::display_micros),
            allowance_credits: costs.allowance,
            allowance_quantity: doc_i64(&doc, "allowance_quantity").unwrap_or(0),
            token_breakdown: usage_row_breakdown(&doc),
            day: id.get_datetime("day").ok().map(|day| day.to_chrono()),
        });
    }
    Ok(rows)
}

/// Fill `api_key_name` on usage rows with one batched lookup.
///
/// The ledger stores only `api_key_id`, so the page would otherwise render raw
/// UUIDs. The lookup is scoped to keys owned by `owner_id`: a row referencing
/// anything else keeps `None` and the UI falls back to a neutral label rather
/// than leaking another owner's key name. Deleted keys resolve to `None` too.
async fn resolve_api_key_names(
    db: &mongodb::Database,
    owner_id: &str,
    rows: &mut [BillingUsageRow],
) -> AppResult<()> {
    let key_ids: Vec<&str> = rows
        .iter()
        .filter_map(|row| row.api_key_id.as_deref())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if key_ids.is_empty() {
        return Ok(());
    }

    let mut names: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut cursor = db
        .collection::<crate::models::api_key::ApiKey>(crate::models::api_key::COLLECTION_NAME)
        .find(doc! { "_id": { "$in": &key_ids }, "user_id": owner_id })
        .await?;
    while let Some(key) = cursor.try_next().await? {
        names.insert(key.id, key.name);
    }

    for row in rows.iter_mut() {
        if let Some(id) = row.api_key_id.as_deref() {
            row.api_key_name = names.get(id).cloned();
        }
    }
    Ok(())
}

fn parse_metric(value: &str) -> Option<BillingMetric> {
    BillingMetric::ALL
        .into_iter()
        .find(|metric| metric.as_str() == value)
}

/// Summed token-class breakdown for one aggregation group; None when every
/// class summed to zero (non-LLM rows, or rows predating breakdown capture).
fn usage_row_breakdown(doc: &Document) -> Option<crate::models::service_billing::TokenBreakdown> {
    let breakdown = crate::models::service_billing::TokenBreakdown {
        prompt_tokens: doc_i64(doc, "prompt_tokens").unwrap_or(0),
        completion_tokens: doc_i64(doc, "completion_tokens").unwrap_or(0),
        cached_tokens: doc_i64(doc, "cached_tokens").unwrap_or(0),
        cache_creation_tokens: doc_i64(doc, "cache_creation_tokens").unwrap_or(0),
    };
    (!breakdown.is_empty()).then_some(breakdown)
}

fn doc_i64(doc: &Document, key: &str) -> Option<i64> {
    match doc.get(key)? {
        Bson::Int32(v) => Some(i64::from(*v)),
        Bson::Int64(v) => Some(*v),
        Bson::Double(v) => Some(v.round() as i64),
        _ => None,
    }
}

/// Exact per-meter credits for `quantity` at the meter's reservation rate, the
/// same `rate x quantity` exact settlement computes, with no rounding. A null
/// rate yields null, which `$sum` ignores.
fn reservation_cost(quantity: &str) -> Document {
    doc! { "$divide": [
        { "$multiply": [{ "$toDecimal": quantity }, "$reservation_rate_pico"] },
        crate::services::billing::amounts::PICO_PER_CREDIT as i64,
    ] }
}

/// How a group's historical meters (no exact settled cost) are valued, most
/// certain first. A grant-only settlement has an exact gross: the grant covered
/// all of it. Otherwise follow settlement's own rate order: the cached rate,
/// then the reservation rate every funded meter records. Codes whose price was
/// removed before retired rates were kept have no cache row, so the per-row
/// rate is the only surviving record.
enum LegacyPricing {
    NoUsage,
    GrantSettled,
    CachedRate(i128),
    Reservation,
    Unknown,
}

/// `cached_rate` is lazy; it is awaited only when no exact derivation applies.
async fn legacy_pricing(
    doc: &Document,
    billable: bool,
    cached_rate: impl Future<Output = AppResult<Option<BillingRateCache>>>,
) -> AppResult<LegacyPricing> {
    let count = |key| doc_i64(doc, key).unwrap_or(0);
    let rows = count("legacy_rows");
    if !billable || count("legacy_quantity") <= 0 {
        return Ok(LegacyPricing::NoUsage);
    }
    if rows > 0 && rows == count("legacy_grant_only_rows") {
        return Ok(LegacyPricing::GrantSettled);
    }
    if let Some(rate) = cached_rate.await? {
        return Ok(LegacyPricing::CachedRate(
            crate::services::billing::amounts::rate_pico(
                rate.credits_per_unit_pico,
                rate.credits_per_unit_micros,
            ),
        ));
    }
    Ok(if rows == count("legacy_reservation_rows") {
        LegacyPricing::Reservation
    } else {
        LegacyPricing::Unknown
    })
}

/// Exact settlements remain readable without a cached rate. Historical rows
/// are valued per `LegacyPricing`; unknown costs stay null.
struct UsageCosts {
    total: Option<Credits>,
    wallet: Option<Credits>,
    grant: Option<Credits>,
    allowance: Option<Credits>,
}

fn usage_costs(doc: &Document, billable: bool, pricing: LegacyPricing) -> AppResult<UsageCosts> {
    if !billable {
        return Ok(UsageCosts {
            total: Some(Credits::ZERO),
            wallet: Some(Credits::ZERO),
            grant: Some(Credits::ZERO),
            allowance: Some(Credits::ZERO),
        });
    }
    let quantity = |key| doc_i64(doc, key).unwrap_or(0);
    let money =
        |key| Credits::from_bson(doc.get(key).cloned().unwrap_or(Bson::Int64(0)), 1_000_000);
    let legacy_grant = money("legacy_grant_micros")?;
    let grant = Some(money("grant_funded")?.checked_add(legacy_grant)?);
    let (legacy_cost, legacy_allowance) = match pricing {
        LegacyPricing::NoUsage => (Credits::ZERO, Credits::ZERO),
        LegacyPricing::GrantSettled => (legacy_grant, Credits::ZERO),
        LegacyPricing::CachedRate(rate) => (
            crate::services::billing::amounts::cost(rate, quantity("legacy_quantity"))?,
            crate::services::billing::amounts::cost(rate, quantity("legacy_allowance_quantity"))?,
        ),
        LegacyPricing::Reservation => (
            money("legacy_reservation_gross")?,
            money("legacy_reservation_allowance")?,
        ),
        LegacyPricing::Unknown => {
            return Ok(UsageCosts {
                total: None,
                wallet: None,
                grant,
                allowance: None,
            });
        }
    };
    let legacy_wallet = legacy_cost
        .checked_sub(legacy_allowance)?
        .checked_sub(legacy_grant)?
        .max(Credits::ZERO);
    let combine = |key, legacy| -> AppResult<Option<Credits>> {
        sum_optional(
            [
                (quantity("exact_rows") > 0)
                    .then(|| money(key))
                    .transpose()?,
                Some(legacy),
            ]
            .into_iter(),
        )
    };
    Ok(UsageCosts {
        total: combine("total_charge", legacy_cost)?,
        wallet: combine("wallet_funded", legacy_wallet)?,
        grant,
        allowance: combine("allowance_funded", legacy_allowance)?,
    })
}

fn sum_optional(values: impl Iterator<Item = Option<Credits>>) -> AppResult<Option<Credits>> {
    let mut total = None;
    for value in values.flatten() {
        total = Some(total.unwrap_or(Credits::ZERO).checked_add(value)?);
    }
    Ok(total)
}

impl WalletViewResponse {
    fn from_wallet(wallet: BillingWallet) -> AppResult<Self> {
        Ok(Self {
            available: wallet.available_credits()?,
            balance: wallet.balance_credits,
            reserved: wallet.reserved_credits,
            pending_debits: wallet.pending_lago_debits,
            pending_expiry: wallet.pending_topup_expiry_credits,
            pending_transfers: wallet.pending_transfer_out_credits,
            overdraft_cap: wallet.overdraft_cap_credits,
            unit: "credits",
        })
    }
}

impl BillingWalletResponse {
    fn from_wallet(
        wallet: BillingWallet,
        created: bool,
        billing: &crate::services::billing::BillingService,
    ) -> AppResult<Self> {
        let stripe_purchase_offer = billing.stripe_purchase_offer(&wallet);
        let stripe_funded = wallet.stripe_enrollment.is_some();
        let available_credits = wallet.available_credits()?;
        let available_with_overdraft_credits = wallet.available_with_overdraft_credits()?;
        let suspended = wallet.is_suspended();

        Ok(Self {
            balance: wallet.balance_credits,
            reserved: wallet.reserved_credits,
            pending_debits: wallet.pending_lago_debits,
            pending_expiry: wallet.pending_topup_expiry_credits,
            pending_transfers: wallet.pending_transfer_out_credits,
            available: available_credits,
            available_with_overdraft: available_with_overdraft_credits,
            overdraft_cap: wallet.overdraft_cap_credits,
            owner_id: wallet.owner_id,
            plan_kind: wallet.plan_kind,
            collection_state: wallet.collection_state,
            balance_credits: wallet.balance_credits.display_whole(),
            reserved_credits: wallet.reserved_credits.display_whole(),
            pending_lago_debits: wallet.pending_lago_debits.display_whole(),
            pending_topup_expiry_credits: wallet.pending_topup_expiry_credits.display_whole(),
            pending_transfer_out_credits: wallet.pending_transfer_out_credits.display_whole(),
            available_credits: available_credits.display_whole(),
            available_with_overdraft_credits: available_with_overdraft_credits.display_whole(),
            has_payment_instrument: wallet.has_payment_instrument,
            overdraft_cap_credits: wallet.overdraft_cap_credits.display_whole(),
            suspended,
            lago_customer_id: wallet.lago_customer_id,
            lago_subscription_id: wallet.lago_subscription_id,
            lago_wallet_id: wallet.lago_wallet_id,
            balance_synced_at: wallet.balance_synced_at,
            created_at: wallet.created_at,
            updated_at: wallet.updated_at,
            created,
            stripe_purchase_offer,
            stripe_funded,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_headers(secret: &str, body: &[u8]) -> HeaderMap {
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        let signature = BASE64_STANDARD.encode(mac.finalize().into_bytes());
        let mut headers = HeaderMap::new();
        headers.insert(LAGO_SIGNATURE_HEADER, signature.parse().unwrap());
        headers.insert(
            LAGO_SIGNATURE_ALGORITHM_HEADER,
            LAGO_HMAC_SHA256_ALGORITHM.parse().unwrap(),
        );
        headers
    }

    #[test]
    fn lago_signature_accepts_valid_hmac() {
        let body = br#"{"webhook_type":"wallet.updated"}"#;
        let headers = signed_headers("secret", body);

        assert!(verify_lago_signature(&headers, body, "secret").is_ok());
    }

    #[test]
    fn lago_signature_rejects_tampered_body() {
        let headers = signed_headers("secret", br#"{"webhook_type":"wallet.updated"}"#);

        assert!(
            verify_lago_signature(
                &headers,
                br#"{"webhook_type":"subscription.started"}"#,
                "secret"
            )
            .is_err()
        );
    }

    #[test]
    fn lago_webhook_bounds_signed_json_before_deserialization() {
        let mut body = br#"{"webhook_type":"wallet.updated"}"#.to_vec();
        body.resize(MAX_BILLING_WEBHOOK_BODY_BYTES, b' ');
        let headers = signed_headers("secret", &body);
        let payload = parse_signed_lago_webhook(&headers, &body, "secret").unwrap();
        assert_eq!(lago_event_type(&payload), Some("wallet.updated"));

        body.push(b' ');
        let headers = signed_headers("secret", &body);
        assert!(matches!(
            parse_signed_lago_webhook(&headers, &body, "secret"),
            Err(AppError::RequestBodyTooLarge { max_bytes, .. })
                if max_bytes == MAX_BILLING_WEBHOOK_BODY_BYTES
        ));
    }

    #[test]
    fn lago_webhook_rejects_signed_trailing_documents_and_excessive_nesting() {
        let nested = format!("{}0{}", "[".repeat(129), "]".repeat(129));
        for body in [
            br#"{"webhook_type":"wallet.updated"} {}"#.as_slice(),
            nested.as_bytes(),
        ] {
            let headers = signed_headers("secret", body);
            assert!(matches!(
                parse_signed_lago_webhook(&headers, body, "secret"),
                Err(AppError::BadRequest(_))
            ));
        }
    }

    #[test]
    fn lago_event_type_reads_webhook_type() {
        let payload = serde_json::json!({ "webhook_type": "wallet.updated" });

        assert_eq!(lago_event_type(&payload), Some("wallet.updated"));
    }

    #[test]
    fn long_usage_boundary_is_the_first_midnight_after_twenty_nine_days() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-17T12:34:56Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            usage_rollup_boundary(now).to_rfc3339(),
            "2026-10-20T00:00:00+00:00"
        );
    }
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_USAGE_EVENT_LIMIT: i64;
    pub(crate) static TEST_USAGE_TIMEOUT: bool;
    pub(crate) static TEST_USAGE_SNAPSHOT_EXPIRED: bool;
    pub(crate) static TEST_USAGE_READ_PAUSE: std::cell::RefCell<Option<(std::sync::Arc<tokio::sync::Notify>, std::sync::Arc<tokio::sync::Notify>)>>;
}

#[utoipa::path(get,path="/api/v1/billing/invoices/{invoice_id}/pdf",tag="Billing",params(("invoice_id"=String,Path),("owner_id"=Option<String>,Query)),responses((status=200,description="Invoice PDF with eligible SGD summary",content_type="application/pdf"),(status=503,description="invoice_pdf_unavailable (11310): retry or explicitly download original without SGD summary",body=crate::errors::ErrorResponse)),security(("bearer_auth"=[])))]
pub async fn invoice_pdf(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(invoice_id): Path<String>,
    Query(query): Query<BillQuery>,
) -> AppResult<axum::response::Response> {
    use crate::services::billing::invoice_pdf::provider_error;
    use axum::response::IntoResponse;
    let actor = auth.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor, query.owner_id.as_deref())
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &actor).await?;
    let lago = state
        .billing
        .lago_client()
        .ok_or_else(|| AppError::BillingNotConfigured("Lago unavailable".into()))?;
    let raw = lago
        .invoice_detail(&invoice_id)
        .await
        .map_err(provider_error)?
        .filter(|i| {
            i.pointer("/customer/external_id")
                .and_then(serde_json::Value::as_str)
                == Some(owner.owner_id.as_str())
                && i["lago_id"].as_str() == Some(invoice_id.as_str())
        })
        .ok_or_else(|| AppError::NotFound("Invoice not found".into()))?;
    let projected = crate::services::billing::bill::project_invoices(
        &serde_json::json!({"invoices":[raw],"meta":{"total_count":1}}),
        &owner.owner_id,
    )
    .map_err(provider_error)?;
    let snapshot = if let Some(invoice) = projected.invoices.first() {
        crate::services::billing::invoice_fx::snapshot(
            &state.db,
            &owner.owner_id,
            invoice,
            &state.config,
        )
        .await
        .map_err(provider_error)?
    } else {
        None
    };
    let url = lago
        .invoice_download_url(&invoice_id)
        .await
        .map_err(provider_error)?
        .ok_or(AppError::InvoicePdfUnavailable)?;
    let bytes = crate::services::billing::invoice_pdf::fetch(&url, &state.config).await?;
    let bytes = if let Some(snapshot) = snapshot {
        crate::services::billing::invoice_pdf::render(bytes, snapshot).await?
    } else {
        bytes
    };
    let mut response = bytes.into_response();
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/pdf"),
    );
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    response.headers_mut().insert(
        axum::http::header::CONTENT_DISPOSITION,
        axum::http::HeaderValue::from_static("attachment; filename=invoice.pdf"),
    );
    Ok(response)
}

#[derive(Serialize, ToSchema)]
pub struct BillingCountryTaxResponse {
    pub owner_id: String,
    pub enabled: bool,
    pub status: Option<crate::models::billing_country_tax_state::CountryTaxReadiness>,
    pub reason: Option<String>,
    pub country: Option<String>,
    pub profile_version: i64,
    pub updated_at: Option<chrono::DateTime<chrono::Utc>>,
}
#[utoipa::path(get,path="/api/v1/billing/country-tax",tag="Billing",params(("owner_id"=Option<String>,Query)),responses((status=200,body=BillingCountryTaxResponse)),security(("bearer_auth"=[])))]
pub async fn get_country_tax(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ProvisionWalletRequest>,
) -> AppResult<Json<BillingCountryTaxResponse>> {
    let actor = auth.user_id.to_string();
    let owner = state
        .billing
        .owner_resolver()
        .resolve_for_wallet_management(&actor, query.owner_id.as_deref())
        .await?;
    ensure_billing_rollout(&state, &owner.owner_id, &actor).await?;
    let value = state
        .db
        .collection::<crate::models::billing_country_tax_state::BillingCountryTaxState>(
            crate::models::billing_country_tax_state::COLLECTION_NAME,
        )
        .find_one(bson::doc! {"owner_id":&owner.owner_id})
        .await?;
    let enabled = state.config.billing_country_tax.enabled;
    Ok(Json(BillingCountryTaxResponse {
        owner_id: owner.owner_id,
        enabled,
        status: enabled.then(|| {
            value.as_ref().map_or(
                crate::models::billing_country_tax_state::CountryTaxReadiness::PendingEvaluation,
                |v| v.status,
            )
        }),
        reason: enabled.then(|| {
            value
                .as_ref()
                .map_or("not_evaluated".into(), |v| v.reason.clone())
        }),
        country: value.as_ref().and_then(|v| v.country.clone()),
        profile_version: value.as_ref().map_or(0, |v| v.evaluated_profile_version),
        updated_at: value.map(|v| v.updated_at),
    }))
}
