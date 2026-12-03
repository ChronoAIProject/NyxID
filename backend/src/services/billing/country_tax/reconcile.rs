use super::{CountryTaxPolicy, TaxAssignmentError, claim, state};
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_country_tax_state::{
            BillingCountryTaxState as State, COLLECTION_NAME, CountryTaxOperation,
            CountryTaxReadiness as Status, CountryTaxReceipt,
        },
        billing_profile::{BillingProfile, BillingProfileSyncStatus},
        billing_wallet::BillingWallet,
        credits::Credits,
    },
    services::{
        billing::{
            lago_client::{LagoApi, LagoTaxConfig},
            profile, provisioning, taxes,
        },
        transaction_service,
    },
};
use bson::{Document, doc};
use chrono::{Duration, Utc};
use futures::TryStreamExt;
use mongodb::Database;
use serde_json::Value;

struct Claim {
    token: String,
    state: State,
    profile: Option<BillingProfile>,
    wallet: BillingWallet,
}
async fn acquire(db: &Database, owner: &str, force: bool) -> AppResult<Option<Claim>> {
    let token = uuid::Uuid::new_v4().to_string();
    let context = (db, owner, &token);
    let result = transaction_service::run_db_only(db, &context, |tx, c| {
        Box::pin(async move {
            let (db, owner, token) = c;
            if !claim::acquire_in_session(db, tx, owner, token).await? {
                return Ok(None);
            }
            let profile = db
                .collection::<BillingProfile>(crate::models::billing_profile::COLLECTION_NAME)
                .find_one(doc! {"owner_id":*owner})
                .session(&mut *tx)
                .await?;
            if profile
                .as_ref()
                .is_some_and(|p| p.sync_claim_until.is_some_and(|t| t > Utc::now()))
            {
                claim::release_in_session(db, tx, owner, token).await?;
                return Ok(None);
            }
            let wallet = db
                .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
                .find_one(doc! {"owner_id":*owner})
                .session(&mut *tx)
                .await?;
            let Some(wallet) = wallet else {
                claim::release_in_session(db, tx, owner, token).await?;
                return Ok(None);
            };
            let value = db
                .collection::<State>(COLLECTION_NAME)
                .find_one(doc! {"owner_id":*owner})
                .session(&mut *tx)
                .await?
                .unwrap_or_else(|| state::fresh_state(owner, &wallet.lago_customer_id));
            if (!force && value.next_retry_at.is_some_and(|t| t > Utc::now()))
                || value.status == Status::PendingCheckoutCapture
            {
                claim::release_in_session(db, tx, owner, token).await?;
                return Ok(None);
            }
            Ok(Some(Claim {
                token: (*token).clone(),
                state: value,
                profile,
                wallet,
            }))
        })
    })
    .await;
    match result {
        Err(AppError::DatabaseError(e)) if provisioning::is_duplicate_key_error(&e) => Ok(None),
        other => other,
    }
}
async fn publish(
    db: &Database,
    c: &mut Claim,
    next: State,
    quiet: bool,
    key: &[u8],
) -> AppResult<bool> {
    publish_with_actor(db, c, next, quiet, key, None).await
}
async fn publish_with_actor(
    db: &Database,
    c: &mut Claim,
    mut next: State,
    quiet: bool,
    key: &[u8],
    actor: Option<(&crate::services::audit_service::AuditActor, &str)>,
) -> AppResult<bool> {
    let context = (db, &c.token, &c.state, &next, key, actor);
    let written=transaction_service::run_db_only(db,&context,|tx,x|Box::pin(async move {
        let (db,token,old,next,key,actor)=x;
        crate::services::erasure_admission::fence_in_session(db,&old.owner_id,tx).await?;
        // An actual token-qualified common write fences late completions and
        // competes with expiry/reacquisition. Reading the claim alone is unsafe.
        let own=db.collection::<Document>(crate::models::billing_lago_customer_claim::COLLECTION_NAME).update_one(
            doc! {"_id":&old.owner_id,"token":*token},doc! {"$inc":{"completion_fence":1_i64}}).session(&mut *tx).await?;
        if own.matched_count!=1{return Ok(false)}
        let current=db.collection::<State>(COLLECTION_NAME).find_one(doc! {"owner_id":&old.owner_id}).session(&mut *tx).await?;
        if current.as_ref().is_some_and(|s|s.revision!=old.revision){return Ok(false)}
        let live=db.collection::<Document>("users").update_one(doc! {"_id":&old.owner_id,"is_active":{"$ne":false},"credit_funding_deleting":{"$ne":true}},doc! {"$inc":{"billing_profile_fence":1_i64}}).session(&mut *tx).await?;
        if live.matched_count!=1{return Ok(false)}
        state::save_state(db,tx,(*next).clone(),key).await?;
        if let Some((actor,reason))=actor {
            crate::services::audit_service::log_actor_event_in_session(db,tx,key,actor,"billing_country_tax_reverify_requested",
                serde_json::json!({"owner_id":old.owner_id,"previous_status":old.status,"previous_managed_country":old.managed_country,"previous_managed_tax_code":old.managed_tax_code,"reason":reason})).await?;
        }
        if !quiet{claim::release_in_session(db,tx,&old.owner_id,token).await?;}
        Ok(true)
    })).await?;
    if written {
        next.revision += 1;
        c.state = next;
    }
    if !written && !quiet {
        claim::release(db, &c.wallet.owner_id, &c.token).await?;
    }
    Ok(written)
}
fn status(c: &Claim, value: Status, reason: &str) -> State {
    let mut next = c.state.clone();
    next.status = value;
    next.reason = reason.into();
    next.lago_customer_id = c.wallet.lago_customer_id.clone();
    next.evaluated_profile_version = c.profile.as_ref().map_or(0, |p| p.version);
    next.country = state::country(c.profile.as_ref());
    next.pending_checkout_id = None;
    next.next_retry_at = Some(Utc::now() + Duration::seconds(60));
    next
}
fn taxes_at(value: &Value) -> AppResult<Vec<(String, Credits)>> {
    value["taxes"]
        .as_array()
        .ok_or_else(claim::unavailable)?
        .iter()
        .map(|t| {
            let code = t["code"]
                .as_str()
                .ok_or_else(claim::unavailable)?
                .to_owned();
            let raw = t.get("rate").ok_or_else(claim::unavailable)?;
            let rate: Credits = raw
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| raw.to_string())
                .parse()
                .map_err(|_| claim::unavailable())?;
            if rate < Credits::ZERO {
                return Err(claim::unavailable());
            }
            Ok((code, rate))
        })
        .collect()
}
fn validated_config(c: &Claim, p: &CountryTaxPolicy, config: &LagoTaxConfig) -> AppResult<()> {
    if config.customer["external_id"].as_str() != Some(c.wallet.lago_customer_id.as_str())
        || config.customer["lago_id"].as_str().is_none()
    {
        return Err(claim::unavailable());
    }
    let entity = config.customer["billing_entity_code"]
        .as_str()
        .ok_or_else(claim::unavailable)?;
    if !p.seller_entity_codes.iter().any(|s| s == entity)
        || config.billing_entity["code"].as_str() != Some(entity)
        || config.billing_entity["country"] != "SG"
        || config.billing_entity["eu_tax_management"] != false
    {
        return Err(claim::unavailable());
    }
    taxes::resolve_config(
        &c.wallet.owner_id,
        c.wallet
            .lago_subscription_id
            .as_deref()
            .ok_or_else(claim::unavailable)?,
        config,
    )?;
    Ok(())
}
fn full_plan_coverage(config: &LagoTaxConfig) -> AppResult<bool> {
    if !taxes_at(&config.plan)?.is_empty() {
        return Ok(true);
    }
    let charges = config.plan["charges"]
        .as_array()
        .ok_or_else(claim::unavailable)?;
    Ok(!charges.is_empty()
        && charges
            .iter()
            .map(taxes_at)
            .collect::<AppResult<Vec<_>>>()?
            .iter()
            .all(|t| !t.is_empty()))
}
fn exact_code(taxes: &[(String, Credits)], p: &CountryTaxPolicy) -> bool {
    taxes.len() == 1
        && p.tax_code.as_deref() == Some(taxes[0].0.as_str())
        && p.expected_rate_percent == Some(taxes[0].1)
}
fn operation(
    config: &LagoTaxConfig,
    p: &CountryTaxPolicy,
    c: &Claim,
) -> AppResult<CountryTaxOperation> {
    Ok(CountryTaxOperation {
        operation_id: uuid::Uuid::new_v4().to_string(),
        customer_external_id: c.wallet.lago_customer_id.clone(),
        expected_customer_id: config.customer["lago_id"]
            .as_str()
            .ok_or_else(claim::unavailable)?
            .into(),
        expected_billing_entity_code: config.customer["billing_entity_code"]
            .as_str()
            .ok_or_else(claim::unavailable)?
            .into(),
        expected_customer_country: "SG".into(),
        expected_currency: config.customer["currency"].as_str().map(str::to_owned),
        expected_timezone: config.customer["timezone"].as_str().map(str::to_owned),
        tax_code: p.tax_code.clone().ok_or_else(claim::unavailable)?,
        expected_rate_percent: p
            .expected_rate_percent
            .ok_or_else(claim::unavailable)?
            .to_string(),
    })
}
fn operation_context_matches(op: &CountryTaxOperation, config: &LagoTaxConfig) -> bool {
    config.customer["external_id"].as_str() == Some(op.customer_external_id.as_str())
        && config.customer["lago_id"].as_str() == Some(op.expected_customer_id.as_str())
        && config.customer["billing_entity_code"].as_str()
            == Some(op.expected_billing_entity_code.as_str())
        && config.customer["country"].as_str() == Some(op.expected_customer_country.as_str())
        && config.customer["currency"].as_str() == op.expected_currency.as_deref()
        && config.customer["timezone"].as_str() == op.expected_timezone.as_deref()
}
async fn ready(
    db: &Database,
    lago: &dyn LagoApi,
    c: &mut Claim,
    reason: &str,
    managed: bool,
    key: &[u8],
    ttl: u64,
) -> AppResult<()> {
    let wallet = provisioning::get_wallet(db, &c.wallet.owner_id)
        .await?
        .ok_or_else(claim::unavailable)?;
    let profile = taxes::ensure_fresh(db, lago, &wallet, ttl).await?;
    // Renew Stripe usage verification only off the charged hot path.
    if wallet.stripe_enrollment.is_some() {
        super::super::purchases::ensure_usage_period(db, lago, &wallet).await?;
    }
    let mut next = status(c, Status::Ready, reason);
    next.pending_operation = None;
    next.verified_country = next.country.clone();
    next.effective_tax_fingerprint = Some(profile.fingerprint);
    next.next_retry_at = Some(Utc::now() + Duration::seconds(ttl.min(900) as i64));
    next.attempts = 0;
    if managed {
        next.managed_country = Some("SG".into());
        next.managed_tax_code = c
            .state
            .pending_operation
            .as_ref()
            .map(|p| p.tax_code.clone());
    }
    publish(db, c, next, false, key).await?;
    Ok(())
}
async fn receipt(
    db: &Database,
    lago: &dyn LagoApi,
    c: &mut Claim,
    p: &CountryTaxPolicy,
    r: CountryTaxReceipt,
    key: &[u8],
    ttl: u64,
) -> AppResult<()> {
    let op = c
        .state
        .pending_operation
        .as_ref()
        .ok_or_else(claim::unavailable)?;
    if &r.request != op || r.draft_refresh_pending {
        return Err(claim::unavailable());
    }
    let config = lago
        .tax_config(
            &c.wallet.lago_customer_id,
            c.wallet
                .lago_subscription_id
                .as_deref()
                .ok_or_else(claim::unavailable)?,
        )
        .await?;
    validated_config(c, p, &config)?;
    let actual = taxes_at(&config.customer)?;
    let snapshot_current = state::country(c.profile.as_ref()).as_deref() == Some("SG")
        && c.state.evaluated_profile_version == c.profile.as_ref().map_or(0, |p| p.version);
    if r.outcome == "applied"
        && snapshot_current
        && operation_context_matches(op, &config)
        && actual.len() == 1
        && actual[0].0 == op.tax_code
        && actual[0].1
            == op
                .expected_rate_percent
                .parse()
                .map_err(|_| claim::unavailable())?
    {
        return ready(db, lago, c, "sg_gst_auto_assigned", true, key, ttl).await;
    }
    if r.outcome == "conflict_existing"
        && snapshot_current
        && operation_context_matches(op, &config)
        && !actual.is_empty()
        && c.state.managed_tax_code.is_none()
    {
        return ready(
            db,
            lago,
            c,
            "preserved_operator_customer_tax_override",
            false,
            key,
            ttl,
        )
        .await;
    }
    let mut next = status(
        c,
        Status::TaxConfigConflict,
        "provider_receipt_context_or_operator_change",
    );
    next.pending_operation = None;
    next.effective_tax_fingerprint = None;
    publish(db, c, next, false, key).await?;
    Ok(())
}
async fn evaluate(
    db: &Database,
    lago: &dyn LagoApi,
    c: &mut Claim,
    p: &CountryTaxPolicy,
    key: &[u8],
    ttl: u64,
) -> AppResult<()> {
    if !p.valid() {
        let next = status(c, Status::PolicyMisconfigured, "policy_misconfigured");
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    if c.profile
        .as_ref()
        .is_some_and(|p| p.lago_sync_status == BillingProfileSyncStatus::HeldTaxGuard)
    {
        let drift = c
            .profile
            .as_ref()
            .and_then(|p| p.lago_sync_error.as_deref())
            == Some("post_write_tax_drift");
        let next = status(
            c,
            if drift {
                Status::TaxConfigConflict
            } else {
                Status::EuAutoTaxGuardHeld
            },
            "profile_tax_guard_held",
        );
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    // Recovery ALWAYS observes the SAME operation receipt before a new decision.
    let mut committed_refresh_pending = false;
    if let Some(op) = c.state.pending_operation.clone() {
        match lago.country_tax_receipt(&op.operation_id, p).await {
            Ok(Some(r)) if !r.draft_refresh_pending => {
                taxes::invalidate_owner(db, &c.wallet.owner_id).await?;
                return receipt(db, lago, c, p, r, key, ttl).await;
            }
            Ok(Some(r)) => {
                if r.request != op || r.outcome != "applied" {
                    return Err(claim::unavailable());
                }
                committed_refresh_pending = true;
                // GET stays read-only. Only an exact POST replay or the provider
                // Clock drain repairs the committed refresh intent, without tax
                // re-mutation. Keep the same immutable operation for this replay.
            }
            Ok(None) => {} // Absence now cannot prove an earlier POST will not commit.
            Err(TaxAssignmentError::Unsupported) => {
                let next = status(
                    c,
                    Status::TaxAssignmentUnsupported,
                    "tax_assignment_unsupported",
                );
                publish(db, c, next, false, key).await?;
                return Ok(());
            }
            Err(_) => return Err(claim::unavailable()),
        }
    }
    let country = state::country(c.profile.as_ref());
    if country.is_none() {
        let next = status(c, Status::MissingBillingCountry, "missing_billing_country");
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    if matches!(
        c.state.status,
        Status::CountryChangeReviewRequired | Status::TaxConfigConflict
    ) {
        claim::release(db, &c.wallet.owner_id, &c.token).await?;
        return Ok(());
    }
    let config = lago
        .tax_config(
            &c.wallet.lago_customer_id,
            c.wallet
                .lago_subscription_id
                .as_deref()
                .ok_or_else(claim::unavailable)?,
        )
        .await?;
    if config.billing_entity["eu_tax_management"] == true {
        let next = status(c, Status::EuAutoTaxGuardHeld, "eu_auto_tax_guard");
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    if validated_config(c, p, &config).is_err() {
        let next = status(
            c,
            Status::TaxConfigConflict,
            "seller_or_customer_context_mismatch",
        );
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    if config.customer["country"].as_str() != country.as_deref() {
        let next = status(
            c,
            Status::ProviderRetryPending,
            "canonical_country_sync_pending",
        );
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    let customer = taxes_at(&config.customer)?;
    if let Some(managed) = &c.state.managed_tax_code {
        if customer.len() != 1 || customer[0].0 != *managed {
            let next = status(
                c,
                Status::TaxConfigConflict,
                "managed_tax_removed_or_changed",
            );
            publish(db, c, next, false, key).await?;
            return Ok(());
        }
    }
    if let Some(op) = c.state.pending_operation.as_ref() {
        if !operation_context_matches(op, &config)
            || (committed_refresh_pending && !exact_code(&customer, p))
            || (!committed_refresh_pending && !customer.is_empty())
        {
            let next = status(
                c,
                Status::TaxConfigConflict,
                "immutable_pending_context_or_operator_change",
            );
            publish(db, c, next, false, key).await?;
            return Ok(());
        }
    }
    let covered = full_plan_coverage(&config)?;
    if covered && c.state.pending_operation.is_none() {
        return ready(
            db,
            lago,
            c,
            "preserved_higher_priority_plan_or_charge_tax",
            false,
            key,
            ttl,
        )
        .await;
    }
    if country.as_deref() != Some("SG") {
        if !customer.is_empty() && c.state.managed_country.is_none() {
            return ready(
                db,
                lago,
                c,
                "preserved_qualified_non_sg_policy",
                false,
                key,
                ttl,
            )
            .await;
        }
        let next = status(c, Status::NonSgReviewRequired, "non_sg_review_required");
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    if c.state.pending_operation.is_none() && !customer.is_empty() {
        return ready(
            db,
            lago,
            c,
            if exact_code(&customer, p) {
                "sg_customer_already_assigned"
            } else {
                "preserved_operator_customer_tax_override"
            },
            false,
            key,
            ttl,
        )
        .await;
    }
    let entity = taxes_at(&config.billing_entity)?;
    if c.state.pending_operation.is_none() && exact_code(&entity, p) {
        return ready(
            db,
            lago,
            c,
            "sg_entity_default_already_effective",
            false,
            key,
            ttl,
        )
        .await;
    }
    if !entity.is_empty() || (!customer.is_empty() && !committed_refresh_pending) {
        let next = status(
            c,
            Status::TaxConfigConflict,
            "unresolved_operation_or_entity_tax_conflict",
        );
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    if config.customer["country"] != "SG" {
        let next = status(
            c,
            Status::ProviderRetryPending,
            "canonical_country_sync_pending",
        );
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    if !p.auth_configured() || !lago.country_tax_capability(p).await.unwrap_or(false) {
        let next = status(
            c,
            Status::TaxAssignmentUnsupported,
            "tax_assignment_unsupported",
        );
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    let code = p.tax_code.as_deref().ok_or_else(claim::unavailable)?;
    let definition = lago.country_tax_definition(code).await?;
    let valid = definition.as_ref().is_some_and(|t| {
        t["code"] == code
            && t.get("rate")
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .or_else(|| Some(v.to_string()))
                })
                .and_then(|s| s.parse::<Credits>().ok())
                == p.expected_rate_percent
    });
    if !valid {
        let next = status(c, Status::TaxConfigConflict, "tax_definition_mismatch");
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    if c.state.attempts >= 5 {
        let next = status(
            c,
            Status::TaxConfigConflict,
            "assignment_attempts_exhausted",
        );
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    let op = if let Some(op) = c.state.pending_operation.clone() {
        op
    } else {
        operation(&config, p, c)?
    };
    if !operation_context_matches(&op, &config) {
        let next = status(
            c,
            Status::TaxConfigConflict,
            "immutable_pending_context_changed",
        );
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    let mut pending = status(
        c,
        Status::ProviderRetryPending,
        "conditional_assignment_pending",
    );
    pending.pending_operation = Some(op.clone());
    pending.attempts += 1;
    // Write ahead under the common claim, retaining the SAME operation on404.
    if !publish(db, c, pending, true, key).await? {
        return Ok(());
    }
    taxes::invalidate_owner(db, &c.wallet.owner_id).await?;
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        lago.assign_country_tax(&op, p),
    )
    .await;
    // Always invalidate after success, conflict, timeout or uncertain send.
    taxes::invalidate_owner(db, &c.wallet.owner_id).await?;
    match result {
        Ok(Ok(r)) => receipt(db, lago, c, p, r, key, ttl).await,
        other => {
            let quiet = !matches!(
                other,
                Ok(Err(
                    TaxAssignmentError::Definite | TaxAssignmentError::Unsupported
                ))
            );
            let mut next = status(
                c,
                if matches!(other, Ok(Err(TaxAssignmentError::Unsupported))) {
                    Status::TaxAssignmentUnsupported
                } else {
                    Status::ProviderRetryPending
                },
                "conditional_assignment_retry",
            );
            next.next_retry_at = Some(Utc::now() + Duration::seconds(if quiet { 120 } else { 60 }));
            publish(db, c, next, quiet, key).await?;
            Ok(())
        }
    }
}
pub(crate) async fn reconcile_owner(
    db: &Database,
    lago: &dyn LagoApi,
    owner: &str,
    p: &CountryTaxPolicy,
    key: &[u8],
    ttl: u64,
) -> AppResult<()> {
    if !p.enabled {
        return Ok(());
    }
    let Some(mut c) = acquire(db, owner, false).await? else {
        return Ok(());
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        evaluate(db, lago, &mut c, p, key, ttl),
    )
    .await;
    if matches!(result, Ok(Ok(()))) {
        return Ok(());
    }
    // Conservative timeout also covers interrupted DB/post-write publication.
    // Retain the common quiet claim and the immutable write-ahead operation.
    let mut next = status(&c, Status::ProviderRetryPending, "provider_retry_pending");
    next.next_retry_at = Some(Utc::now() + Duration::seconds(120));
    publish(db, &mut c, next, true, key).await?;
    match result {
        Ok(Err(e)) => Err(e),
        _ => Err(claim::unavailable()),
    }
}
pub(crate) async fn reconcile_due(
    db: &Database,
    lago: &dyn LagoApi,
    p: &CountryTaxPolicy,
    key: &[u8],
    ttl: u64,
) -> AppResult<u64> {
    if !p.enabled {
        return Ok(0);
    }
    let mut cursor=db.collection::<State>(COLLECTION_NAME).find(doc! {"status":{"$nin":["pending_checkout_capture","country_change_review_required","tax_config_conflict","eu_auto_tax_guard_held"]},"$or":[{"next_retry_at":null},{"next_retry_at":{"$lte":bson::DateTime::now()}}]}).sort(doc! {"status":1,"next_retry_at":1,"_id":1}).limit(64).await?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut count = 0;
    while tokio::time::Instant::now() < deadline && super::super::reconcile::continue_reconcile() {
        let Some(value) = cursor.try_next().await? else {
            break;
        };
        if let Ok(Ok(())) = tokio::time::timeout_at(
            deadline,
            reconcile_owner(db, lago, &value.owner_id, p, key, ttl),
        )
        .await
        {
            count += 1;
        }
    }
    Ok(count)
}

#[derive(serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReverifyCountryTax {
    pub reason: String,
}
pub(crate) struct ReverifyContext<'a> {
    pub actor: &'a crate::services::audit_service::AuditActor,
    pub key: &'a [u8],
    pub policy: &'a CountryTaxPolicy,
    pub ttl: u64,
}
pub(crate) async fn reverify(
    db: &Database,
    lago: &dyn LagoApi,
    owner: &str,
    input: ReverifyCountryTax,
    context: ReverifyContext<'_>,
) -> AppResult<()> {
    let ReverifyContext {
        actor,
        key,
        policy,
        ttl,
    } = context;
    if !policy.enabled {
        return Err(AppError::BillingNotConfigured(
            "Country tax automation is disabled".into(),
        ));
    }
    if uuid::Uuid::parse_str(owner).is_err()
        || input.reason.trim().is_empty()
        || input.reason.len() > 500
        || input.reason.chars().any(char::is_control)
    {
        return Err(AppError::ValidationError(
            "A valid owner and bounded reverify reason are required".into(),
        ));
    }
    let Some(mut c) = acquire(db, owner, true).await? else {
        return Err(AppError::Conflict(
            "Country tax provider work is still active or capture is pending".into(),
        ));
    };
    if c.state.status == Status::Ready {
        claim::release(db, owner, &c.token).await?;
        return Err(AppError::Conflict(
            "Country tax readiness is not held".into(),
        ));
    }
    let mut next = status(&c, Status::PendingEvaluation, "operator_reverify_requested");
    next.next_retry_at = None;
    next.attempts = 0;
    if c.state.pending_operation.is_none()
        && (c.state.managed_country.is_some() || c.state.verified_country.is_some())
    {
        let result = lago
            .tax_config(
                &c.wallet.lago_customer_id,
                c.wallet
                    .lago_subscription_id
                    .as_deref()
                    .ok_or_else(claim::unavailable)?,
            )
            .await;
        let config = match result {
            Ok(v) => v,
            Err(e) => {
                claim::release(db, owner, &c.token).await?;
                return Err(e);
            }
        };
        let taxes = taxes_at(&config.customer)?;
        // Explicit operator recovery accepts only a verified replacement policy,
        // never an empty post-success tax set or the old SG tax on a foreign buyer.
        let canonical = state::country(c.profile.as_ref());
        let qualified = validated_config(&c, policy, &config).is_ok()
            && config.customer["country"].as_str() == canonical.as_deref()
            && (full_plan_coverage(&config)?
                || !taxes.is_empty()
                    && (canonical.as_deref() == Some("SG") || !exact_code(&taxes, policy)));
        if !qualified {
            claim::release(db, owner, &c.token).await?;
            return Err(AppError::Conflict(
                "Verify or correct the provider tax policy before reverify".into(),
            ));
        }
        next.verified_country = None;
        next.managed_country = None;
        next.managed_tax_code = None;
        next.effective_tax_fingerprint = None;
    }
    if !publish_with_actor(db, &mut c, next, false, key, Some((actor, &input.reason))).await? {
        return Err(AppError::Conflict(
            "Country tax state changed during reverify".into(),
        ));
    }
    taxes::invalidate_owner(db, owner).await?;
    // Admin action enqueues/attempts verification; it never invents readiness.
    let _ = reconcile_owner(db, lago, owner, policy, key, ttl).await;
    Ok(())
}
