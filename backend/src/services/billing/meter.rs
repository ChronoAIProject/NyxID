use chrono::Utc;
use futures::TryStreamExt;
use mongodb::bson::{self, Bson, doc};
use uuid::Uuid;

use crate::errors::{AppError, AppResult};
use crate::models::service_billing::{BillingMetric, PlatformUsage, ResaleUsage};
use crate::models::usage_meter::{
    BillingLayer, COLLECTION_NAME as USAGE_METER, UsageFunding, UsageMeterRow, UsageStatus,
};

use super::reservation::{self, BillingReservation};
use super::route_context::BillingRouteContext;

pub const PLATFORM_REQUESTS_METRIC_CODE: &str = "platform_requests";
pub const PLATFORM_BYTES_METRIC_CODE: &str = "platform_bytes";
pub const PLATFORM_TOKENS_METRIC_CODE: &str = "platform_tokens";
const SETTLEMENT_INTENT_RECOVERY_BATCH_SIZE: i64 = 100;
mod hold_lease;

#[derive(Clone, Debug, Default)]
pub struct MeteredProxyContext {
    pub route: Option<BillingRouteContext>,
    // Actual admitted funding, not merely a configured billable route.
    pub(crate) funded: bool,
    fresh: bool,
    hold_lease: Option<std::sync::Arc<hold_lease::HoldLease>>,
}

impl MeteredProxyContext {
    pub(crate) fn with_fresh(mut self, fresh: bool) -> Self {
        self.fresh = fresh;
        self
    }
    pub(crate) fn with_funding(mut self, funded: bool) -> Self {
        self.funded = funded;
        self
    }

    pub fn disabled() -> Self {
        Self {
            route: None,
            funded: false,
            ..Default::default()
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.route.is_some()
    }

    pub(crate) fn from_route(route: &BillingRouteContext) -> Self {
        Self {
            route: Some(route.clone()),
            funded: false,
            ..Default::default()
        }
    }
}

pub(crate) async fn has_complete_funded_meter(
    db: &mongodb::Database,
    ctx: &BillingRouteContext,
) -> AppResult<bool> {
    complete_meter(db, ctx, true)
        .await
        .map(|value| value.is_some())
}

pub(crate) async fn complete_meter_funding(
    db: &mongodb::Database,
    ctx: &BillingRouteContext,
) -> AppResult<Option<bool>> {
    complete_meter(db, ctx, false).await
}

async fn complete_meter(
    db: &mongodb::Database,
    ctx: &BillingRouteContext,
    require_funding: bool,
) -> AppResult<Option<bool>> {
    let mut transaction_ids = Vec::with_capacity(2);
    if ctx.platform_metered() {
        for (_, code) in ctx.platform_specs() {
            transaction_ids.push(platform_transaction_id(ctx, code, None));
        }
    }
    if ctx.resale.is_some() {
        transaction_ids.push(transaction_id(
            &ctx.billing_request_id,
            BillingLayer::Resale,
            None,
        ));
    }
    if transaction_ids.is_empty() {
        return Ok(None);
    }
    let rows: Vec<UsageMeterRow> = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .find(doc! { "transaction_id": { "$in": &transaction_ids } })
        .await?
        .try_collect()
        .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    if rows.iter().any(|row| {
        row.workspace_execution != ctx.workspace.as_ref().map(|p| p.usage())
            || row.org_channel_guest != ctx.org_channel_guest.as_ref().map(|g| g.usage())
            || row.billing_owner_id != ctx.billing_owner_id
            || row.actor_user_id != ctx.actor_user_id
            || row.api_key_id != ctx.api_key_id
            || row.service_id.as_deref()
                != ctx
                    .catalog_service_id
                    .as_deref()
                    .or(ctx.user_service_id.as_deref())
            || row.service_slug != ctx.service_slug
            || row
                .pool_attempt
                .as_ref()
                .map(|a| (&a.pool_id, &a.member_id, a.attempt))
                != ctx
                    .pool_attempt
                    .as_ref()
                    .map(|a| (&a.pool_id, &a.member_id, a.attempt))
    }) {
        return Err(AppError::Conflict(
            "Billing request identity changed".into(),
        ));
    }
    if ctx
        .public_admission
        .as_ref()
        .is_some_and(|a| a.expires_at <= Utc::now())
        || ctx
            .managed_admission
            .as_ref()
            .is_some_and(|a| a.expires_at <= Utc::now())
    {
        return Err(AppError::Conflict(
            "Billing execution authority expired".into(),
        ));
    }
    if let Some(admission) = &ctx.managed_admission
        && db.collection::<bson::Document>(crate::models::managed_execution::COLLECTION_NAME)
            .find_one(doc! { "_id": &admission.execution_id, "billing_request_id": &ctx.billing_request_id,
                "billing_owner_id": &ctx.billing_owner_id, "actor_user_id": &ctx.actor_user_id,
                "route_digest": &admission.route_digest, "expires_at": { "$gt": bson::DateTime::from_chrono(Utc::now()) } }).await?.is_none() {
        return Err(AppError::Conflict("Managed billing request authority changed".into()));
    }
    let authority_rows: Vec<bson::Document> = db
        .collection::<bson::Document>(USAGE_METER)
        .find(doc! { "transaction_id": { "$in": &transaction_ids } })
        .projection(doc! { "managed_execution_id": 1, "public_call_id": 1 })
        .await?
        .try_collect()
        .await?;
    for row in authority_rows {
        if row.get_str("managed_execution_id").ok()
            != ctx
                .managed_admission
                .as_ref()
                .map(|a| a.execution_id.as_str())
        {
            return Err(AppError::Conflict(
                "Managed billing request authority changed".into(),
            ));
        }
        let public = row.get_str("public_call_id").ok();
        if public != ctx.public_admission.as_ref().map(|a| a.call_id.as_str()) {
            // Main-era public rows predate this additive identity. Their durable
            // authority still binds the complete route; never infer permission
            // from a matching request UUID alone.
            if public.is_some() || ctx.public_admission.is_none() {
                return Err(AppError::Conflict(
                    "Public billing request authority changed".into(),
                ));
            }
        }
    }
    if let Some(admission) = &ctx.public_admission {
        let digest = crate::services::platform_public_budget_service::route_digest(ctx)?;
        let authority_collection = if ctx.public_probe {
            crate::models::platform_public_contract::PROBES
        } else {
            crate::models::platform_public_budget::CALLS
        };
        let mut authority_filter = if ctx.public_probe {
            doc! { "_id": &admission.call_id, "route_digest": &digest }
        } else {
            doc! { "_id": &admission.call_id, "billing_request_id": &ctx.billing_request_id,
            "sponsor_owner_user_id": &ctx.billing_owner_id, "credential_api_key_id": &ctx.api_key_id,
            "route_digest": &digest, "model_id": &admission.model_id }
        };
        authority_filter.insert(
            "expires_at",
            doc! { "$gt": bson::DateTime::from_chrono(Utc::now()) },
        );
        if db
            .collection::<bson::Document>(authority_collection)
            .find_one(authority_filter)
            .await?
            .is_none()
        {
            return Err(AppError::Conflict(
                "Public billing request authority changed".into(),
            ));
        }
    }
    for row in &rows {
        let expected = ctx.model_tariff.as_ref().map(|t| t.tariff().id.as_str());
        if row.model_tariff.as_ref().map(|t| t.tariff_id.as_str()) != expected {
            return Err(AppError::Conflict("Billing model tariff changed".into()));
        }
    }
    if require_funding && rows.iter().any(|row| row.funding.is_none()) {
        return Err(AppError::Conflict(
            "Incomplete funding record; retry with a fresh billing request id".into(),
        ));
    }
    let active_count = rows
        .iter()
        .filter(|row| {
            matches!(
                row.status,
                UsageStatus::Reserved | UsageStatus::Forwarded | UsageStatus::Finalized
            )
        })
        .count();
    if rows.len() == transaction_ids.len() && active_count == transaction_ids.len() {
        return Ok(Some(rows.iter().any(|row| row.wallet_id.is_some())));
    }
    Err(AppError::Conflict(
        "billing request id belongs to released or incomplete usage; retry with a fresh billing request id"
            .to_string(),
    ))
}

pub async fn open(
    db: &mongodb::Database,
    ctx: &BillingRouteContext,
    reservation: Option<&BillingReservation>,
) -> AppResult<MeteredProxyContext> {
    if !ctx.is_metered() {
        return Ok(MeteredProxyContext::disabled());
    }

    if reservation.is_none()
        && let Some(tariff) = &ctx.model_tariff
    {
        if tariff.paid() {
            return Err(super::model_tariffs::unavailable("funding_required"));
        }
        return Box::pin(open_free_model(db, ctx)).await;
    }

    let mut inserted_row_ids = Vec::with_capacity(2);
    let result: AppResult<()> = async {
        if ctx.platform_metered() {
            for (metric, code) in ctx.platform_specs() {
                let inserted = insert_reserved_row(
                    db,
                    ctx,
                    BillingLayer::Platform,
                    metric,
                    code.to_string(),
                    reservation,
                    None,
                )
                .await?;
                match inserted {
                    Some(row_id) => inserted_row_ids.push(row_id),
                    None if reservation.is_some() => {
                        return Err(AppError::Conflict(
                            "billing request is already being metered".to_string(),
                        ));
                    }
                    None => {}
                }
            }
        }

        if let Some(resale) = &ctx.resale {
            let inserted = insert_reserved_row(
                db,
                ctx,
                BillingLayer::Resale,
                resale.metric,
                resale.lago_metric_code.clone(),
                reservation,
                None,
            )
            .await?;
            match inserted {
                Some(row_id) => inserted_row_ids.push(row_id),
                None if reservation.is_some() => {
                    return Err(AppError::Conflict(
                        "billing request is already being metered".to_string(),
                    ));
                }
                None => {}
            }
        }
        Ok(())
    }
    .await;
    if let Err(error) = result {
        // Transactional funded admission bypasses this constructor. Standalone
        // callers own any manually created hold. Delete only rows inserted by
        // this attempt: broad request-id cleanup could erase an earlier attempt
        // and release its funding twice.
        if !inserted_row_ids.is_empty()
            && let Err(cleanup_error) = db
                .collection::<UsageMeterRow>(USAGE_METER)
                .delete_many(doc! {
                    "_id": { "$in": &inserted_row_ids },
                    "status": "reserved",
                    "forwarded": false,
                    "released": false,
                })
                .await
        {
            tracing::error!(
                billing_request_id = %ctx.billing_request_id,
                error = %cleanup_error,
                "failed to remove partial usage-meter setup"
            );
        }
        return Err(error);
    }

    Ok(MeteredProxyContext::from_route(ctx)
        .with_funding(reservation.is_some())
        .with_fresh(
            inserted_row_ids.len()
                == usize::from(ctx.resale.is_some())
                    + if ctx.platform_metered() {
                        ctx.platform_specs().count()
                    } else {
                        0
                    },
        ))
}

// Free tariffs still need a live binding fence and atomic component rows.
// They use the ordinary meter representation without wallet/benefit funding.
async fn open_free_model(
    db: &mongodb::Database,
    ctx: &BillingRouteContext,
) -> AppResult<MeteredProxyContext> {
    if complete_meter(db, ctx, false).await?.is_some() {
        return Ok(MeteredProxyContext::from_route(ctx));
    }
    let rows: Vec<_> = ctx
        .platform_specs()
        .map(|(metric, code)| {
            reserved_row(ctx, BillingLayer::Platform, metric, code.into(), None, None)
        })
        .collect();
    let context = (db.clone(), ctx.clone(), rows);
    let result = crate::services::transaction_service::run_db_only(
        db,
        &context,
        |session, (db, ctx, rows)| {
            Box::pin(async move {
                let tariff = ctx
                    .model_tariff
                    .as_ref()
                    .ok_or_else(|| super::model_tariffs::unavailable("missing_tariff"))?;
                super::model_tariffs::fence_admission(db, session, tariff).await?;
                db.collection::<UsageMeterRow>(USAGE_METER)
                    .insert_many(rows)
                    .session(&mut *session)
                    .await?;
                Ok(())
            })
        },
    )
    .await;
    if result.is_err() && complete_meter(db, ctx, false).await?.is_some() {
        return Ok(MeteredProxyContext::from_route(ctx));
    }
    result?;
    Ok(MeteredProxyContext::from_route(ctx))
}

pub async fn mark_forwarded(
    db: &mongodb::Database,
    metered: &MeteredProxyContext,
) -> AppResult<()> {
    let Some(ctx) = &metered.route else {
        return Ok(());
    };
    metered.lease_forwarded();
    let mut set = doc! {"status":"forwarded","forwarded":true,"updated_at":"$$NOW"};
    if let Some(generation) = crate::services::security_readiness_service::local_generation() {
        set.insert("forwarded_owner",doc! {
            "generation_id":{"$literal":generation},"ingress":ctx.ingress.as_str(),"marked_at":"$$NOW",
        });
    }
    db.collection::<UsageMeterRow>(USAGE_METER)
        .update_many(
            doc! {"billing_request_id":&ctx.billing_request_id,"status":"reserved"},
            vec![doc! {"$set":set}],
        )
        .await?;
    Ok(())
}

pub async fn settle(
    db: &mongodb::Database,
    metered: &MeteredProxyContext,
    platform: PlatformUsage,
    resale: Option<ResaleUsage>,
    model: Option<String>,
) -> AppResult<()> {
    let persisted = persist_settlement_intent(db, metered, platform, resale, model).await?;
    settle_persisted(db, persisted).await
}

pub(super) async fn persist_settlement_intent(
    db: &mongodb::Database,
    metered: &MeteredProxyContext,
    platform: PlatformUsage,
    resale: Option<ResaleUsage>,
    model: Option<String>,
) -> AppResult<Vec<UsageMeterRow>> {
    let rows = persist_settlement_intent_inner(db, metered, platform, resale, model).await?;
    metered.lease_resolved();
    Ok(rows)
}

async fn persist_settlement_intent_inner(
    db: &mongodb::Database,
    metered: &MeteredProxyContext,
    platform: PlatformUsage,
    resale: Option<ResaleUsage>,
    model: Option<String>,
) -> AppResult<Vec<UsageMeterRow>> {
    let Some(ctx) = &metered.route else {
        return Ok(Vec::new());
    };

    if let Some(selected) = &ctx.model_tariff {
        let vector = platform
            .model_charges
            .as_ref()
            .ok_or_else(|| super::model_tariffs::unavailable("missing_usage_evidence"))?;
        if selected.usage(&vector.native_usage)?.model_charges.as_ref() != Some(vector) {
            return Err(super::model_tariffs::unavailable(
                "invalid_normalized_usage",
            ));
        }
        if vector.tariff_id != selected.tariff().id
            || vector.public_model != selected.tariff().public_model
            || vector.quantities.len() != selected.tariff().components.len()
            || selected.tariff().components.iter().any(|c| {
                vector
                    .quantities
                    .get(&c.lago_metric_code)
                    .is_none_or(|n| *n < 0 || *n > ctx.model_component_ceiling(c))
            })
            || platform.reported_model.is_some()
        {
            return Err(super::model_tariffs::unavailable("invalid_usage_evidence"));
        }
    } else if platform.model_charges.is_some() {
        return Err(super::model_tariffs::unavailable("unexpected_model_usage"));
    }
    let model = ctx
        .model_tariff
        .as_ref()
        .map(|s| s.tariff().public_model.clone())
        .or(model);
    if ctx.platform_metered() && (!ctx.platform_components.is_empty() || ctx.model_tariff.is_some())
    {
        if let Some(coordinator) =
            save_component_intent(db, ctx, &platform, resale, model.as_deref()).await?
        {
            return materialize_component_intent(db, &coordinator).await;
        }
        return Ok(Vec::new());
    }

    let mut finalized_rows = Vec::new();
    let platform_quantity = ctx
        .platform_metered()
        .then(|| platform_quantity(ctx.platform_metric, &platform));
    let resale_quantity = resale
        .filter(|_| ctx.resale.is_some())
        .map(|usage| usage.quantity.max(0));
    let finalized_at = Utc::now();

    if let (Some(platform_quantity), Some(resale_quantity)) = (platform_quantity, resale_quantity) {
        let coordinator = finalize_layer(
            db,
            &ctx.billing_request_id,
            BillingLayer::Platform,
            platform_quantity,
            model.clone(),
            Some(&platform),
            platform.reported_model.as_deref(),
            Some(resale_quantity),
            finalized_at,
        )
        .await?;
        if let Some(row) = coordinator.as_ref() {
            finalized_rows.push(row.clone());
        }
        let coordinator = match coordinator {
            Some(row) => Some(row),
            None => {
                db.collection::<UsageMeterRow>(USAGE_METER)
                    .find_one(doc! {
                        "billing_request_id": &ctx.billing_request_id,
                        "layer": "platform",
                        "pending_resale_quantity": { "$exists": true, "$ne": Bson::Null },
                    })
                    .await?
            }
        };
        if let Some(coordinator) = coordinator
            && let Some(row) = materialize_pending_resale_intent(db, &coordinator).await?
        {
            finalized_rows.push(row);
        }
        return Ok(finalized_rows);
    }

    if let Some(platform_quantity) = platform_quantity
        && let Some(row) = finalize_layer(
            db,
            &ctx.billing_request_id,
            BillingLayer::Platform,
            platform_quantity,
            model.clone(),
            Some(&platform),
            platform.reported_model.as_deref(),
            None,
            finalized_at,
        )
        .await?
    {
        finalized_rows.push(row);
    }

    if let Some(resale_quantity) = resale_quantity
        && let Some(row) = finalize_layer(
            db,
            &ctx.billing_request_id,
            BillingLayer::Resale,
            resale_quantity,
            model,
            None,
            platform.reported_model.as_deref(),
            None,
            finalized_at,
        )
        .await?
    {
        finalized_rows.push(row);
    }

    Ok(finalized_rows)
}

/// Persist the validated evidence and complete recovery intent together, before
/// touching component rows. A crash after this write needs no caller retry.
pub(super) async fn save_component_intent(
    db: &mongodb::Database,
    ctx: &BillingRouteContext,
    platform: &PlatformUsage,
    resale: Option<ResaleUsage>,
    model: Option<&str>,
) -> AppResult<Option<UsageMeterRow>> {
    let collection = db.collection::<UsageMeterRow>(USAGE_METER);
    let identity = transaction_id(&ctx.billing_request_id, BillingLayer::Platform, None);
    let mut filter = doc! {
        "transaction_id": &identity,
        "status": "forwarded",
        "pending_platform_usage": Bson::Null,
    };
    let mut fields = doc! {
        "pending_platform_usage": bson::to_bson(platform)
            .map_err(|e| AppError::Internal(e.to_string()))?,
        "pending_resale_quantity": resale.filter(|_| ctx.resale.is_some())
            .map(|r| r.quantity.max(0)),
        "model": model,
        "updated_at": bson::DateTime::now(),
    };
    let digest = if let Some(vector) = &platform.model_charges {
        use sha2::{Digest, Sha256};
        let digest = hex::encode(Sha256::digest(
            serde_json::to_vec(vector).map_err(|e| AppError::Internal(e.to_string()))?,
        ));
        filter.insert(
            "model_tariff.evidence_digest",
            doc! {"$in": [Bson::Null, Bson::String(digest.clone())]},
        );
        fields.insert("model_tariff.evidence_digest", &digest);
        fields.insert(
            "model_tariff.evidence",
            bson::to_bson(vector).map_err(|e| AppError::Internal(e.to_string()))?,
        );
        Some(digest)
    } else {
        None
    };
    collection.update_one(filter, doc! {"$set": fields}).await?;
    let saved = collection
        .find_one(doc! {"transaction_id": &identity})
        .await?;
    if let Some(digest) = digest {
        let saved = saved
            .as_ref()
            .ok_or_else(|| super::model_tariffs::unavailable("missing_meter"))?;
        // A committed platform write-off already returned the reservations.
        // Attach a validated late vector once, without reviving a funding claim.
        if saved.released
            && saved.status == UsageStatus::Abandoned
            && saved.last_error.as_deref() == Some("model_usage_written_off")
            && let Some(vector) = &platform.model_charges
        {
            Box::pin(super::model_resolution::settle_late(
                db, saved, vector, &digest,
            ))
            .await?;
            return Ok(None);
        }
        if saved
            .model_tariff
            .as_ref()
            .and_then(|t| t.evidence_digest.as_deref())
            != Some(digest.as_str())
        {
            return Err(AppError::Conflict("Model usage evidence changed".into()));
        }
    }
    Ok(saved)
}

pub(super) async fn materialize_component_intent(
    db: &mongodb::Database,
    coordinator: &UsageMeterRow,
) -> AppResult<Vec<UsageMeterRow>> {
    let Some(usage) = &coordinator.pending_platform_usage else {
        return Ok(Vec::new());
    };
    let collection = db.collection::<UsageMeterRow>(USAGE_METER);
    let rows: Vec<UsageMeterRow> = collection
        .find(doc! { "billing_request_id": &coordinator.billing_request_id, "layer": "platform" })
        .await?
        .try_collect()
        .await?;
    materialize_component_rows(db, coordinator, usage, rows).await
}

async fn materialize_component_rows(
    db: &mongodb::Database,
    coordinator: &UsageMeterRow,
    usage: &PlatformUsage,
    rows: Vec<UsageMeterRow>,
) -> AppResult<Vec<UsageMeterRow>> {
    let collection = db.collection::<UsageMeterRow>(USAGE_METER);
    let mut materialized = Vec::new();
    if let Some(vector) = &usage.model_charges {
        if rows.len() != vector.quantities.len()
            || rows.iter().any(|row| {
                row.model_tariff.as_ref().is_none_or(|t| {
                    t.tariff_id != vector.tariff_id
                        || t.public_model != vector.public_model
                        || vector
                            .quantities
                            .get(&row.lago_metric_code)
                            .is_none_or(|n| *n < 0 || *n > t.max_quantity)
                })
            })
        {
            return Err(super::model_tariffs::unavailable(
                "durable_usage_identity_mismatch",
            ));
        }
    } else if rows.iter().any(|row| row.model_tariff.is_some()) {
        return Err(super::model_tariffs::unavailable("missing_durable_usage"));
    }
    for row in rows {
        if let Some(finalized) = finalize_matching(
            db,
            doc! { "_id": &row.id, "status": "forwarded" },
            usage
                .model_charges
                .as_ref()
                .map(|v| v.quantities[&row.lago_metric_code])
                .unwrap_or_else(|| platform_quantity(row.metric, usage)),
            coordinator.model.clone(),
            // Classes describe the request, not each independently priced row.
            (row.transaction_id
                == transaction_id(
                    &row.billing_request_id,
                    BillingLayer::Platform,
                    row.flush_seq,
                ))
            .then_some(usage),
            usage.reported_model.as_deref(),
            None,
            coordinator.finalized_at.unwrap_or(coordinator.updated_at),
        )
        .await?
        {
            materialized.push(finalized);
        } else {
            // Live settlement and reconciliation can both read a forwarded row.
            // The other caller may have finalized (or settled) it since our read.
            let fresh = collection
                .find_one(doc! { "_id": &row.id })
                .await?
                .filter(|row| row.quantity.is_some())
                .ok_or_else(|| {
                    AppError::Internal(
                        "component settlement intent could not be materialized".into(),
                    )
                })?;
            materialized.push(fresh);
        }
    }
    if let Some(row) = materialize_pending_resale_intent(db, coordinator).await? {
        materialized.push(row);
    }
    collection
        .update_one(
            doc! { "_id": &coordinator.id },
            doc! { "$unset": { "pending_platform_usage": "" } },
        )
        .await?;
    // Release unused component holds before funding nonzero components. Otherwise
    // an estimated image charge that produced no images can strand grant credits
    // while token rows unnecessarily debit the wallet.
    materialized.sort_by_key(|row| row.quantity.unwrap_or(0) > 0);
    Ok(materialized)
}

/// Voice checkpoints freeze quantities before entering the existing finalization
/// and claim-fenced settlement path. Reconcile can repeat this after any crash.
pub(super) async fn settle_voice_window(
    db: &mongodb::Database,
    request_id: &str,
    seconds: i64,
    initial_window: bool,
) -> AppResult<()> {
    settle_voice_checkpoint(
        db,
        request_id,
        PlatformUsage {
            voice_seconds: seconds,
            requests: i64::from(initial_window && seconds > 0),
            ..Default::default()
        },
        None,
    )
    .await
}

/// A durable voice checkpoint supplies observed units; the existing meter owns
/// pricing, funding, finalization and idempotent settlement for every component.
pub(crate) async fn settle_voice_checkpoint(
    db: &mongodb::Database,
    request_id: &str,
    usage: PlatformUsage,
    model: Option<String>,
) -> AppResult<()> {
    reservation::release_unforwarded_rows(
        db,
        request_id,
        UsageStatus::Failed,
        Some("voice_unforwarded"),
    )
    .await?;
    let rows: Vec<UsageMeterRow> = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .find(doc! {"billing_request_id": request_id, "layer":"platform", "forwarded":true})
        .await?
        .try_collect()
        .await?;
    let mut finalized = Vec::new();
    for row in rows {
        if let Some(saved) = finalize_matching(
            db,
            doc! {"_id":&row.id,"status":"forwarded"},
            platform_quantity(row.metric, &usage),
            model.clone(),
            Some(&usage),
            usage.reported_model.as_deref(),
            None,
            Utc::now(),
        )
        .await?
        {
            finalized.push(saved);
        } else if let Some(saved) = db
            .collection::<UsageMeterRow>(USAGE_METER)
            .find_one(doc! {"_id":&row.id,"quantity":{"$ne":bson::Bson::Null}})
            .await?
        {
            finalized.push(saved);
        }
    }
    finalized.sort_by_key(|r| r.quantity.unwrap_or(0) > 0);
    settle_persisted(db, finalized).await
}

pub(super) async fn recover_pending_resale_intents(db: &mongodb::Database) -> AppResult<u64> {
    use super::recovery_batch::{self, Failures};
    let mut failures = Failures::default();
    let components: Vec<bson::Document> = db
        .collection::<bson::Document>(USAGE_METER)
        .find(doc! { "pending_platform_usage": { "$type": "object" } })
        .limit(recovery_batch::limit(SETTLEMENT_INTENT_RECOVERY_BATCH_SIZE))
        .await?
        .try_collect()
        .await?;
    for raw in components {
        if !super::reconcile::continue_reconcile() {
            break;
        }
        failures
            .unit(async {
                let coordinator = recovery_batch::decode(&raw)?;
                let rows = materialize_component_intent(db, &coordinator).await?;
                settle_persisted(db, rows).await
            })
            .await;
    }
    let coordinators: Vec<bson::Document> = db
        .collection::<bson::Document>(USAGE_METER)
        .find(doc! {
            "layer": "platform",
            "pending_resale_quantity": { "$exists": true, "$ne": Bson::Null },
        })
        .limit(recovery_batch::limit(SETTLEMENT_INTENT_RECOVERY_BATCH_SIZE))
        .await?
        .try_collect()
        .await?;

    let mut recovered = 0;
    for raw in coordinators {
        if !super::reconcile::continue_reconcile() {
            break;
        }
        if failures
            .unit(async {
                let coordinator = recovery_batch::decode(&raw)?;
                materialize_pending_resale_intent(db, &coordinator).await
            })
            .await
            .flatten()
            .is_some()
        {
            recovered += 1;
        }
    }

    failures.finish(recovered)
}

pub(super) async fn settle_persisted(
    db: &mongodb::Database,
    finalized_rows: Vec<UsageMeterRow>,
) -> AppResult<()> {
    let mut first_error = None;
    for row in finalized_rows {
        if let Err(error) =
            super::recovery_batch::annotate_waits(reservation::claim_released_and_settle(db, &row))
                .await
        {
            if !super::recovery_batch::is_wait(&error) {
                reservation::record_settlement_failure(db, &row, Utc::now()).await?;
            }
            if first_error
                .as_ref()
                .is_none_or(super::recovery_batch::is_wait)
            {
                first_error = Some(error);
            }
        }
    }
    if let Some(error) = first_error {
        return Err(error);
    }

    Ok(())
}

pub(super) async fn reject_before_send(
    db: &mongodb::Database,
    metered: &MeteredProxyContext,
    reason: &str,
) -> AppResult<()> {
    let Some(ctx) = &metered.route else {
        return Ok(());
    };
    db.collection::<UsageMeterRow>(USAGE_METER)
        .update_many(
            doc! {"billing_request_id": &ctx.billing_request_id, "status": "forwarded",
            "released": false, "quantity": bson::Bson::Null},
            doc! {"$set": {"status": "reserved", "forwarded": false,
            "updated_at": bson::DateTime::from_chrono(Utc::now())}},
        )
        .await?;
    fail(db, metered, reason).await?;
    metered.lease_resolved();
    Ok(())
}

pub async fn fail(
    db: &mongodb::Database,
    metered: &MeteredProxyContext,
    reason: &str,
) -> AppResult<()> {
    let Some(ctx) = &metered.route else {
        return Ok(());
    };

    reservation::release_unforwarded_rows(
        db,
        &ctx.billing_request_id,
        UsageStatus::Failed,
        Some(reason),
    )
    .await?;
    metered.lease_failed_before_send();
    Ok(())
}

pub(super) fn reserved_row(
    ctx: &BillingRouteContext,
    layer: BillingLayer,
    metric: BillingMetric,
    lago_metric_code: String,
    reservation: Option<&BillingReservation>,
    flush_seq: Option<i64>,
) -> UsageMeterRow {
    let now = Utc::now();
    let transaction_id = if layer == BillingLayer::Platform {
        platform_transaction_id(ctx, &lago_metric_code, flush_seq)
    } else {
        transaction_id(&ctx.billing_request_id, layer, flush_seq)
    };
    let layer_reservation = reservation.and_then(|r| {
        r.layers
            .iter()
            .find(|item| item.layer == layer && item.lago_metric_code == lago_metric_code)
    });
    let wallet_id = layer_reservation.and_then(|_| reservation.map(|r| r.wallet_id.clone()));
    let reserved_credits = layer_reservation
        .map(|item| item.reserved_credits)
        .unwrap_or(crate::models::credits::Credits::ZERO);
    let funding = layer_reservation.map(|item| {
        let layer = Some(item);
        UsageFunding {
            reserved_quantity: Some(item.estimated_quantity),
            wallet_only: ctx.model_tariff.is_some()
                && super::amounts::rate_pico(
                    item.credits_per_unit_pico,
                    item.credits_per_unit_micros,
                ) == 0,
            settlement_rate: ctx
                .model_tariff
                .as_ref()
                .map(|_| {
                    crate::models::credits::Credits::from_pico(super::amounts::rate_pico(
                        item.credits_per_unit_pico,
                        item.credits_per_unit_micros,
                    ))
                })
                .transpose()
                .expect("validated tariff rate"),
            tax_accounting: true,
            applied_tax: item.applied_tax.clone(),
            credits_per_unit_pico: item.credits_per_unit_pico,
            credits_per_unit_micros: layer
                .map(|item| item.credits_per_unit_micros)
                .unwrap_or_default(),
            allowance_reservations: layer
                .map(|item| item.allowance_reservations.clone())
                .unwrap_or_default(),
            grant_reservations: layer
                .map(|item| item.grant_reservations.clone())
                .unwrap_or_default(),
            ..Default::default()
        }
    });
    // Only the primary row is repriced by an operation; components keep theirs.
    let operation = (layer == BillingLayer::Platform
        && lago_metric_code == ctx.platform_lago_metric_code)
        .then(|| ctx.operation.clone())
        .flatten();
    UsageMeterRow {
        model_tariff: ctx.model_tariff.as_ref().and_then(|s| {
            s.tariff()
                .components
                .iter()
                .find(|c| c.lago_metric_code == lago_metric_code)
                .map(|c| {
                    Box::new(crate::models::platform_model_tariff::ModelMeterBinding {
                        evidence: None,
                        evidence_digest: None,
                        tariff_id: s.tariff().id.clone(),
                        public_model: s.tariff().public_model.clone(),
                        max_quantity: ctx.model_component_ceiling(c),
                    })
                })
        }),
        workspace_execution: ctx.workspace.as_ref().map(|p| p.usage()),
        org_channel_guest: ctx.org_channel_guest.as_ref().map(|g| g.usage()),
        transaction_id,
        billing_request_id: ctx.billing_request_id.clone(),
        layer,
        flush_seq,
        billing_owner_id: ctx.billing_owner_id.clone(),
        wallet_id,
        actor_user_id: ctx.actor_user_id.clone(),
        api_key_id: ctx.api_key_id.clone(),
        assistant_source: ctx.assistant_source.clone(),
        turn_usage: ctx.turn_usage.clone(),
        requested_model_label: ctx.requested_model_label.clone(),
        user_service_id: ctx.user_service_id.clone(),
        service_id: ctx
            .catalog_service_id
            .clone()
            .or_else(|| ctx.user_service_id.clone()),
        service_slug: ctx.service_slug.clone(),
        metric,
        lago_metric_code,
        operation,
        credential_class: ctx.credential_class,
        model: ctx
            .model_tariff
            .as_ref()
            .map(|s| s.tariff().public_model.clone()),
        reserved_credits,
        funding,
        pool_attempt: ctx.pool_attempt.clone(),
        machine_usage: ctx.machine_usage.clone(),
        ..new_meter_row(now)
    }
}

pub(super) fn new_meter_row(now: chrono::DateTime<Utc>) -> UsageMeterRow {
    UsageMeterRow {
        id: Uuid::new_v4().to_string(),
        transaction_id: String::new(),
        billing_request_id: String::new(),
        layer: BillingLayer::Platform,
        billing_owner_id: String::new(),
        wallet_id: None,
        actor_user_id: String::new(),
        service_id: None,
        service_slug: None,
        metric: BillingMetric::default(),
        lago_metric_code: String::new(),
        operation: None,
        credential_class: crate::models::usage_meter::CredentialClass::NyxidManagedMaster,
        reserved_credits: crate::models::credits::Credits::ZERO,
        funding: None,
        quantity: None,
        status: UsageStatus::Reserved,
        forwarded: false,
        released: false,
        lago_acked: false,
        attempt: 0,
        settlement_attempts: 0,
        rollup_pending: true,
        created_at: now,
        updated_at: now,
        finalized_at: None,
        stuck_request_exit: None,
        model_tariff: None,
        org_channel_guest: None,
        workspace_execution: None,
        flush_seq: None,
        api_key_id: None,
        turn_usage: None,
        requested_model_label: None,
        assistant_source: None,
        user_service_id: None,
        model: None,
        reported_model: None,
        token_breakdown: None,
        audio_tokens: None,
        image_tokens: None,
        pending_resale_quantity: None,
        pending_platform_usage: None,
        usage_checkpoint: None,
        realtime_session: None,
        pool_attempt: None,
        machine_usage: None,
        settlement_next_retry_at: None,
        expires_at: None,
        last_error: None,
    }
}

async fn insert_reserved_row(
    db: &mongodb::Database,
    ctx: &BillingRouteContext,
    layer: BillingLayer,
    metric: BillingMetric,
    lago_metric_code: String,
    reservation: Option<&BillingReservation>,
    flush_seq: Option<i64>,
) -> AppResult<Option<String>> {
    let row = reserved_row(ctx, layer, metric, lago_metric_code, reservation, flush_seq);

    let inserted = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .insert_one(&row)
        .await
        .map(|_| true)
        .or_else(|error| {
            if is_duplicate_key_error(&error) {
                Ok(false)
            } else {
                Err(error)
            }
        })?;
    Ok(inserted.then_some(row.id))
}

#[allow(clippy::too_many_arguments)]
async fn finalize_layer(
    db: &mongodb::Database,
    billing_request_id: &str,
    layer: BillingLayer,
    quantity: i64,
    model: Option<String>,
    request_usage: Option<&PlatformUsage>,
    reported_model: Option<&str>,
    pending_resale_quantity: Option<i64>,
    finalized_at: chrono::DateTime<Utc>,
) -> AppResult<Option<UsageMeterRow>> {
    finalize_matching(db, doc! { "transaction_id": transaction_id(billing_request_id, layer, None), "status": "forwarded" }, quantity, model, request_usage, reported_model, pending_resale_quantity, finalized_at).await
}

#[allow(clippy::too_many_arguments)]
async fn finalize_matching(
    db: &mongodb::Database,
    filter: bson::Document,
    quantity: i64,
    model: Option<String>,
    // Request-level observability classes, recorded on the primary row only.
    request_usage: Option<&PlatformUsage>,
    // Provider-reported model, recorded on every row of the request so each
    // priced row reports under the same model. Never selects a rate.
    reported_model: Option<&str>,
    pending_resale_quantity: Option<i64>,
    finalized_at: chrono::DateTime<Utc>,
) -> AppResult<Option<UsageMeterRow>> {
    let literal_set = finalization_fields(
        quantity,
        model,
        request_usage,
        reported_model,
        pending_resale_quantity,
        finalized_at,
    );
    let collection = db.collection::<UsageMeterRow>(USAGE_METER);
    let identity: bson::Document = filter
        .iter()
        .filter(|(key, _)| matches!(key.as_str(), "_id" | "transaction_id"))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let claimed = collection
        .find_one_and_update(filter, vec![doc! { "$set": literal_set }])
        .with_options(
            mongodb::options::FindOneAndUpdateOptions::builder()
                .return_document(mongodb::options::ReturnDocument::After)
                .build(),
        )
        .await?;

    let Some(claimed) = claimed else {
        // A recovered terminal decision wins over a paused finalizer. Read its
        // state and stop; never publish the stale caller's quantity afterward.
        let _winner = collection.find_one(identity).await?;
        return Ok(None);
    };

    Ok(Some(claimed))
}

pub(super) fn finalization_fields(
    quantity: i64,
    model: Option<String>,
    request_usage: Option<&PlatformUsage>,
    reported_model: Option<&str>,
    pending_resale_quantity: Option<i64>,
    finalized_at: chrono::DateTime<Utc>,
) -> bson::Document {
    let model_for_row = model.clone();
    let mut set = doc! {
        "status": "finalized",
        "quantity": quantity,
        "released": false,
        "model": model_for_row,
        "updated_at": bson::DateTime::from_chrono(finalized_at),
        "finalized_at": bson::DateTime::from_chrono(finalized_at),
    };
    if let Some(breakdown) = request_usage.and_then(|usage| usage.token_breakdown.as_ref())
        && let Ok(breakdown) = bson::to_bson(breakdown)
    {
        set.insert("token_breakdown", breakdown);
    }
    if let Some(audio) = request_usage.and_then(|usage| usage.audio_tokens.as_ref())
        && let Ok(audio) = bson::to_bson(audio)
    {
        set.insert("audio_tokens", audio);
    }
    if let Some(images) = request_usage.and_then(|usage| usage.image_tokens.as_ref())
        && let Ok(images) = bson::to_bson(images)
    {
        set.insert("image_tokens", images);
    }
    if let Some(model) = reported_model {
        set.insert("reported_model", model);
    }
    if let Some(resale_quantity) = pending_resale_quantity {
        set.insert("pending_resale_quantity", resale_quantity);
    }
    // Known quantity and pool outcome commit in the same claim. Recovery of
    // component/resale intents uses this boundary too; ordinary rows retain
    // their absent/null pool metadata.
    let mut literal_set = bson::Document::new();
    for (key, value) in set {
        literal_set.insert(key, doc! {"$literal":value});
    }
    literal_set.insert(
        "pool_attempt",
        doc! {"$cond":[
            {"$eq":[{"$type":"$pool_attempt"},"object"]},
            {"$mergeObjects":["$pool_attempt",{"outcome":"reported"}]},
            "$pool_attempt"
        ]},
    );
    literal_set
}

pub(super) async fn materialize_pending_resale_intent(
    db: &mongodb::Database,
    coordinator: &UsageMeterRow,
) -> AppResult<Option<UsageMeterRow>> {
    let Some(resale_quantity) = coordinator.pending_resale_quantity else {
        return Ok(None);
    };
    let finalized_at = coordinator.finalized_at.unwrap_or(coordinator.updated_at);
    let materialized = finalize_layer(
        db,
        &coordinator.billing_request_id,
        BillingLayer::Resale,
        resale_quantity,
        coordinator.model.clone(),
        None,
        coordinator.reported_model.as_deref(),
        None,
        finalized_at,
    )
    .await?;
    clear_pending_resale_intent(
        db,
        &coordinator.id,
        &coordinator.billing_request_id,
        resale_quantity,
        coordinator.model.as_deref(),
    )
    .await?;
    Ok(materialized)
}

async fn clear_pending_resale_intent(
    db: &mongodb::Database,
    coordinator_id: &str,
    billing_request_id: &str,
    resale_quantity: i64,
    model: Option<&str>,
) -> AppResult<()> {
    let mut resale_filter = doc! {
        "billing_request_id": billing_request_id,
        "layer": "resale",
        "status": { "$in": ["finalized", "failed", "dead_letter"] },
        "quantity": resale_quantity,
    };
    resale_filter.insert(
        "model",
        model
            .map(|value| Bson::String(value.to_string()))
            .unwrap_or(Bson::Null),
    );
    let resale_materialized = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .count_documents(resale_filter)
        .await?
        > 0;
    if !resale_materialized {
        return Err(AppError::Internal(format!(
            "billing resale settlement intent was not materialized for {billing_request_id}"
        )));
    }

    db.collection::<UsageMeterRow>(USAGE_METER)
        .update_one(
            doc! {
                "_id": coordinator_id,
                "pending_resale_quantity": resale_quantity,
            },
            doc! { "$unset": { "pending_resale_quantity": "" } },
        )
        .await?;
    Ok(())
}

fn platform_transaction_id(
    ctx: &BillingRouteContext,
    code: &str,
    flush_seq: Option<i64>,
) -> String {
    let primary = transaction_id(&ctx.billing_request_id, BillingLayer::Platform, flush_seq);
    if code == ctx.platform_lago_metric_code {
        primary
    } else {
        format!("{primary}:component:{code}")
    }
}

pub(crate) fn transaction_id(
    billing_request_id: &str,
    layer: BillingLayer,
    flush_seq: Option<i64>,
) -> String {
    match flush_seq {
        Some(seq) => format!(
            "{}:{}:{}",
            billing_request_id,
            layer.as_transaction_suffix(),
            seq
        ),
        None => format!("{}:{}", billing_request_id, layer.as_transaction_suffix()),
    }
}

pub(crate) fn platform_metric_code(metric: BillingMetric) -> &'static str {
    match metric {
        BillingMetric::Requests => PLATFORM_REQUESTS_METRIC_CODE,
        BillingMetric::Bytes => PLATFORM_BYTES_METRIC_CODE,
        BillingMetric::Tokens => PLATFORM_TOKENS_METRIC_CODE,
        BillingMetric::InputTokens => "platform_input_tokens",
        BillingMetric::OutputTokens => "platform_output_tokens",
        BillingMetric::CacheReadTokens => "platform_cache_read_tokens",
        BillingMetric::CacheWriteTokens => "platform_cache_write_tokens",
        BillingMetric::ReasoningTokens => "platform_reasoning_tokens",
        BillingMetric::ImageInputTokens => "platform_image_input_tokens",
        BillingMetric::ImageOutputTokens => "platform_image_output_tokens",
        BillingMetric::AudioInputTokens => "platform_audio_input_tokens",
        BillingMetric::AudioOutputTokens => "platform_audio_output_tokens",
        BillingMetric::Images => "platform_images",
        BillingMetric::VoiceSeconds => "platform_voice_seconds",
        BillingMetric::MachineRunningSeconds => "remote_machine_running_seconds",
        BillingMetric::SandboxCpuMillisSeconds => "cma_sandbox_cpu_millis_seconds",
        BillingMetric::SandboxMemoryMibSeconds => "cma_sandbox_memory_mib_seconds",
        BillingMetric::SandboxDiskGibSeconds => "cma_sandbox_disk_gib_seconds",
    }
}

pub(super) fn platform_quantity(metric: BillingMetric, usage: &PlatformUsage) -> i64 {
    match metric {
        BillingMetric::Bytes => usage.bytes.max(0),
        BillingMetric::Requests => usage.requests.max(0),
        BillingMetric::Tokens => usage.tokens.max(0),
        BillingMetric::InputTokens => usage.input_tokens.max(0),
        BillingMetric::OutputTokens => usage.output_tokens.max(0),
        BillingMetric::CacheReadTokens => usage.cache_read_tokens.max(0),
        BillingMetric::CacheWriteTokens => usage.cache_write_tokens.max(0),
        BillingMetric::Images => usage.images.max(0),
        BillingMetric::VoiceSeconds => usage.voice_seconds.max(0),
        // Machine runtime is measured by its evidence-bound interval path.
        BillingMetric::ReasoningTokens
        | BillingMetric::ImageInputTokens
        | BillingMetric::ImageOutputTokens
        | BillingMetric::AudioInputTokens
        | BillingMetric::AudioOutputTokens
        | BillingMetric::MachineRunningSeconds
        | BillingMetric::SandboxCpuMillisSeconds
        | BillingMetric::SandboxMemoryMibSeconds
        | BillingMetric::SandboxDiskGibSeconds => 0,
    }
}

fn is_duplicate_key_error(error: &mongodb::error::Error) -> bool {
    error
        .to_string()
        .to_ascii_lowercase()
        .contains("duplicate key")
}

/// Settle admitted carrier usage from persisted rates/funding after credentials,
/// ACLs or catalog prices change. This never opens another reservation.
pub(crate) async fn settle_channel_admission(
    db: &mongodb::Database,
    request_id: &str,
    actor: &str,
    usage: PlatformUsage,
) -> AppResult<()> {
    let rows:Vec<UsageMeterRow>=db.collection::<UsageMeterRow>(USAGE_METER).find(doc!{"billing_request_id":request_id,"actor_user_id":actor,"layer":"platform","forwarded":true}).await?.try_collect().await?;
    let mut finalized = Vec::new();
    for row in rows {
        if let Some(saved) = finalize_matching(
            db,
            doc! {"_id":&row.id,"status":"forwarded"},
            platform_quantity(row.metric, &usage),
            None,
            Some(&usage),
            usage.reported_model.as_deref(),
            None,
            Utc::now(),
        )
        .await?
        {
            finalized.push(saved);
        } else if let Some(saved) = db
            .collection::<UsageMeterRow>(USAGE_METER)
            .find_one(doc! {"_id":&row.id,"quantity":{"$ne":bson::Bson::Null}})
            .await?
        {
            finalized.push(saved);
        }
    }
    settle_persisted(db, finalized).await
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use futures::TryStreamExt;
    use mongodb::bson::doc;
    use mongodb::options::IndexOptions;
    use uuid::Uuid;

    use crate::models::billing_rate_cache::BillingRateCache;
    use crate::models::billing_wallet::{BillingWallet, CollectionState, PlanKind};
    use crate::models::service_billing::{BillingMetric, PlatformUsage, ServiceBilling};
    use crate::models::usage_meter::{BillingLayer, CredentialClass, UsageMeterRow, UsageStatus};
    use crate::services::billing::meter::{
        PLATFORM_TOKENS_METRIC_CODE, mark_forwarded, open, settle,
    };
    use crate::services::billing::reservation::BillingReservation;
    use crate::services::billing::route_context::{BillingRouteContext, NodeIntent};
    use crate::services::billing::route_inventory::BillingIngress;
    use crate::test_utils::connect_test_database;

    #[tokio::test]
    async fn credential_restriction_meters_every_class_and_charges_only_eligible_ones() {
        let db = connect_test_database("meter_credential_sources")
            .await
            .expect("MongoDB required");
        create_usage_transaction_index(&db).await;
        insert_rate(&db, "platform_requests", 5).await;
        for restricted in [false, true] {
            for (class, nyxid_supplied) in [
                (CredentialClass::NyxidManagedMaster, true),
                (CredentialClass::NyxidPlatformOauthApp, true),
                (CredentialClass::UserOwned, false),
                (CredentialClass::AgentOverrideUserOwned, false),
                (CredentialClass::NodeManaged, false),
                (CredentialClass::NoAuth, false),
            ] {
                let id = format!("{class:?}-{restricted}");
                insert_wallet(&db, &id, 10, 0).await;
                let billing = ServiceBilling {
                    platform_billable: true,
                    platform_charge_nyxid_credentials_only: restricted,
                    ..Default::default()
                };
                let ctx = BillingRouteContext::new(
                    BillingIngress::Proxy,
                    id.clone(),
                    id.clone(),
                    "actor".into(),
                    None,
                    Some("service".into()),
                    Some("catalog".into()),
                    Some("api-twitter".into()),
                    NodeIntent::Direct,
                    "bearer".into(),
                    class,
                    BillingMetric::Requests,
                    Some(&billing),
                    true,
                );
                let should_charge = !restricted || nyxid_supplied;
                assert_eq!(ctx.service_platform_billable, should_charge);
                let platform_billable = ctx.service_platform_billable;
                let ctx = ctx.with_platform_metering(platform_billable);
                let reservation = if should_charge {
                    crate::services::billing::reservation::try_reserve_prepaid(
                        &db,
                        &id,
                        crate::models::credits::Credits::from_whole(5),
                    )
                    .await
                    .unwrap()
                    .expect("reserved");
                    Some(BillingReservation {
                        owner_id: id.clone(),
                        wallet_id: format!("wallet-{id}"),
                        total_reserved_credits: crate::models::credits::Credits::from_whole(5),
                        layers: vec![crate::services::billing::reservation::LayerReservation {
                            country_tax_required: false,
                            metric: ctx.platform_metric,
                            lago_metric_code: ctx.platform_lago_metric_code.clone(),
                            layer: BillingLayer::Platform,
                            estimated_quantity: 1,
                            credits_per_unit_micros: 5_000_000,
                            credits_per_unit_pico: None,
                            reserved_credits: crate::models::credits::Credits::from_whole(5),
                            allowance_reservations: Vec::new(),
                            grant_reservations: Vec::new(),
                            tax_cache_ttl_secs: 900,
                            applied_tax: Some(crate::services::billing::taxes::zero_snapshot()),
                        }],
                    })
                } else {
                    // Even an unavailable billing provider cannot gate free BYO traffic.
                    crate::services::billing::reservation::gate_and_reserve(
                        &db, None, &ctx, true, 900,
                    )
                    .await
                    .expect("free requests bypass the spend gate")
                };
                let metered = open(&db, &ctx, reservation.as_ref()).await.unwrap();
                mark_forwarded(&db, &metered).await.unwrap();
                settle(&db, &metered, PlatformUsage::single_request(42), None, None)
                    .await
                    .unwrap();
                settle(&db, &metered, PlatformUsage::single_request(42), None, None)
                    .await
                    .unwrap();
                let rows: Vec<UsageMeterRow> = db
                    .collection(crate::models::usage_meter::COLLECTION_NAME)
                    .find(doc! { "billing_request_id": &id })
                    .await
                    .unwrap()
                    .try_collect()
                    .await
                    .unwrap();
                assert_eq!(
                    rows.len(),
                    1,
                    "OAuth app credentials never create resale rows"
                );
                let row = &rows[0];
                assert_eq!(row.layer, BillingLayer::Platform);
                assert_eq!(row.credential_class, class);
                assert_eq!(row.quantity, Some(1));
                assert_eq!(row.status, UsageStatus::Finalized);
                assert_eq!(row.wallet_id.is_some(), should_charge);
                let wallet = db
                    .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
                    .find_one(doc! { "owner_id": &id })
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    wallet.reserved_credits,
                    crate::models::credits::Credits::from_whole(0)
                );
                assert_eq!(
                    wallet.pending_lago_debits,
                    crate::models::credits::Credits::from_whole(if should_charge { 5 } else { 0 })
                );
            }
        }
    }

    #[tokio::test]
    async fn ledger_open_mark_and_settle_are_durable_and_idempotent() {
        let Some(db) = connect_test_database("usage_meter_ledger").await else {
            return;
        };
        db.collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .create_index(
                mongodb::IndexModel::builder()
                    .keys(doc! { "transaction_id": 1 })
                    .options(IndexOptions::builder().unique(true).build())
                    .build(),
            )
            .await
            .expect("create transaction id index");

        let billing = ServiceBilling {
            managed_execution: None,
            platform_billable: true,
            platform_charge_nyxid_credentials_only: false,
            platform_metric: None,
            platform_pricing: None,
            platform_pricing_cleanup_metric_code: None,
            byok_pricing: None,
            platform_key_pricing: None,
            byok_pricing_cleanup_metric_code: None,
            platform_key_pricing_cleanup_metric_code: None,
            component_cleanup_metric_codes: Vec::new(),
            resale_billable: true,
            resale_metric: BillingMetric::Tokens,
            lago_resale_metric_code: Some("resale_tokens".to_string()),
        };
        let ctx = BillingRouteContext::new(
            BillingIngress::Proxy,
            "billing-request-1".to_string(),
            "owner-1".to_string(),
            "actor-1".to_string(),
            Some("api-key-1".to_string()),
            Some("user-service-1".to_string()),
            Some("catalog-1".to_string()),
            Some("llm-test".to_string()),
            NodeIntent::Direct,
            "bearer".to_string(),
            CredentialClass::NyxidManagedMaster,
            BillingMetric::Bytes,
            Some(&billing),
            true,
        )
        .with_platform_metering(true);

        let metered = open(&db, &ctx, None).await.expect("open meter");
        open(&db, &ctx, None).await.expect("idempotent open");
        mark_forwarded(&db, &metered).await.expect("mark forwarded");
        settle(
            &db,
            &metered,
            PlatformUsage::single_request(42),
            Some(crate::models::service_billing::ResaleUsage {
                metric: BillingMetric::Tokens,
                quantity: 17,
            }),
            Some("test-model".to_string()),
        )
        .await
        .expect("settle");

        let rows: Vec<UsageMeterRow> = db
            .collection(crate::models::usage_meter::COLLECTION_NAME)
            .find(doc! { "billing_request_id": "billing-request-1" })
            .await
            .expect("find rows")
            .try_collect()
            .await
            .expect("collect rows");

        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(
            |row| row.user_service_id.as_deref() == Some("user-service-1")
                && row.service_id.as_deref() == Some("catalog-1")
        ));
        assert!(rows.iter().any(|row| {
            row.layer == BillingLayer::Platform
                && row.transaction_id == "billing-request-1:platform"
                && row.metric == BillingMetric::Bytes
                && row.quantity == Some(42)
                && row.status == UsageStatus::Finalized
                && row.forwarded
        }));
        assert!(rows.iter().any(|row| {
            row.layer == BillingLayer::Resale
                && row.transaction_id == "billing-request-1:resale"
                && row.metric == BillingMetric::Tokens
                && row.quantity == Some(17)
                && row.credential_class == CredentialClass::NyxidManagedMaster
        }));
    }

    #[tokio::test]
    async fn platform_tokens_settle_as_token_quantity() {
        let Some(db) = connect_test_database("usage_meter_platform_tokens").await else {
            return;
        };
        create_usage_transaction_index(&db).await;

        let ctx = BillingRouteContext::new(
            BillingIngress::LlmProvider,
            "billing-token-request-1".to_string(),
            "owner-1".to_string(),
            "actor-1".to_string(),
            None,
            Some("user-service-1".to_string()),
            Some("catalog-1".to_string()),
            Some("llm-openai".to_string()),
            NodeIntent::Direct,
            "bearer".to_string(),
            CredentialClass::UserOwned,
            BillingMetric::Tokens,
            None::<&ServiceBilling>,
            false,
        )
        .with_platform_metering(true);

        let metered = open(&db, &ctx, None).await.expect("open token meter");
        mark_forwarded(&db, &metered).await.expect("mark forwarded");
        settle(
            &db,
            &metered,
            PlatformUsage::llm_completion(128, 37),
            None,
            Some("gpt-test".to_string()),
        )
        .await
        .expect("settle tokens");

        let row = db
            .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .find_one(doc! { "billing_request_id": "billing-token-request-1" })
            .await
            .expect("find row")
            .expect("row exists");

        assert_eq!(row.layer, BillingLayer::Platform);
        assert_eq!(row.metric, BillingMetric::Tokens);
        assert_eq!(row.lago_metric_code, PLATFORM_TOKENS_METRIC_CODE);
        assert_eq!(row.quantity, Some(37));
        assert_eq!(row.status, UsageStatus::Finalized);
    }

    #[test]
    fn transaction_id_is_per_layer_and_flush() {
        assert_eq!(
            super::transaction_id("req", BillingLayer::Platform, None),
            "req:platform"
        );
        assert_eq!(
            super::transaction_id("req", BillingLayer::Resale, None),
            "req:resale"
        );
        assert_eq!(
            super::transaction_id("req", BillingLayer::Platform, Some(7)),
            "req:platform:7"
        );
    }

    #[tokio::test]
    async fn settle_moves_wallet_once_and_blocks_double_spend_before_lago_sync() {
        let Some(db) = connect_test_database("billing_settle_wallet_once").await else {
            return;
        };
        create_usage_transaction_index(&db).await;
        insert_rate(&db, "platform_requests", 5).await;
        let owner_id = "owner-wallet-settle";
        insert_wallet(&db, owner_id, 10, 5).await;

        let ctx = platform_context("billing-wallet-1", owner_id);
        let reservation = BillingReservation {
            owner_id: owner_id.to_string(),
            wallet_id: "wallet-owner-wallet-settle".to_string(),
            total_reserved_credits: crate::models::credits::Credits::from_whole(5),
            layers: vec![crate::services::billing::reservation::LayerReservation {
                country_tax_required: false,
                metric: ctx.platform_metric,
                lago_metric_code: ctx.platform_lago_metric_code.clone(),
                layer: BillingLayer::Platform,
                estimated_quantity: 1,
                credits_per_unit_micros: 5_000_000,
                credits_per_unit_pico: None,
                reserved_credits: crate::models::credits::Credits::from_whole(5),
                allowance_reservations: Vec::new(),
                grant_reservations: Vec::new(),
                tax_cache_ttl_secs: 900,
                applied_tax: Some(crate::services::billing::taxes::zero_snapshot()),
            }],
        };
        crate::services::billing::reservation::try_reserve_prepaid(
            &db,
            owner_id,
            crate::models::credits::Credits::from_whole(5),
        )
        .await
        .expect("reserve")
        .expect("reserved");

        let metered = open(&db, &ctx, Some(&reservation)).await.expect("open");
        mark_forwarded(&db, &metered).await.expect("mark forwarded");
        settle(&db, &metered, PlatformUsage::single_request(1), None, None)
            .await
            .expect("settle first time");
        settle(&db, &metered, PlatformUsage::single_request(1), None, None)
            .await
            .expect("settle replay");

        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": owner_id })
            .await
            .expect("find wallet")
            .expect("wallet exists");
        assert_eq!(
            wallet.reserved_credits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert_eq!(
            wallet.pending_lago_debits,
            crate::models::credits::Credits::from_whole(5)
        );
        assert_eq!(
            wallet.available_credits().unwrap(),
            crate::models::credits::Credits::from_whole(5)
        );

        let second_reservation = crate::services::billing::reservation::try_reserve_prepaid(
            &db,
            owner_id,
            crate::models::credits::Credits::from_whole(6),
        )
        .await
        .expect("second reserve query");
        assert!(
            second_reservation.is_none(),
            "pending_lago_debits must reduce availability before Lago sync"
        );
    }

    #[tokio::test]
    async fn persisted_settlement_intent_recovers_when_live_apply_never_starts() {
        let Some(db) = connect_test_database("billing_settle_pre_detachment_intent").await else {
            return;
        };
        create_usage_transaction_index(&db).await;
        let owner_id = "owner-pre-detachment-intent";
        insert_wallet(&db, owner_id, 10, 0).await;
        crate::services::billing::reservation::try_reserve_prepaid(
            &db,
            owner_id,
            crate::models::credits::Credits::from_whole(5),
        )
        .await
        .expect("reserve")
        .expect("reserved");

        let ctx = platform_context("billing-pre-detachment-intent", owner_id);
        let reservation = BillingReservation {
            owner_id: owner_id.to_string(),
            wallet_id: format!("wallet-{owner_id}"),
            total_reserved_credits: crate::models::credits::Credits::from_whole(5),
            layers: vec![crate::services::billing::reservation::LayerReservation {
                country_tax_required: false,
                metric: ctx.platform_metric,
                lago_metric_code: ctx.platform_lago_metric_code.clone(),
                layer: BillingLayer::Platform,
                estimated_quantity: 1,
                credits_per_unit_micros: 5_000_000,
                credits_per_unit_pico: None,
                reserved_credits: crate::models::credits::Credits::from_whole(5),
                allowance_reservations: Vec::new(),
                grant_reservations: Vec::new(),
                tax_cache_ttl_secs: 900,
                applied_tax: Some(crate::services::billing::taxes::zero_snapshot()),
            }],
        };
        let metered = open(&db, &ctx, Some(&reservation)).await.expect("open");
        mark_forwarded(&db, &metered).await.expect("mark forwarded");

        let persisted = super::persist_settlement_intent(
            &db,
            &metered,
            PlatformUsage::single_request(1),
            None,
            Some("model-before-detach".to_string()),
        )
        .await
        .expect("persist settlement intent");
        assert_eq!(persisted.len(), 1);

        let row = db
            .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .find_one(doc! { "billing_request_id": "billing-pre-detachment-intent" })
            .await
            .expect("find persisted row")
            .expect("persisted row exists");
        assert_eq!(row.status, UsageStatus::Finalized);
        assert_eq!(row.quantity, Some(1));
        assert_eq!(row.model.as_deref(), Some("model-before-detach"));
        assert!(!row.released);

        let recovered = crate::services::billing::reservation::recover_retryable_settlements_at(
            &db,
            row.finalized_at.expect("finalized deadline") + chrono::Duration::seconds(31),
        )
        .await
        .expect("recover persisted settlement intent");
        assert_eq!(recovered.recovered, 1);

        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": owner_id })
            .await
            .expect("find wallet")
            .expect("wallet exists");
        assert_eq!(
            wallet.reserved_credits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert_eq!(
            wallet.pending_lago_debits,
            crate::models::credits::Credits::from_whole(5)
        );
    }

    #[tokio::test]
    async fn pending_resale_intent_recovers_a_crash_between_layer_writes() {
        let Some(db) = connect_test_database("billing_settle_multi_layer_intent").await else {
            return;
        };
        create_usage_transaction_index(&db).await;
        let billing = ServiceBilling {
            managed_execution: None,
            platform_billable: true,
            platform_charge_nyxid_credentials_only: false,
            platform_metric: None,
            platform_pricing: None,
            platform_pricing_cleanup_metric_code: None,
            byok_pricing: None,
            platform_key_pricing: None,
            byok_pricing_cleanup_metric_code: None,
            platform_key_pricing_cleanup_metric_code: None,
            component_cleanup_metric_codes: Vec::new(),
            resale_billable: true,
            resale_metric: BillingMetric::Tokens,
            lago_resale_metric_code: Some("resale_tokens".to_string()),
        };
        let ctx = BillingRouteContext::new(
            BillingIngress::Proxy,
            "billing-multi-layer-intent".to_string(),
            "owner-multi-layer-intent".to_string(),
            "actor-1".to_string(),
            None,
            Some("user-service-1".to_string()),
            Some("catalog-1".to_string()),
            Some("llm-test".to_string()),
            NodeIntent::Direct,
            "bearer".to_string(),
            CredentialClass::NyxidManagedMaster,
            BillingMetric::Bytes,
            Some(&billing),
            true,
        )
        .with_platform_metering(true);
        let metered = open(&db, &ctx, None).await.expect("open meter");
        mark_forwarded(&db, &metered).await.expect("mark forwarded");
        let finalized_at = Utc::now();

        // Simulate process loss after the atomic coordinator write and before
        // the resale row is materialized.
        let platform = super::finalize_layer(
            &db,
            &ctx.billing_request_id,
            BillingLayer::Platform,
            42,
            Some("model-before-detach".to_string()),
            None,
            Some("reported-before-detach"),
            Some(17),
            finalized_at,
        )
        .await
        .expect("persist complete multi-layer intent")
        .expect("platform coordinator claimed");
        assert_eq!(platform.quantity, Some(42));
        assert_eq!(platform.pending_resale_quantity, Some(17));

        let collection =
            db.collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME);
        let resale_before = collection
            .find_one(doc! {
                "billing_request_id": &ctx.billing_request_id,
                "layer": "resale",
            })
            .await
            .expect("find resale row")
            .expect("resale row exists");
        assert_eq!(resale_before.quantity, None);

        let recovered = crate::services::billing::reservation::recover_retryable_settlements_at(
            &db,
            finalized_at + chrono::Duration::seconds(31),
        )
        .await
        .expect("recover multi-layer settlement intent");
        assert_eq!(recovered.recovered, 2);

        let rows: Vec<UsageMeterRow> = collection
            .find(doc! { "billing_request_id": &ctx.billing_request_id })
            .await
            .expect("find recovered rows")
            .try_collect()
            .await
            .expect("collect recovered rows");
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.released));
        assert!(rows.iter().any(|row| {
            row.layer == BillingLayer::Platform
                && row.quantity == Some(42)
                && row.pending_resale_quantity.is_none()
        }));
        assert!(rows.iter().any(|row| {
            row.layer == BillingLayer::Resale
                && row.quantity == Some(17)
                && row.model.as_deref() == Some("model-before-detach")
                && row.reported_model.as_deref() == Some("reported-before-detach")
        }));
    }

    #[tokio::test]
    async fn recovery_after_settle_debit_gap_does_not_debit_wallet_twice() {
        let Some(db) = connect_test_database("billing_settle_recovery_overlap").await else {
            return;
        };
        create_usage_transaction_index(&db).await;
        insert_rate(&db, "platform_requests", 5).await;
        let owner_id = "owner-wallet-recovery";
        insert_wallet(&db, owner_id, 10, 0).await;

        let ctx = platform_context("billing-wallet-recovery", owner_id);
        let reservation = BillingReservation {
            owner_id: owner_id.to_string(),
            wallet_id: "wallet-owner-wallet-recovery".to_string(),
            total_reserved_credits: crate::models::credits::Credits::from_whole(5),
            layers: vec![crate::services::billing::reservation::LayerReservation {
                country_tax_required: false,
                metric: ctx.platform_metric,
                lago_metric_code: ctx.platform_lago_metric_code.clone(),
                layer: BillingLayer::Platform,
                estimated_quantity: 1,
                credits_per_unit_micros: 5_000_000,
                credits_per_unit_pico: None,
                reserved_credits: crate::models::credits::Credits::from_whole(5),
                allowance_reservations: Vec::new(),
                grant_reservations: Vec::new(),
                tax_cache_ttl_secs: 900,
                applied_tax: Some(crate::services::billing::taxes::zero_snapshot()),
            }],
        };
        crate::services::billing::reservation::try_reserve_prepaid(
            &db,
            owner_id,
            crate::models::credits::Credits::from_whole(5),
        )
        .await
        .expect("reserve")
        .expect("reserved");

        let metered = open(&db, &ctx, Some(&reservation)).await.expect("open");
        mark_forwarded(&db, &metered).await.expect("mark forwarded");
        settle(&db, &metered, PlatformUsage::single_request(1), None, None)
            .await
            .expect("settle");

        let settled_row = db
            .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .find_one(doc! { "billing_request_id": "billing-wallet-recovery" })
            .await
            .expect("find settled row")
            .expect("row exists");
        db.collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .update_one(
                doc! { "_id": &settled_row.id },
                doc! {
                    "$set": {
                        "released": false,
                        "updated_at": mongodb::bson::DateTime::from_chrono(Utc::now()),
                    }
                },
            )
            .await
            .expect("simulate missing release marker after wallet debit");
        db.collection::<mongodb::bson::Document>(crate::models::billing_wallet::COLLECTION_NAME)
            .update_one(
                doc! { "owner_id": owner_id },
                doc! {
                    "$set": {
                        "active_settlement": {
                            "row_id": &settled_row.id,
                            "reserved_credits": 5_i64,
                            "actual_credits": 5_i64,
                            "applied": true,
                            "updated_at": mongodb::bson::DateTime::from_chrono(Utc::now()),
                        },
                        "updated_at": mongodb::bson::DateTime::from_chrono(Utc::now()),
                    }
                },
            )
            .await
            .expect("simulate applied bounded settlement lock");

        let recovered = crate::services::billing::reservation::recover_retryable_settlements_at(
            &db,
            Utc::now() + chrono::Duration::seconds(31),
        )
        .await
        .expect("recover unreleased");
        assert_eq!(recovered.recovered, 1);

        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": owner_id })
            .await
            .expect("find wallet")
            .expect("wallet exists");
        let wallet_doc = db
            .collection::<mongodb::bson::Document>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": owner_id })
            .await
            .expect("find wallet document")
            .expect("wallet document exists");
        let row = db
            .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .find_one(doc! { "billing_request_id": "billing-wallet-recovery" })
            .await
            .expect("find row")
            .expect("row exists");

        assert_eq!(
            wallet.reserved_credits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert_eq!(
            wallet.pending_lago_debits,
            crate::models::credits::Credits::from_whole(5)
        );
        assert!(!wallet_doc.contains_key("active_settlement"));
        assert!(!wallet_doc.contains_key("settled_usage_row_ids"));
        assert!(row.released);
    }

    #[tokio::test]
    async fn fail_releases_only_never_forwarded_wallet_hold() {
        let Some(db) = connect_test_database("billing_fail_releases_hold").await else {
            return;
        };
        create_usage_transaction_index(&db).await;
        let owner_id = "owner-fail-release";
        insert_wallet(&db, owner_id, 10, 0).await;

        let ctx = platform_context("billing-wallet-fail", owner_id);
        let reservation = BillingReservation {
            owner_id: owner_id.to_string(),
            wallet_id: "wallet-owner-fail-release".to_string(),
            total_reserved_credits: crate::models::credits::Credits::from_whole(4),
            layers: vec![crate::services::billing::reservation::LayerReservation {
                country_tax_required: false,
                metric: ctx.platform_metric,
                lago_metric_code: ctx.platform_lago_metric_code.clone(),
                layer: BillingLayer::Platform,
                estimated_quantity: 1,
                credits_per_unit_micros: 4_000_000,
                credits_per_unit_pico: None,
                reserved_credits: crate::models::credits::Credits::from_whole(4),
                allowance_reservations: Vec::new(),
                grant_reservations: Vec::new(),
                tax_cache_ttl_secs: 900,
                applied_tax: Some(crate::services::billing::taxes::zero_snapshot()),
            }],
        };
        crate::services::billing::reservation::try_reserve_prepaid(
            &db,
            owner_id,
            crate::models::credits::Credits::from_whole(4),
        )
        .await
        .expect("reserve")
        .expect("reserved");

        let metered = open(&db, &ctx, Some(&reservation)).await.expect("open");
        super::fail(&db, &metered, "before send")
            .await
            .expect("fail");

        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": owner_id })
            .await
            .expect("find wallet")
            .expect("wallet exists");
        let row = db
            .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .find_one(doc! { "billing_request_id": "billing-wallet-fail" })
            .await
            .expect("find row")
            .expect("row exists");

        assert_eq!(
            wallet.reserved_credits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert_eq!(
            wallet.pending_lago_debits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert_eq!(row.status, UsageStatus::Failed);
        assert!(row.released);
    }

    /// ChronoAIProject/NyxID#1023 — the settle path and the reconciler's
    /// `recover_retryable_settlements` sweep can race the SAME finalized row
    /// while it sits in the gap state `{status:finalized, released:false,
    /// wallet_id:set}`. The wallet debit MUST be atomic with the `released`
    /// transition, so the customer is charged exactly once no matter how many
    /// settle replays or recovery sweeps touch the row concurrently.
    ///
    /// This drives `settle` to produce the gap state, then runs the settle
    /// path's `claim_released_and_settle` AND `recover_retryable_settlements`
    /// concurrently against that row, and asserts a single debit
    /// (`reserved_credits` lands at 0, never negative; `pending_lago_debits`
    /// is the single-debit amount, never doubled).
    #[tokio::test]
    async fn settle_and_recovery_sweep_debit_wallet_exactly_once() {
        let Some(db) = connect_test_database("billing_settle_recovery_once").await else {
            return;
        };
        create_usage_transaction_index(&db).await;
        // rate = 5 credits/unit, reserve 5; a single debit moves
        // reserved_credits 5 -> 0 and pending_lago_debits 0 -> 5. A double
        // debit would drive reserved_credits to -5 and pending_lago_debits to
        // 10, so the assertions below catch the #1023 regression directly.
        insert_rate(&db, "platform_requests", 5).await;
        let owner_id = "owner-1023-race";
        insert_wallet(&db, owner_id, 10, 0).await;

        let ctx = platform_context("billing-1023", owner_id);
        let reservation = BillingReservation {
            owner_id: owner_id.to_string(),
            wallet_id: format!("wallet-{owner_id}"),
            total_reserved_credits: crate::models::credits::Credits::from_whole(5),
            layers: vec![crate::services::billing::reservation::LayerReservation {
                country_tax_required: false,
                metric: ctx.platform_metric,
                lago_metric_code: ctx.platform_lago_metric_code.clone(),
                layer: BillingLayer::Platform,
                estimated_quantity: 1,
                credits_per_unit_micros: 5_000_000,
                credits_per_unit_pico: None,
                reserved_credits: crate::models::credits::Credits::from_whole(5),
                allowance_reservations: Vec::new(),
                grant_reservations: Vec::new(),
                tax_cache_ttl_secs: 900,
                applied_tax: Some(crate::services::billing::taxes::zero_snapshot()),
            }],
        };
        crate::services::billing::reservation::try_reserve_prepaid(
            &db,
            owner_id,
            crate::models::credits::Credits::from_whole(5),
        )
        .await
        .expect("reserve")
        .expect("reserved");

        let metered = open(&db, &ctx, Some(&reservation)).await.expect("open");
        mark_forwarded(&db, &metered).await.expect("mark forwarded");

        // Put the row into the exact gap state the bug exploits: finalized,
        // wallet still attached, but NOT yet released — i.e. a crash or pause
        // landed between `finalize_layer`'s finalize claim and its release.
        let collection =
            db.collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME);
        collection
            .update_one(
                doc! { "billing_request_id": "billing-1023" },
                doc! {
                    "$set": {
                        "status": "finalized",
                        "forwarded": true,
                        "released": false,
                        "quantity": 1_i64,
                    }
                },
            )
            .await
            .expect("force gap state");

        let gap_row = collection
            .find_one(doc! { "billing_request_id": "billing-1023" })
            .await
            .expect("find gap row")
            .expect("gap row exists");
        assert_eq!(gap_row.status, UsageStatus::Finalized);
        assert!(!gap_row.released);
        assert!(gap_row.wallet_id.is_some());

        // Race the settle path's atomic claim+debit against the reconciler
        // recovery sweep. Exactly one of them must win the released CAS and
        // perform the single debit; the other must observe `released:true` and
        // debit nothing.
        let settle_db = db.clone();
        let settle_row = gap_row.clone();
        let settle_task = tokio::spawn(async move {
            crate::services::billing::reservation::claim_released_and_settle(
                &settle_db,
                &settle_row,
            )
            .await
            .expect("settle claim")
        });
        let recover_db = db.clone();
        let recover_task = tokio::spawn(async move {
            crate::services::billing::reservation::recover_retryable_settlements_at(
                &recover_db,
                Utc::now() + chrono::Duration::seconds(31),
            )
            .await
            .expect("recovery sweep")
            .recovered
        });
        let settled_won = settle_task.await.expect("settle join");
        let recovered = recover_task.await.expect("recover join");

        // Run both a second time to prove idempotency under retry: neither a
        // settle replay nor a later sweep re-debits an already-released row.
        let settled_again =
            crate::services::billing::reservation::claim_released_and_settle(&db, &gap_row)
                .await
                .expect("settle replay");
        let recovered_again =
            crate::services::billing::reservation::recover_retryable_settlements_at(
                &db,
                Utc::now() + chrono::Duration::seconds(31),
            )
            .await
            .expect("recovery replay")
            .recovered;

        // Exactly one debit total across all four attempts.
        let winners = usize::from(settled_won) + recovered as usize + usize::from(settled_again);
        assert_eq!(
            winners, 1,
            "exactly one of (settle, recovery, settle-replay) may debit the row"
        );
        assert_eq!(recovered_again, 0, "released row is never re-recovered");

        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": owner_id })
            .await
            .expect("find wallet")
            .expect("wallet exists");
        assert_eq!(
            wallet.reserved_credits,
            crate::models::credits::Credits::from_whole(0),
            "reserved_credits must not go negative (double-debit guard)"
        );
        assert_eq!(
            wallet.pending_lago_debits,
            crate::models::credits::Credits::from_whole(5),
            "wallet must be debited exactly once, never twice"
        );

        let final_row = db
            .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .find_one(doc! { "billing_request_id": "billing-1023" })
            .await
            .expect("find final row")
            .expect("row exists");
        assert!(final_row.released, "row must end released exactly once");
        assert_eq!(final_row.status, UsageStatus::Finalized);
    }

    /// A settlement first-apply appends exactly one tamper-evident ledger
    /// entry; replays append nothing, and the resulting chain verifies.
    #[tokio::test]
    async fn settle_first_apply_appends_exactly_one_ledger_entry() {
        let Some(db) = connect_test_database("billing_ledger_settle_hook").await else {
            return;
        };
        crate::services::billing::ledger::init_billing_ledger_hmac_key(zeroize::Zeroizing::new(
            crate::services::billing::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
        ));
        create_usage_transaction_index(&db).await;
        insert_rate(&db, "platform_requests", 5).await;
        let owner_id = "owner-ledger-hook";
        insert_wallet(&db, owner_id, 10, 0).await;
        crate::services::billing::reservation::try_reserve_prepaid(
            &db,
            owner_id,
            crate::models::credits::Credits::from_whole(5),
        )
        .await
        .expect("reserve")
        .expect("reserved");

        let ctx = platform_context("billing-ledger-hook", owner_id);
        let reservation = BillingReservation {
            owner_id: owner_id.to_string(),
            wallet_id: format!("wallet-{owner_id}"),
            total_reserved_credits: crate::models::credits::Credits::from_whole(5),
            layers: vec![crate::services::billing::reservation::LayerReservation {
                country_tax_required: false,
                metric: ctx.platform_metric,
                lago_metric_code: ctx.platform_lago_metric_code.clone(),
                layer: BillingLayer::Platform,
                estimated_quantity: 1,
                credits_per_unit_micros: 5_000_000,
                credits_per_unit_pico: None,
                reserved_credits: crate::models::credits::Credits::from_whole(5),
                allowance_reservations: Vec::new(),
                grant_reservations: Vec::new(),
                tax_cache_ttl_secs: 900,
                applied_tax: Some(crate::services::billing::taxes::zero_snapshot()),
            }],
        };
        let metered = open(&db, &ctx, Some(&reservation)).await.expect("open");
        mark_forwarded(&db, &metered).await.expect("mark forwarded");
        settle(
            &db,
            &metered,
            crate::models::service_billing::PlatformUsage::single_request(64),
            None,
            None,
        )
        .await
        .expect("settle");

        let row = db
            .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .find_one(doc! { "billing_request_id": "billing-ledger-hook" })
            .await
            .expect("find row")
            .expect("row exists");
        assert!(row.released);

        // A replay of the settlement claim must not append a second entry.
        crate::services::billing::reservation::claim_released_and_settle(&db, &row)
            .await
            .expect("settle replay");

        // The append is spawned off the settlement path; wait for it.
        let ledger = db.collection::<crate::models::billing_ledger::BillingLedgerEntry>(
            crate::models::billing_ledger::COLLECTION_NAME,
        );
        let mut entries: Vec<crate::models::billing_ledger::BillingLedgerEntry> = Vec::new();
        for _ in 0..100 {
            entries = ledger
                .find(doc! { "owner_id": owner_id })
                .await
                .expect("find ledger entries")
                .try_collect()
                .await
                .expect("collect ledger entries");
            if !entries.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(entries.len(), 1, "one charge, one ledger entry");
        let entry = &entries[0];
        assert_eq!(
            entry.event_type,
            crate::models::billing_ledger::BillingLedgerEventType::AccountingV2
        );
        assert_eq!(entry.movement.as_deref(), Some("usage_settled"));
        assert_eq!(entry.reference_id, row.id);
        assert_eq!(entry.quantity, Some(1));
        assert_eq!(
            entry.postings[0].amount,
            crate::models::credits::Credits::from_whole(5)
        );

        // Free metered traffic (no wallet) settles without a ledger entry.
        let free_ctx = platform_context("billing-ledger-free", "owner-ledger-free");
        let free_metered = open(&db, &free_ctx, None).await.expect("open free");
        mark_forwarded(&db, &free_metered)
            .await
            .expect("mark free forwarded");
        settle(
            &db,
            &free_metered,
            crate::models::service_billing::PlatformUsage::single_request(64),
            None,
            None,
        )
        .await
        .expect("settle free");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let free_entries = ledger
            .count_documents(doc! { "owner_id": "owner-ledger-free" })
            .await
            .expect("count free entries");
        assert_eq!(free_entries, 0, "free traffic moves no money");

        let report = crate::services::billing::ledger::verify_chain(
            &db,
            &crate::services::billing::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
            None,
            None,
            None,
        )
        .await
        .expect("verify ledger");
        assert_eq!(
            report.status,
            crate::services::billing::ledger::BillingLedgerStatus::Ok
        );
    }

    #[tokio::test]
    async fn failed_live_settlement_is_durable_and_recovers_without_double_debit() {
        let Some(db) = connect_test_database("billing_settle_outbox_recovery").await else {
            return;
        };
        create_usage_transaction_index(&db).await;
        let owner_id = "owner-settle-outbox";
        insert_wallet(&db, owner_id, 10, 0).await;
        crate::services::billing::reservation::try_reserve_prepaid(
            &db,
            owner_id,
            crate::models::credits::Credits::from_whole(5),
        )
        .await
        .expect("reserve")
        .expect("reserved");

        let ctx = platform_context("billing-settle-outbox", owner_id);
        let reservation = BillingReservation {
            owner_id: owner_id.to_string(),
            wallet_id: format!("wallet-{owner_id}"),
            total_reserved_credits: crate::models::credits::Credits::from_whole(5),
            layers: vec![crate::services::billing::reservation::LayerReservation {
                country_tax_required: false,
                metric: ctx.platform_metric,
                lago_metric_code: ctx.platform_lago_metric_code.clone(),
                layer: BillingLayer::Platform,
                estimated_quantity: 1,
                credits_per_unit_micros: 5_000_000,
                credits_per_unit_pico: None,
                reserved_credits: crate::models::credits::Credits::from_whole(5),
                allowance_reservations: Vec::new(),
                grant_reservations: Vec::new(),
                tax_cache_ttl_secs: 900,
                applied_tax: Some(crate::services::billing::taxes::zero_snapshot()),
            }],
        };
        let metered = open(&db, &ctx, Some(&reservation)).await.expect("open");
        mark_forwarded(&db, &metered).await.expect("mark forwarded");
        db.collection::<mongodb::bson::Document>(crate::models::billing_wallet::COLLECTION_NAME)
            .update_one(
                doc! { "owner_id": owner_id },
                doc! { "$set": { "active_settlement": "malformed" } },
            )
            .await
            .expect("inject transient settlement failure");

        settle(&db, &metered, PlatformUsage::single_request(1), None, None)
            .await
            .expect_err("malformed lock must fail live settlement");
        let collection =
            db.collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME);
        let failed = collection
            .find_one(doc! { "billing_request_id": "billing-settle-outbox" })
            .await
            .expect("find failed row")
            .expect("failed row exists");
        assert_eq!(failed.status, UsageStatus::Failed);
        assert_eq!(failed.settlement_attempts, 1);
        assert!(failed.settlement_next_retry_at.is_some());
        assert!(!failed.released);

        db.collection::<mongodb::bson::Document>(crate::models::billing_wallet::COLLECTION_NAME)
            .update_one(
                doc! { "owner_id": owner_id },
                doc! { "$unset": { "active_settlement": "" } },
            )
            .await
            .expect("repair transient settlement failure");
        let retry_at = failed.settlement_next_retry_at.expect("retry deadline");
        let recovered = crate::services::billing::reservation::recover_retryable_settlements_at(
            &db,
            retry_at + chrono::Duration::seconds(1),
        )
        .await
        .expect("recover failed settlement");
        assert_eq!(recovered.recovered, 1);

        let replay = crate::services::billing::reservation::recover_retryable_settlements_at(
            &db,
            retry_at + chrono::Duration::minutes(10),
        )
        .await
        .expect("replay recovery sweep");
        assert_eq!(replay.recovered, 0);

        let saved = collection
            .find_one(doc! { "_id": &failed.id })
            .await
            .expect("find recovered row")
            .expect("recovered row exists");
        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": owner_id })
            .await
            .expect("find wallet")
            .expect("wallet exists");
        assert_eq!(saved.status, UsageStatus::Finalized);
        assert!(saved.released);
        assert!(saved.settlement_next_retry_at.is_none());
        assert_eq!(
            wallet.reserved_credits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert_eq!(
            wallet.pending_lago_debits,
            crate::models::credits::Credits::from_whole(5)
        );
    }

    #[tokio::test]
    async fn component_materialization_rereads_concurrently_finalized_rows_without_double_debit() {
        let db = connect_test_database("billing_component_finalize_race")
            .await
            .expect("MongoDB required");
        create_usage_transaction_index(&db).await;
        let owner = "component-race";
        insert_wallet(&db, owner, 20, 0).await;
        let mut ctx = platform_context("component-finalize-race", owner);
        ctx.platform_metric = BillingMetric::InputTokens;
        ctx.platform_lago_metric_code = "input".into();
        ctx.platform_components
            .push(crate::models::service_billing::ResaleSpec {
                metric: BillingMetric::OutputTokens,
                lago_metric_code: "output".into(),
            });
        insert_rate(&db, "input", 1).await;
        insert_rate(&db, "output", 1).await;
        crate::services::billing::reservation::try_reserve_prepaid(
            &db,
            owner,
            crate::models::credits::Credits::from_whole(2),
        )
        .await
        .unwrap()
        .expect("reserve both components");
        let reservation = BillingReservation {
            owner_id: owner.into(),
            wallet_id: format!("wallet-{owner}"),
            total_reserved_credits: crate::models::credits::Credits::from_whole(2),
            layers: ctx
                .platform_specs()
                .map(
                    |(metric, code)| crate::services::billing::reservation::LayerReservation {
                        country_tax_required: false,
                        metric,
                        lago_metric_code: code.into(),
                        layer: BillingLayer::Platform,
                        estimated_quantity: 1,
                        credits_per_unit_micros: 1_000_000,
                        credits_per_unit_pico: None,
                        reserved_credits: crate::models::credits::Credits::from_whole(1),
                        allowance_reservations: Vec::new(),
                        grant_reservations: Vec::new(),
                        tax_cache_ttl_secs: 900,
                        applied_tax: Some(crate::services::billing::taxes::zero_snapshot()),
                    },
                )
                .collect(),
        };
        let metered = open(&db, &ctx, Some(&reservation)).await.unwrap();
        mark_forwarded(&db, &metered).await.unwrap();
        let usage = PlatformUsage {
            input_tokens: 2,
            output_tokens: 3,
            ..Default::default()
        };
        let collection = db.collection::<UsageMeterRow>(super::USAGE_METER);
        collection.update_one(
            doc! { "billing_request_id": &ctx.billing_request_id, "metric": "input_tokens" },
            doc! { "$set": { "pending_platform_usage": mongodb::bson::to_bson(&usage).unwrap() } },
        ).await.unwrap();
        let stale_rows: Vec<UsageMeterRow> = collection
            .find(doc! {})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert!(stale_rows.iter().all(|row| row.quantity.is_none()));
        let coordinator = stale_rows
            .iter()
            .find(|row| row.metric == BillingMetric::InputTokens)
            .unwrap()
            .clone();
        let output = stale_rows
            .iter()
            .find(|row| row.metric == BillingMetric::OutputTokens)
            .unwrap();

        // Another caller wins after our read but before our conditional finalize.
        let finalized = super::finalize_matching(
            &db,
            doc! { "_id": &output.id, "status": "forwarded" },
            3,
            None,
            None,
            None,
            None,
            Utc::now(),
        )
        .await
        .unwrap()
        .unwrap();
        super::settle_persisted(&db, vec![finalized]).await.unwrap();

        let rows = super::materialize_component_rows(&db, &coordinator, &usage, stale_rows)
            .await
            .expect("stale snapshot must use the fresh finalized row");
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .find(|row| row.metric == BillingMetric::OutputTokens)
                .unwrap()
                .released
        );
        super::settle_persisted(&db, rows).await.unwrap();
        // A second recovery caller holding the old coordinator is also idempotent.
        let replay = super::materialize_component_intent(&db, &coordinator)
            .await
            .unwrap();
        super::settle_persisted(&db, replay).await.unwrap();
        super::recover_pending_resale_intents(&db).await.unwrap();

        let wallet = db
            .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .find_one(doc! { "owner_id": owner })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            wallet.pending_lago_debits,
            crate::models::credits::Credits::from_whole(5)
        );
        assert_eq!(
            wallet.reserved_credits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert_eq!(
            collection
                .count_documents(doc! { "released": true })
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            collection
                .count_documents(doc! { "pending_platform_usage": { "$type": "object" } })
                .await
                .unwrap(),
            0
        );
        db.drop().await.unwrap();
    }

    async fn create_usage_transaction_index(db: &mongodb::Database) {
        db.collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .create_index(
                mongodb::IndexModel::builder()
                    .keys(doc! { "transaction_id": 1 })
                    .options(IndexOptions::builder().unique(true).build())
                    .build(),
            )
            .await
            .expect("create transaction id index");
    }

    async fn insert_rate(db: &mongodb::Database, metric_code: &str, credits: i64) {
        db.collection::<BillingRateCache>(crate::models::billing_rate_cache::COLLECTION_NAME)
            .insert_one(BillingRateCache {
                id: BillingRateCache::cache_id(metric_code, None),
                lago_metric_code: metric_code.to_string(),
                model: None,
                credits_per_unit_micros: credits * 1_000_000,
                credits_per_unit_pico: None,
                synced_at: Utc::now(),
                retired_at: None,
            })
            .await
            .expect("insert rate");
    }

    async fn insert_wallet(
        db: &mongodb::Database,
        owner_id: &str,
        balance_credits: i64,
        overdraft_cap_credits: i64,
    ) {
        let now = Utc::now();
        db.collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
            .insert_one(BillingWallet {
                snapshot_generation: 0,
                tax_generation: 0,
                stripe_enrollment: None,
                tax_guard_token: None,
                id: format!("wallet-{owner_id}"),
                owner_id: owner_id.to_string(),
                lago_customer_id: owner_id.to_string(),
                lago_wallet_id: Some(format!("{owner_id}:wallet")),
                lago_subscription_id: Some(format!("{owner_id}:plan")),
                plan_kind: PlanKind::Prepaid,
                balance_credits: crate::models::credits::Credits::from_whole(balance_credits),
                reserved_credits: crate::models::credits::Credits::from_whole(0),
                pending_lago_debits: crate::models::credits::Credits::from_whole(0),
                pending_topup_expiry_credits: crate::models::credits::Credits::from_whole(0),
                pending_transfer_out_credits: crate::models::credits::Credits::ZERO,
                active_wallet_transfer: None,
                has_payment_instrument: false,
                overdraft_cap_credits: crate::models::credits::Credits::from_whole(
                    overdraft_cap_credits,
                ),
                suspended: false,
                collection_state: CollectionState::Good,
                topup_expiry_checked_at: None,
                active_topup_expiry: None,
                balance_synced_at: now,
                created_at: now,
                updated_at: now,
            })
            .await
            .expect("insert wallet");
        crate::services::billing::taxes::seed_test_profiles(db).await;
    }

    /// The provider-reported token breakdown persists onto the finalized
    /// platform row and never onto resale rows.
    #[tokio::test]
    async fn settle_persists_token_breakdown_on_platform_row() {
        let Some(db) = connect_test_database("billing_token_breakdown").await else {
            return;
        };
        create_usage_transaction_index(&db).await;
        let ctx = platform_context("billing-breakdown", "owner-breakdown");
        let metered = open(&db, &ctx, None).await.expect("open");
        mark_forwarded(&db, &metered).await.expect("mark forwarded");

        let breakdown = crate::models::service_billing::TokenBreakdown {
            prompt_tokens: 120,
            completion_tokens: 40,
            cached_tokens: 100,
            cache_creation_tokens: 30,
        };
        let audio = crate::models::service_billing::AudioTokens {
            input_tokens: 90,
            output_tokens: 25,
        };
        let images = crate::models::service_billing::ImageTokens {
            input_tokens: 10,
            output_tokens: 15,
        };
        settle(
            &db,
            &metered,
            PlatformUsage::llm_completion(640, 160)
                .with_token_breakdown(Some(breakdown))
                .with_audio_tokens(Some(audio))
                .with_image_tokens(Some(images)),
            None,
            Some("test-model".to_string()),
        )
        .await
        .expect("settle");

        let row = db
            .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
            .find_one(doc! { "billing_request_id": "billing-breakdown" })
            .await
            .expect("find row")
            .expect("row exists");
        assert_eq!(row.token_breakdown, Some(breakdown));
        assert_eq!(row.audio_tokens, Some(audio));
        assert_eq!(row.image_tokens, Some(images));

        // An empty breakdown is dropped instead of stored as zeros.
        let empty = PlatformUsage::llm_completion(64, 1).with_token_breakdown(Some(
            crate::models::service_billing::TokenBreakdown::default(),
        ));
        assert!(empty.token_breakdown.is_none());
    }

    #[tokio::test]
    async fn component_rows_do_not_duplicate_primary_token_breakdown() {
        let db = connect_test_database("billing_component_classes")
            .await
            .expect("MongoDB required");
        create_usage_transaction_index(&db).await;
        let mut ctx = platform_context("component-classes", "owner");
        ctx.platform_metric = BillingMetric::InputTokens;
        ctx.platform_components
            .push(crate::models::service_billing::ResaleSpec {
                metric: BillingMetric::OutputTokens,
                lago_metric_code: "output".into(),
            });
        let request = open(&db, &ctx, None).await.unwrap();
        mark_forwarded(&db, &request).await.unwrap();
        let breakdown = crate::models::service_billing::TokenBreakdown {
            prompt_tokens: 120,
            completion_tokens: 40,
            cached_tokens: 30,
            cache_creation_tokens: 5,
        };
        let usage = PlatformUsage {
            input_tokens: 120,
            output_tokens: 40,
            token_breakdown: Some(breakdown),
            reported_model: Some("gpt-5.5".into()),
            ..Default::default()
        };
        settle(&db, &request, usage.clone(), None, None)
            .await
            .unwrap();
        settle(&db, &request, usage, None, None).await.unwrap();
        let rows: Vec<UsageMeterRow> = db
            .collection::<UsageMeterRow>(super::USAGE_METER)
            .find(doc! {})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            // The reported model describes the whole request; it is never a
            // pricing model.
            assert_eq!(
                (row.model.as_deref(), row.reported_model.as_deref()),
                (None, Some("gpt-5.5"))
            );
            if row.transaction_id == "component-classes:platform" {
                assert_eq!(row.token_breakdown, Some(breakdown));
                assert_eq!(row.quantity, Some(120));
            } else {
                assert_eq!(row.token_breakdown, None);
                assert_eq!(row.quantity, Some(40));
            }
        }
        db.drop().await.unwrap();
    }

    fn platform_context(request_id: &str, owner_id: &str) -> BillingRouteContext {
        BillingRouteContext::new(
            BillingIngress::Proxy,
            request_id.to_string(),
            owner_id.to_string(),
            "actor-1".to_string(),
            Some(Uuid::new_v4().to_string()),
            Some("user-service-1".to_string()),
            Some("catalog-1".to_string()),
            Some("service-one".to_string()),
            NodeIntent::Direct,
            "bearer".to_string(),
            CredentialClass::UserOwned,
            BillingMetric::Requests,
            None::<&ServiceBilling>,
            false,
        )
        .with_platform_metering(true)
    }
    #[tokio::test]
    async fn machine_origin_attributes_one_existing_service_meter_without_runtime_charge() {
        let db =
            crate::test_utils::connect_transaction_test_database("machine_service_origin").await;
        create_usage_transaction_index(&db).await;
        let mut ctx = platform_context("gateway-request", "owner");
        let origin = crate::models::usage_meter::MachineUsageAttribution {
            node_id: Uuid::new_v4().to_string(),
            job_id: Uuid::new_v4().to_string(),
            runtime_id: Uuid::new_v4().to_string(),
            runtime_generation: Some(3),
            grant_id: Some(Uuid::new_v4().to_string()),
            principal_kind: "api_key".into(),
        };
        ctx.machine_usage = Some(origin.clone());
        let meter = open(&db, &ctx, None).await.unwrap();
        open(&db, &ctx, None).await.unwrap();
        mark_forwarded(&db, &meter).await.unwrap();
        settle(&db, &meter, PlatformUsage::single_request(9), None, None)
            .await
            .unwrap();
        let rows: Vec<UsageMeterRow> = db
            .collection::<UsageMeterRow>(super::USAGE_METER)
            .find(doc! {"billing_request_id":"gateway-request"})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].machine_usage.as_ref(), Some(&origin));
        assert_eq!(rows[0].metric, BillingMetric::Requests);
        assert_eq!(rows[0].quantity, Some(1));
        db.drop().await.unwrap();
    }
}
