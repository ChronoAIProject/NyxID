//! Financial reads only: no wallet provisioning, tax refresh, lock helping or reservation.
use super::{BillingRouteContext, BillingService};
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_tax_profile::{BillingTaxProfile, COLLECTION_NAME as TAXES},
        billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS, PlanKind},
        credit_grant::{COLLECTION_NAME as GRANTS, CreditGrant},
        credits::Credits,
    },
    services::model_credit_eligibility::{Observation, Query, Status},
};
use chrono::Utc;
use mongodb::{
    bson::{Document, doc},
    options::ReadConcern,
};
use sha2::{Digest, Sha256};

impl BillingService {
    pub(crate) async fn observe_model_credit(
        &self,
        ctx: &BillingRouteContext,
        query: &Query,
    ) -> AppResult<Observation> {
        Ok(
            match tokio::time::timeout(
                std::time::Duration::from_secs(10),
                self.model_credit_observation_inner(ctx, query),
            )
            .await
            {
                Ok(Ok(observation)) => observation,
                _ => Observation::new(
                    query,
                    Status::TemporarilyUnverifiable,
                    "funding_unavailable",
                ),
            },
        )
    }

    async fn model_credit_observation_inner(
        &self,
        ctx: &BillingRouteContext,
        query: &Query,
    ) -> AppResult<Observation> {
        let mut result = Observation::new(
            query,
            Status::TemporarilyUnverifiable,
            "funding_unavailable",
        );
        if !self.config.billing_enabled {
            result.status = Status::Unsupported;
            result.reason = "billing_not_required";
            return Ok(result);
        }
        if query.request_body.is_none()
            || !ctx.has_llm_token_bound(crate::models::service_billing::BillingMetric::Tokens)
        {
            result.status = Status::Unsupported;
            result.reason = "request_bound_required";
            return Ok(result);
        }
        if self.config.billing_fail_closed || self.lago.is_none() {
            return Ok(result);
        }
        if !crate::services::feature_flag_service::billing_rollout_enabled(
            &self.db,
            &ctx.billing_owner_id,
            &ctx.actor_user_id,
        )
        .await?
        {
            result.status = Status::Unsupported;
            result.reason = "billing_not_required";
            return Ok(result);
        }
        let rate = match super::reservation::fresh_rate(
            &self.db,
            &ctx.platform_lago_metric_code,
            None,
            self.config.billing_rate_cache_ttl_secs,
        )
        .await
        {
            Ok(rate) => rate,
            Err(_) => {
                result.reason = "pricing_unavailable";
                return Ok(result);
            }
        };
        if super::amounts::rate_pico(rate.credits_per_unit_pico, rate.credits_per_unit_micros) <= 0
        {
            result.status = Status::Unsupported;
            result.reason = "billing_not_required";
            return Ok(result);
        }
        let identity = serde_json::to_vec(&(
            &ctx.catalog_service_id,
            &ctx.service_slug,
            format!("{:?}", ctx.credential_class),
            &query.model,
            &rate.id,
            rate.synced_at,
            rate.credits_per_unit_pico,
            rate.credits_per_unit_micros,
        ))
        .map_err(|_| AppError::Internal("Could not encode pricing revision".into()))?;
        result.pricing_revision = Some(format!("sha256:{}", hex::encode(Sha256::digest(identity))));
        // The caller's exact body has the same input/output/n bound as proxy
        // admission. A smaller phase ceiling cannot fund its first request.
        // As in open_with_requirement, the authenticated rollout and selected
        // billable lane enable platform charging before estimating its layers.
        let priced = ctx.clone().with_platform_metering(true);
        let admission = super::reservation::estimate_layer_reservations(
            &self.db,
            &priced,
            self.config.billing_rate_cache_ttl_secs,
        )
        .await?;
        if admission.len() != 1 || query.maximum_credits < admission[0].reserved_credits {
            result.status = Status::Unsupported;
            result.reason = "ceiling_below_admission_minimum";
            return Ok(result);
        }
        let Some(wallet) = super::provisioning::get_wallet(&self.db, &ctx.billing_owner_id).await?
        else {
            return Ok(result);
        };
        if wallet.plan_kind != PlanKind::Prepaid || wallet.stripe_enrollment.is_some() {
            result.status = Status::Unsupported;
            result.reason = "wallet_route_unsupported";
            return Ok(result);
        }
        if wallet.is_suspended() {
            result.status = Status::Insufficient;
            result.reason = "wallet_suspended";
            return Ok(result);
        }
        let Some(subscription) = wallet
            .lago_subscription_id
            .as_deref()
            .filter(|id| !id.is_empty())
        else {
            return Ok(result);
        };
        let entitlements = match self
            .lago
            .as_deref()
            .expect("checked configured")
            .entitlements(subscription)
            .await
        {
            Ok(value) => value,
            Err(_) => {
                result.reason = "entitlement_unavailable";
                return Ok(result);
            }
        };
        if !super::reservation::is_entitled(ctx, &entitlements) {
            result.status = Status::Unsupported;
            result.reason = "plan_not_entitled";
            return Ok(result);
        }
        super::exact_migration::require_ready(&self.db).await?;
        if !super::allowances::applicable_allowances(
            &self.db,
            &ctx.billing_owner_id,
            ctx.catalog_service_id.as_deref(),
            ctx.service_slug.as_deref(),
            ctx.platform_metric,
        )
        .await?
        .is_empty()
        {
            result.status = Status::Unsupported;
            result.reason = "unit_allowance_unsupported";
            return Ok(result);
        }
        let mut session = self.db.client().start_session().await?;
        session
            .start_transaction()
            .read_concern(ReadConcern::snapshot())
            .await?;
        let observation: AppResult<(Status, &'static str)> = async {
            let now = Utc::now();
            let snapshot_rate = self.db.collection::<crate::models::billing_rate_cache::BillingRateCache>(crate::models::billing_rate_cache::COLLECTION_NAME)
                .find_one(doc! {"_id": &rate.id}).session(&mut session).await?;
            if snapshot_rate.as_ref() != Some(&rate) {
                return Ok((Status::TemporarilyUnverifiable, "pricing_changed"));
            }
            // New unit allowances must not become a false insufficiency. This
            // first route conservatively excludes all active definitions for
            // the service, including definitions for other recipients.
            if self.db.collection::<Document>(crate::models::usage_allowance::COLLECTION_NAME)
                .find_one(doc! {"is_active":true, "metric":"tokens", "$or":[
                    {"service_id": &ctx.catalog_service_id}, {"service_slug": &ctx.service_slug}
                ]}).session(&mut session).await?.is_some() {
                return Ok((Status::Unsupported, "unit_allowance_unsupported"));
            }
            let current = self.db.collection::<BillingWallet>(WALLETS).find_one(doc! {"_id": &wallet.id}).session(&mut session).await?
                .ok_or_else(|| AppError::Conflict("Funding changed".into()))?;
            if current.is_suspended() {
                return Ok((Status::Insufficient, "wallet_suspended"));
            }
            if current.lago_subscription_id != wallet.lago_subscription_id || current.plan_kind != PlanKind::Prepaid || current.stripe_enrollment.is_some() {
                return Ok((Status::TemporarilyUnverifiable, "funding_changed"));
            }
            let mut remainder = query.maximum_credits;
            let mut cursor = self.db.collection::<CreditGrant>(GRANTS).find(super::grants::active_for_user_filter(&ctx.billing_owner_id, now))
                .session(&mut session).await?;
            while let Some(grant) = cursor.next(&mut session).await.transpose()? {
                if !super::grants::service_scope_applies(&grant.scope, ctx.catalog_service_id.as_deref(), ctx.service_slug.as_deref()) { continue; }
                let available = super::service_limits::available_for_service(&grant, ctx.catalog_service_id.as_deref(), ctx.service_slug.as_deref())?;
                if available <= Credits::ZERO { continue; }
                if grant.active_settlement.is_some() { return Ok((Status::TemporarilyUnverifiable, "settlement_pending")); }
                remainder = remainder.checked_sub(available.min(remainder))?;
            }
            if remainder == Credits::ZERO { return Ok((Status::Eligible, "funded")); }
            if self.db.collection::<Document>(WALLETS).find_one(doc! {"_id": &current.id, "active_settlement": {"$ne": mongodb::bson::Bson::Null}}).session(&mut session).await?.is_some() {
                return Ok((Status::TemporarilyUnverifiable, "settlement_pending"));
            }
            let available = current.available_credits()?;
            if available <= Credits::ZERO { return Ok((Status::Insufficient, "insufficient_credits")); }
            let tax = if self.config.billing_country_tax.enabled {
                match super::country_tax::require_ready_in_session(&self.db, &mut session, &current).await {
                    Ok(tax) => tax,
                    Err(_) => return Ok((Status::TemporarilyUnverifiable, "tax_unavailable")),
                }
            } else {
                let Some(tax) = self.db.collection::<BillingTaxProfile>(TAXES).find_one(doc! {"owner_id": &ctx.billing_owner_id}).session(&mut session).await? else {
                    return Ok((Status::TemporarilyUnverifiable, "tax_unavailable"));
                };
                tax
            };
            if !super::taxes::is_fresh(&tax, &current, self.config.billing_rate_cache_ttl_secs) {
                return Ok((Status::TemporarilyUnverifiable, "tax_unavailable"));
            }
            let tax = super::taxes::snapshot(&tax, &ctx.platform_lago_metric_code)?;
            let needed = super::taxes::gross_ceiling(remainder, tax.rate_percent)?;
            Ok(if available >= needed { (Status::Eligible, "funded") } else { (Status::Insufficient, "insufficient_credits") })
        }.await;
        // Read-only transaction: discard the snapshot even when a read fails.
        let _ = session.abort_transaction().await;
        let (status, reason) =
            observation.unwrap_or((Status::TemporarilyUnverifiable, "funding_unavailable"));
        result.status = status;
        result.reason = reason;
        result.observed_at = Utc::now();
        Ok(result)
    }
}
