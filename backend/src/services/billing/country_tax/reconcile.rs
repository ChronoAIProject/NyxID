use super::{CountryTaxPolicy, TaxAssignmentError, claim, state};
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_country_tax_state::{
            BillingCountryTaxState as State, COLLECTION_NAME, CountryTaxOperation,
            CountryTaxReadiness as Status, CountryTaxReceipt,
        },
        billing_profile::{BillingProfile, BillingProfileSyncStatus},
        billing_tax_profile::BillingTaxProfile,
        billing_wallet::BillingWallet,
        credits::Credits,
    },
    services::{
        billing::{
            lago_client::{LagoApi, LagoTaxConfig},
            provisioning, taxes,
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
    uncertain_write: bool,
    receipt_known: bool,
}
async fn acquire(db: &Database, owner: &str, force: bool) -> AppResult<Option<Claim>> {
    let token = uuid::Uuid::new_v4().to_string();
    acquire_with_token(db, owner, force, &token).await
}
async fn acquire_with_token(
    db: &Database,
    owner: &str,
    force: bool,
    token: &str,
) -> AppResult<Option<Claim>> {
    let context = (db, owner, token);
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
            // With a pending operation, matching managed provenance is written
            // only by remember_receipt after exact receipt/request validation.
            // A new operation cannot be created over managed provenance: the
            // managed-tax guard holds first, or admin baseline recovery clears
            // it before reevaluation. Retain receipt knowledge across claims.
            let receipt_known = value.pending_operation.as_ref().is_some_and(|op| {
                value.managed_country.as_deref() == Some(op.expected_customer_country.as_str())
                    && value.managed_tax_code.as_deref() == Some(op.tax_code.as_str())
            });
            let existing_uncertain_operation = value.pending_operation.is_some() && !receipt_known;
            Ok(Some(Claim {
                token: (*token).to_owned(),
                state: value,
                profile,
                wallet,
                uncertain_write: existing_uncertain_operation,
                receipt_known,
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
#[derive(Clone, Copy, PartialEq, Eq)]
enum PublishOutcome {
    Committed,
    ClaimOrRevisionLost,
    TaxFenceLost,
}
#[derive(Debug)]
struct TaxFenceLost;

async fn publish_with_actor(
    db: &Database,
    c: &mut Claim,
    next: State,
    quiet: bool,
    key: &[u8],
    actor: Option<(&crate::services::audit_service::AuditActor, &str)>,
) -> AppResult<bool> {
    Ok(
        publish_with_fence(db, c, next, quiet, key, actor, None).await?
            == PublishOutcome::Committed,
    )
}

async fn publish_with_fence(
    db: &Database,
    c: &mut Claim,
    next: State,
    quiet: bool,
    key: &[u8],
    actor: Option<(&crate::services::audit_service::AuditActor, &str)>,
    ready_fence: Option<(&taxes::TaxCapture, &BillingTaxProfile)>,
) -> AppResult<PublishOutcome> {
    let context = (db, &c.token, &c.state, &next, key, actor, ready_fence);
    let written=transaction_service::run_db_only(db,&context,|tx,x|Box::pin(async move {
        let (db,token,old,next,key,actor,ready_fence)=x;
        crate::services::erasure_admission::fence_in_session(db,&old.owner_id,tx).await?;
        // An actual token-qualified common write fences late completions and
        // competes with expiry/reacquisition. Reading the claim alone is unsafe.
        let own=db.collection::<Document>(crate::models::billing_lago_customer_claim::COLLECTION_NAME).update_one(
            doc! {"_id":&old.owner_id,"token":*token},doc! {"$inc":{"completion_fence":1_i64}}).session(&mut *tx).await?;
        if own.matched_count!=1{return Ok(None)}
        let current=db.collection::<State>(COLLECTION_NAME).find_one(doc! {"owner_id":&old.owner_id}).session(&mut *tx).await?;
        if current.as_ref().is_some_and(|s|s.revision!=old.revision){return Ok(None)}
        let live=db.collection::<Document>("users").update_one(doc! {"_id":&old.owner_id,"is_active":{"$ne":false},"credit_funding_deleting":{"$ne":true}},doc! {"$inc":{"billing_profile_fence":1_i64}}).session(&mut *tx).await?;
        if live.matched_count!=1{return Ok(None)}
        if let Some((capture,published))=ready_fence
            && !taxes::fence_published_in_session(db,tx,capture,published).await? {
            // A typed error aborts all writes in this transaction; the caller
            // publishes the retry state in a separate token-qualified transaction.
            return Err(AppError::DatabaseError(mongodb::error::Error::custom(TaxFenceLost)));
        }
        let stored=state::save_state(db,tx,(*next).clone(),key).await?;
        if let Some((actor,reason))=actor {
            crate::services::audit_service::log_actor_event_in_session(db,tx,key,actor,"billing_country_tax_reverify_requested",
                serde_json::json!({"owner_id":old.owner_id,"previous_status":old.status,"previous_managed_country":old.managed_country,"previous_managed_tax_code":old.managed_tax_code,"reason":reason})).await?;
        }
        if !quiet{claim::release_in_session(db,tx,&old.owner_id,token).await?;}
        Ok(Some(stored))
    })).await;
    let written = match written {
        Err(AppError::DatabaseError(error)) if error.get_custom::<TaxFenceLost>().is_some() => {
            return Ok(PublishOutcome::TaxFenceLost);
        }
        result => result?,
    };
    if let Some(stored) = written {
        c.state = stored;
        return Ok(PublishOutcome::Committed);
    }
    if !quiet {
        claim::release(db, &c.wallet.owner_id, &c.token).await?;
    }
    Ok(PublishOutcome::ClaimOrRevisionLost)
}
fn status(c: &Claim, value: Status, reason: &str) -> State {
    let mut next = c.state.clone();
    next.status = value;
    next.reason = reason.into();
    next.lago_customer_id = c.wallet.lago_customer_id.clone();
    next.evaluated_profile_version = c.profile.as_ref().map_or(0, |p| p.version);
    next.country = state::country(c.profile.as_ref());
    next.pending_checkout_id = None;
    next.next_retry_at = match value {
        Status::PendingEvaluation | Status::ProviderRetryPending => {
            Some(Utc::now() + Duration::seconds(60))
        }
        Status::TaxAssignmentUnsupported | Status::PolicyMisconfigured => {
            Some(Utc::now() + Duration::seconds(300))
        }
        _ => None,
    };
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
fn validated_config(
    c: &Claim,
    p: &CountryTaxPolicy,
    config: &LagoTaxConfig,
) -> AppResult<BillingTaxProfile> {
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
    )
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
fn has_mismatched_configured_sg_rate(
    taxes: &[(String, Credits)],
    policy: &CountryTaxPolicy,
) -> bool {
    taxes.iter().any(|(code, rate)| {
        Some(code.as_str()) == policy.tax_code.as_deref()
            && Some(*rate) != policy.expected_rate_percent
    })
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
fn policy_matches_operation(op: &CountryTaxOperation, policy: &CountryTaxPolicy) -> bool {
    policy.tax_code.as_deref() == Some(op.tax_code.as_str())
        && op.expected_rate_percent.parse::<Credits>().ok() == policy.expected_rate_percent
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
struct ReadySnapshot<'a> {
    capture: &'a taxes::TaxCapture,
    resolved: BillingTaxProfile,
    ttl: u64,
}
async fn ready(
    db: &Database,
    lago: &dyn LagoApi,
    c: &mut Claim,
    reason: &str,
    managed: bool,
    key: &[u8],
    snapshot: ReadySnapshot<'_>,
) -> AppResult<()> {
    let ReadySnapshot {
        capture,
        resolved,
        ttl,
    } = snapshot;
    let expected_fingerprint = resolved.fingerprint.clone();
    let profile = taxes::publish_resolved(db, capture, resolved)
        .await?
        .filter(|p| p.fingerprint == expected_fingerprint)
        .ok_or_else(claim::unavailable)?;
    // Renew Stripe usage verification only off the charged hot path.
    if capture.wallet.stripe_enrollment.is_some() {
        super::super::purchases::ensure_usage_period(db, lago, &capture.wallet).await?;
    }
    #[cfg(test)]
    super::test_point(super::TestPhase::AfterTaxCachePublished).await;
    let mut next = status(c, Status::Ready, reason);
    next.pending_operation = None;
    next.verified_country = next.country.clone();
    next.effective_tax_fingerprint = Some(profile.fingerprint.clone());
    next.next_retry_at = Some(
        Utc::now()
            .checked_add_signed(
                Duration::try_seconds(
                    i64::try_from(ttl.max(900)).map_err(|_| claim::unavailable())?,
                )
                .ok_or_else(claim::unavailable)?,
            )
            .ok_or_else(claim::unavailable)?,
    );
    next.attempts = 0;
    if managed {
        next.managed_country = Some("SG".into());
        next.managed_tax_code = c
            .state
            .pending_operation
            .as_ref()
            .map(|p| p.tax_code.clone());
    }
    match publish_with_fence(db, c, next, false, key, None, Some((capture, &profile))).await? {
        PublishOutcome::Committed => Ok(()),
        PublishOutcome::ClaimOrRevisionLost => Err(claim::unavailable()),
        PublishOutcome::TaxFenceLost => {
            let mut retry = status(c, Status::ProviderRetryPending, "provider_retry_pending");
            retry.effective_tax_fingerprint = None;
            retry.next_retry_at = Some(Utc::now() + Duration::seconds(60));
            publish(db, c, retry, false, key).await?;
            Err(claim::unavailable())
        }
    }
}
fn held(status: Status) -> bool {
    matches!(
        status,
        Status::CountryChangeReviewRequired
            | Status::TaxConfigConflict
            | Status::EuAutoTaxGuardHeld
    )
}
async fn remember_receipt(
    db: &Database,
    c: &mut Claim,
    r: &CountryTaxReceipt,
    key: &[u8],
) -> AppResult<bool> {
    let op = c
        .state
        .pending_operation
        .as_ref()
        .ok_or_else(claim::unavailable)?;
    if r.request != *op
        || !matches!(
            r.outcome.as_str(),
            "applied" | "conflict_existing" | "conflict_context"
        )
    {
        return Err(claim::unavailable());
    }
    c.receipt_known = true;
    c.uncertain_write = false; // Future tax mutation under this immutable ID is settled.
    if r.outcome == "applied" {
        let mut next = c.state.clone();
        next.managed_country = Some(op.expected_customer_country.clone());
        next.managed_tax_code = Some(op.tax_code.clone());
        if next.managed_country != c.state.managed_country
            || next.managed_tax_code != c.state.managed_tax_code
        {
            return publish(db, c, next, true, key).await;
        }
    }
    Ok(true)
}
async fn receipt_conflict(db: &Database, c: &mut Claim, key: &[u8]) -> AppResult<()> {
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
async fn receipt(
    db: &Database,
    lago: &dyn LagoApi,
    c: &mut Claim,
    p: &CountryTaxPolicy,
    r: CountryTaxReceipt,
    key: &[u8],
    ttl: u64,
) -> AppResult<()> {
    if !remember_receipt(db, c, &r, key).await? {
        return Ok(());
    }
    let op = c
        .state
        .pending_operation
        .as_ref()
        .ok_or_else(claim::unavailable)?
        .clone();
    let snapshot_current = state::country(c.profile.as_ref()).as_deref()
        == Some(op.expected_customer_country.as_str())
        && c.state.evaluated_profile_version == c.profile.as_ref().map_or(0, |p| p.version);
    if r.draft_refresh_pending {
        if !snapshot_current || r.outcome != "applied" {
            let mut next = status(
                c,
                Status::TaxConfigConflict,
                "committed_refresh_context_changed",
            );
            next.effective_tax_fingerprint = None;
            publish(db, c, next, false, key).await?;
            return Ok(());
        }
        return Err(claim::unavailable());
    }
    let policy_current = policy_matches_operation(&op, p);
    if !snapshot_current || !policy_current || r.outcome != "applied" {
        return receipt_conflict(db, c, key).await;
    }
    let tax_capture = taxes::begin_capture(db, &c.wallet).await?;
    let config = lago
        .tax_config(
            &c.wallet.lago_customer_id,
            c.wallet
                .lago_subscription_id
                .as_deref()
                .ok_or_else(claim::unavailable)?,
        )
        .await?;
    let resolved = match validated_config(c, p, &config) {
        Ok(resolved) => resolved,
        Err(_) => return receipt_conflict(db, c, key).await,
    };
    let snapshot = ReadySnapshot {
        capture: &tax_capture,
        resolved,
        ttl,
    };
    let actual = match taxes_at(&config.customer) {
        Ok(v) => v,
        Err(_) => return receipt_conflict(db, c, key).await,
    };
    if r.outcome == "applied"
        && operation_context_matches(&op, &config)
        && actual.len() == 1
        && actual[0].0 == op.tax_code
        && actual[0].1
            == op
                .expected_rate_percent
                .parse()
                .map_err(|_| claim::unavailable())?
    {
        return ready(db, lago, c, "sg_gst_auto_assigned", true, key, snapshot).await;
    }
    receipt_conflict(db, c, key).await
}
async fn evaluate(
    db: &Database,
    lago: &dyn LagoApi,
    c: &mut Claim,
    p: &CountryTaxPolicy,
    key: &[u8],
    ttl: u64,
) -> AppResult<()> {
    if held(c.state.status) {
        claim::release(db, &c.wallet.owner_id, &c.token).await?;
        return Ok(());
    }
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
        match lago
            .country_tax_receipt(&op.operation_id, &op.customer_external_id, p)
            .await
        {
            Ok(Some(r)) if !r.draft_refresh_pending => {
                taxes::invalidate_owner(db, &c.wallet.owner_id).await?;
                return receipt(db, lago, c, p, r, key, ttl).await;
            }
            Ok(Some(r)) => {
                if r.request != op || r.outcome != "applied" {
                    return Err(claim::unavailable());
                }
                if !remember_receipt(db, c, &r, key).await? {
                    return Ok(());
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
        let next = if c.state.pending_operation.is_some() {
            status(
                c,
                Status::TaxConfigConflict,
                "immutable_pending_country_missing",
            )
        } else {
            status(c, Status::MissingBillingCountry, "missing_billing_country")
        };
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    let tax_capture = taxes::begin_capture(db, &c.wallet).await?;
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
    let resolved = match validated_config(c, p, &config) {
        Ok(resolved) => resolved,
        Err(_) => {
            let next = status(
                c,
                Status::TaxConfigConflict,
                "seller_or_customer_context_mismatch",
            );
            publish(db, c, next, false, key).await?;
            return Ok(());
        }
    };
    let snapshot = ReadySnapshot {
        capture: &tax_capture,
        resolved,
        ttl,
    };
    if config.customer["country"].as_str() != country.as_deref() {
        let next = status(
            c,
            if c.state.pending_operation.is_some() {
                Status::TaxConfigConflict
            } else {
                Status::ProviderRetryPending
            },
            "canonical_country_sync_pending",
        );
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    let customer = taxes_at(&config.customer)?;
    if let Some(managed) = &c.state.managed_tax_code
        && (customer.len() != 1
            || customer[0].0 != *managed
            || (p.tax_code.as_deref() == Some(managed.as_str())
                && p.expected_rate_percent != Some(customer[0].1)))
    {
        let next = status(
            c,
            Status::TaxConfigConflict,
            "managed_tax_removed_or_changed",
        );
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    let covered = full_plan_coverage(&config)?;
    if let Some(op) = c.state.pending_operation.as_ref()
        && (!operation_context_matches(op, &config)
            || !policy_matches_operation(op, p)
            || (!committed_refresh_pending && covered)
            || (committed_refresh_pending && !exact_code(&customer, p))
            || (!committed_refresh_pending && !customer.is_empty()))
    {
        let next = status(
            c,
            Status::TaxConfigConflict,
            "immutable_pending_context_or_operator_change",
        );
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    if covered && c.state.pending_operation.is_none() {
        return ready(
            db,
            lago,
            c,
            "preserved_higher_priority_plan_or_charge_tax",
            false,
            key,
            snapshot,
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
                snapshot,
            )
            .await;
        }
        let next = status(c, Status::NonSgReviewRequired, "non_sg_review_required");
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    if has_mismatched_configured_sg_rate(&customer, p) {
        let mut next = status(c, Status::TaxConfigConflict, "configured_tax_rate_mismatch");
        next.effective_tax_fingerprint = None;
        publish(db, c, next, false, key).await?;
        return Ok(());
    }
    if c.state.pending_operation.is_none() && !customer.is_empty() {
        return ready(
            db,
            lago,
            c,
            if c.state.managed_tax_code.is_some() {
                "sg_gst_auto_assigned"
            } else if exact_code(&customer, p) {
                "sg_customer_already_assigned"
            } else {
                "preserved_operator_customer_tax_override"
            },
            false,
            key,
            snapshot,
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
            snapshot,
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
    let capable = if p.auth_configured() {
        lago.country_tax_capability(p).await
    } else {
        Err(TaxAssignmentError::Unsupported)
    };
    let capable = match capable {
        Ok(value) => value,
        Err(TaxAssignmentError::Unsupported) => false,
        Err(_) => return Err(claim::unavailable()),
    };
    if !capable {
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
            && t["applied_to_organization"] == false
            && t.get("rate")
                .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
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
    // Exact replay of a committed receipt can repair refresh work but cannot
    // mutate taxes again. A replay transport failure is therefore readback work.
    c.uncertain_write = !c.receipt_known;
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
            let quiet = !c.receipt_known
                && !matches!(
                    other,
                    Ok(Err(
                        TaxAssignmentError::Definite | TaxAssignmentError::Unsupported
                    ))
                );
            c.uncertain_write = quiet;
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
    reconcile_before(
        db,
        lago,
        owner,
        p,
        key,
        ttl,
        tokio::time::Instant::now() + std::time::Duration::from_secs(30),
    )
    .await
}
async fn reconcile_before(
    db: &Database,
    lago: &dyn LagoApi,
    owner: &str,
    p: &CountryTaxPolicy,
    key: &[u8],
    ttl: u64,
    deadline: tokio::time::Instant,
) -> AppResult<()> {
    if !p.enabled {
        return Ok(());
    }
    let now = tokio::time::Instant::now();
    if now >= deadline {
        return Err(claim::unavailable());
    }
    let remaining = deadline.saturating_duration_since(now);
    // Cleanup shares the caller's deadline; a stalled database cannot spend
    // the time reserved for later sweep tiers. The claim TTL bounds uncertainty.
    let cleanup_reserve = (remaining / 4).min(std::time::Duration::from_secs(1));
    let work_deadline = deadline - cleanup_reserve;
    let token = uuid::Uuid::new_v4().to_string();
    let acquired = tokio::time::timeout_at(work_deadline, async {
        #[cfg(test)]
        super::test_point_for_owner(super::TestPhase::DuringAcquire, owner).await;
        acquire_with_token(db, owner, false, &token).await
    })
    .await;
    let Some(mut c) = (match acquired {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return Err(error),
        Err(_) => {
            // The dropped acquisition may have committed on the wire. Retain
            // its token so cleanup can never release a successor's claim.
            let _ = tokio::time::timeout_at(deadline, claim::release(db, owner, &token)).await;
            return Err(claim::unavailable());
        }
    }) else {
        return Ok(());
    };
    let result =
        tokio::time::timeout_at(work_deadline, evaluate(db, lago, &mut c, p, key, ttl)).await;
    if matches!(result, Ok(Ok(()))) {
        return Ok(());
    }
    let recovery = tokio::time::timeout_at(deadline, async {
        #[cfg(test)]
        super::test_point_for_owner(super::TestPhase::DuringRecovery, owner).await;
        let current = db
            .collection::<State>(COLLECTION_NAME)
            .find_one(doc! {"owner_id":owner})
            .await?;
        if current.as_ref().map_or(0, |value| value.revision) != c.state.revision {
            // A human save/hold won after acquisition. Never replace its decision
            // with this evaluation's error; publication also checks revision/token.
            if !c.uncertain_write {
                claim::release(db, owner, &c.token).await?;
            }
            return match result {
                Ok(Err(error)) => Err(error),
                _ => Err(claim::unavailable()),
            };
        }
        // Reads cannot acquire an uncertain-write quiet window. Held state is
        // never released by ordinary error handling; publication also fences a
        // concurrent human/admin revision change.
        if held(c.state.status) {
            if !c.uncertain_write {
                claim::release(db, owner, &c.token).await?;
            }
        } else {
            let mut next = if c.state.status == Status::Ready
                && c.state.pending_operation.is_none()
                && !c.uncertain_write
            {
                c.state.clone()
            } else {
                status(&c, Status::ProviderRetryPending, "provider_retry_pending")
            };
            next.next_retry_at =
                Some(Utc::now() + Duration::seconds(if c.uncertain_write { 120 } else { 60 }));
            let quiet = c.uncertain_write;
            publish(db, &mut c, next, quiet, key).await?;
            // A lost publication (for example a concurrent human hold) must not
            // leave a read-only claim active until its120s expiry.
            if !quiet {
                claim::release(db, owner, &c.token).await?;
            }
        }
        match result {
            Ok(Err(e)) => Err(e),
            _ => Err(claim::unavailable()),
        }
    })
    .await;
    match recovery {
        Ok(result) => result,
        Err(_) => {
            tracing::warn!(
                owner_id = owner,
                uncertain_write = c.uncertain_write,
                "Country tax recovery reached its deadline; claim TTL preserves fail-closed ordering"
            );
            Err(claim::unavailable())
        }
    }
}
const MAX_SWEEP_OWNERS: i64 = 64;
const TOTAL_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);
const LEGACY_SCAN_PAGE_SIZE: i64 = 128;
const LOWER_TIER_OWNER_RESERVE: i64 = 16;
const LOWER_TIER_TIME_RESERVE: std::time::Duration = std::time::Duration::from_secs(5);
const LEGACY_MAX_TIME: std::time::Duration = std::time::Duration::from_secs(8);

#[derive(Clone, Copy)]
pub(crate) struct SweepLimits {
    pub(crate) max_owners: i64,
    pub(crate) total_budget: std::time::Duration,
    pub(crate) legacy_page_size: i64,
    pub(crate) lower_tier_owner_reserve: i64,
    pub(crate) lower_tier_time_reserve: std::time::Duration,
    pub(crate) legacy_max_time: std::time::Duration,
    pub(crate) legacy_query_timeout: std::time::Duration,
}
impl Default for SweepLimits {
    fn default() -> Self {
        Self {
            max_owners: MAX_SWEEP_OWNERS,
            total_budget: TOTAL_BUDGET,
            legacy_page_size: LEGACY_SCAN_PAGE_SIZE,
            lower_tier_owner_reserve: LOWER_TIER_OWNER_RESERVE,
            lower_tier_time_reserve: LOWER_TIER_TIME_RESERVE,
            legacy_max_time: LEGACY_MAX_TIME,
            legacy_query_timeout: std::time::Duration::from_secs(3),
        }
    }
}
static CURSORS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> =
    std::sync::OnceLock::new();

enum DiscoveryError {
    Timeout,
    Hard(AppError),
}
impl From<mongodb::error::Error> for DiscoveryError {
    fn from(error: mongodb::error::Error) -> Self {
        if matches!(error.kind.as_ref(), mongodb::error::ErrorKind::Command(command)
            if command.code == 50 || command.code_name == "MaxTimeMSExpired")
        {
            Self::Timeout
        } else {
            Self::Hard(error.into())
        }
    }
}

async fn legacy_page(
    db: &Database,
    last: Option<String>,
    size: i64,
    timeout: std::time::Duration,
) -> Result<(Vec<Document>, std::collections::HashSet<String>), DiscoveryError> {
    // A zero timeout is also the deterministic test boundary: no query runs.
    if timeout.is_zero() {
        return Err(DiscoveryError::Timeout);
    }
    let query = async {
        let filter = last.map_or_else(Document::new, |last| doc! {"_id":{"$gt":last}});
        // Bound raw primary-index work before inspecting subscription eligibility.
        let page: Vec<Document> = db
            .collection::<Document>(crate::models::billing_wallet::COLLECTION_NAME)
            .find(filter)
            .sort(doc! {"_id":1})
            .hint(mongodb::options::Hint::Name("_id_".into()))
            .projection(doc! {"_id":1,"owner_id":1,"lago_subscription_id":1})
            .limit(size)
            .max_time(timeout)
            .await?
            .try_collect()
            .await?;
        let candidates: Vec<String> = page
            .iter()
            .filter(|row| {
                row.get_str("lago_subscription_id")
                    .is_ok_and(|id| !id.is_empty())
            })
            .filter_map(|row| row.get_str("owner_id").ok().map(str::to_owned))
            .collect();
        let mut eligible = std::collections::HashSet::new();
        if candidates.is_empty() {
            return Ok((page, eligible));
        }
        let existing: Vec<Document> = db
            .collection::<Document>(COLLECTION_NAME)
            .find(doc! {"owner_id":{"$in":&candidates}})
            .projection(doc! {"owner_id":1,"_id":0})
            .max_time(timeout)
            .await?
            .try_collect()
            .await?;
        let existing: std::collections::HashSet<&str> = existing
            .iter()
            .filter_map(|row| row.get_str("owner_id").ok())
            .collect();
        let missing: Vec<&str> = candidates
            .iter()
            .map(String::as_str)
            .filter(|owner| !existing.contains(owner))
            .collect();
        // The normal steady-state page ends here, without owner/erasure reads.
        if missing.is_empty() {
            return Ok((page, eligible));
        }
        let live: Vec<Document> = db.collection::<Document>(crate::models::user::COLLECTION_NAME)
            .find(doc! {"_id":{"$in":missing},"is_active":{"$ne":false},"credit_funding_deleting":{"$ne":true}})
            .projection(doc! {"_id":1}).max_time(timeout).await?.try_collect().await?;
        let live: Vec<&str> = live
            .iter()
            .filter_map(|row| row.get_str("_id").ok())
            .collect();
        if live.is_empty() {
            return Ok((page, eligible));
        }
        let erased: Vec<Document> = db
            .collection::<Document>(crate::services::erasure_admission::COLLECTION)
            .find(doc! {"_id":{"$in":&live},"erasure_accepted":true})
            .projection(doc! {"_id":1})
            .max_time(timeout)
            .await?
            .try_collect()
            .await?;
        let erased: std::collections::HashSet<&str> = erased
            .iter()
            .filter_map(|row| row.get_str("_id").ok())
            .collect();
        let live: std::collections::HashSet<&str> =
            live.into_iter().filter(|id| !erased.contains(id)).collect();
        for row in &page {
            if row
                .get_str("lago_subscription_id")
                .is_ok_and(|id| !id.is_empty())
                && row
                    .get_str("owner_id")
                    .is_ok_and(|owner| live.contains(owner))
            {
                let id = row
                    .get_str("_id")
                    .map_err(|_| DiscoveryError::Hard(claim::unavailable()))?;
                eligible.insert(id.to_owned());
            }
        }
        Ok::<_, DiscoveryError>((page, eligible))
    };
    tokio::time::timeout(timeout, query)
        .await
        .map_err(|_| DiscoveryError::Timeout)?
}

pub(crate) async fn reconcile_due(
    db: &Database,
    lago: &dyn LagoApi,
    p: &CountryTaxPolicy,
    key: &[u8],
    ttl: u64,
) -> AppResult<u64> {
    reconcile_due_with_limits(db, lago, p, key, ttl, SweepLimits::default()).await
}

pub(crate) async fn reconcile_due_with_limits(
    db: &Database,
    lago: &dyn LagoApi,
    p: &CountryTaxPolicy,
    key: &[u8],
    ttl: u64,
    limits: SweepLimits,
) -> AppResult<u64> {
    if !p.enabled {
        return Ok(0);
    }
    let deadline = tokio::time::Instant::now() + limits.total_budget;
    let mut visited = 0_i64;
    let mut count = 0_u64;
    for status in [
        "pending_evaluation",
        "provider_retry_pending",
        "legacy_wallets",
        "tax_assignment_unsupported",
        "policy_misconfigured",
        "ready",
    ] {
        if visited >= limits.max_owners
            || tokio::time::Instant::now() >= deadline
            || !super::super::reconcile::continue_reconcile()
        {
            break;
        }
        if status == "legacy_wallets" {
            let visit_cap = (limits.max_owners - limits.lower_tier_owner_reserve).max(0);
            if visited >= visit_cap {
                continue;
            }
            let now = tokio::time::Instant::now();
            let remaining = deadline.saturating_duration_since(now);
            let budget = if remaining <= limits.lower_tier_time_reserve {
                remaining / 3
            } else {
                remaining
                    .saturating_sub(limits.lower_tier_time_reserve)
                    .min(limits.legacy_max_time)
            };
            let legacy_deadline = now + budget;
            let query_timeout = budget.min(limits.legacy_query_timeout);
            let cursors = CURSORS.get_or_init(Default::default);
            let last = cursors
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(db.name())
                .cloned();
            let (page, eligible) = match legacy_page(
                db,
                last,
                limits.legacy_page_size,
                query_timeout,
            )
            .await
            {
                Ok(page) => page,
                Err(DiscoveryError::Timeout) => {
                    tracing::warn!(
                        database = db.name(),
                        "Country tax legacy discovery timed out; lower tiers retain their budget"
                    );
                    continue;
                }
                Err(DiscoveryError::Hard(error)) => return Err(error),
            };
            let exhausted = page.len() < limits.legacy_page_size as usize;
            let mut cursor_id = None;
            let mut completed_page = true;
            for row in &page {
                let id = row.get_str("_id").map_err(|_| claim::unavailable())?;
                if eligible.contains(id) {
                    if visited >= visit_cap
                        || tokio::time::Instant::now() >= legacy_deadline
                        || !super::super::reconcile::continue_reconcile()
                    {
                        completed_page = false;
                        break;
                    }
                    visited += 1;
                    let owner = row.get_str("owner_id").map_err(|_| claim::unavailable())?;
                    if reconcile_before(db, lago, owner, p, key, ttl, legacy_deadline)
                        .await
                        .is_ok()
                    {
                        count += 1;
                    }
                }
                // Filtered rows advance too; an unattempted eligible row never does.
                cursor_id = Some(id);
            }
            let mut cursors = cursors.lock().unwrap_or_else(|e| e.into_inner());
            if completed_page && exhausted {
                cursors.remove(db.name());
            } else if let Some(id) = cursor_id {
                cursors.insert(db.name().to_owned(), id.to_owned());
            }
            continue;
        }
        let mut filter = doc! {"status":status};
        if matches!(status, "pending_evaluation" | "provider_retry_pending") {
            filter.insert(
                "$or",
                vec![
                    doc! {"next_retry_at":null},
                    doc! {"next_retry_at":{"$lte":bson::DateTime::now()}},
                ],
            );
        } else {
            filter.insert("next_retry_at", doc! {"$lte":bson::DateTime::now()});
        }
        let mut cursor = db
            .collection::<State>(COLLECTION_NAME)
            .find(filter)
            .sort(doc! {"next_retry_at":1,"_id":1})
            .limit(limits.max_owners - visited)
            .await?;
        while visited < limits.max_owners
            && tokio::time::Instant::now() < deadline
            && super::super::reconcile::continue_reconcile()
        {
            let Some(value) = cursor.try_next().await? else {
                break;
            };
            visited += 1;
            if reconcile_before(db, lago, &value.owner_id, p, key, ttl, deadline)
                .await
                .is_ok()
            {
                count += 1;
            }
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
fn qualified_baseline(
    c: &Claim,
    policy: &CountryTaxPolicy,
    config: &LagoTaxConfig,
) -> AppResult<bool> {
    if validated_config(c, policy, config).is_err() {
        return Ok(false);
    }
    let canonical = state::country(c.profile.as_ref());
    if canonical.is_none() || config.customer["country"].as_str() != canonical.as_deref() {
        return Ok(false);
    }
    let customer = taxes_at(&config.customer)?;
    let entity = taxes_at(&config.billing_entity)?;
    if canonical.as_deref() != Some("SG")
        && customer.iter().any(|(code, _)| {
            Some(code.as_str()) == policy.tax_code.as_deref()
                || Some(code.as_str()) == c.state.managed_tax_code.as_deref()
                || c.state
                    .pending_operation
                    .as_ref()
                    .is_some_and(|op| op.tax_code == *code)
        })
    {
        return Ok(false);
    }
    // The configured SG code with a different rate is drift, not an operator
    // exemption. Explicit other customer overrides, including0%, remain valid.
    if canonical.as_deref() == Some("SG") && has_mismatched_configured_sg_rate(&customer, policy) {
        return Ok(false);
    }
    Ok(!customer.is_empty()
        || full_plan_coverage(config)?
        || (canonical.as_deref() == Some("SG") && exact_code(&entity, policy)))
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
    // All fallible read-only validation is inside this result scope. One exact
    // token-qualified release handles every error, including parse/DB errors.
    let result = async {
        if c.state.status == Status::Ready {
            return Err(AppError::Conflict(
                "Country tax readiness is not held".into(),
            ));
        }
        let mut pending_same_context = false;
        if let Some(op) = c.state.pending_operation.clone() {
            match lago
                .country_tax_receipt(&op.operation_id, &op.customer_external_id, policy)
                .await
            {
                Err(_) => return Err(claim::unavailable()),
                Ok(Some(r)) => {
                    if !remember_receipt(db, &mut c, &r, key).await? {
                        return Err(AppError::Conflict(
                            "Country tax state changed during receipt verification".into(),
                        ));
                    }
                    if r.draft_refresh_pending {
                        return Err(AppError::Conflict(
                            "Pending draft refresh is incomplete".into(),
                        ));
                    }
                    let mut next = c.state.clone();
                    next.pending_operation = None;
                    if r.outcome == "applied" {
                        next.status = Status::TaxConfigConflict;
                        next.reason = "definitive_assignment_requires_review".into();
                        next.effective_tax_fingerprint = None;
                        next.next_retry_at = None;
                    }
                    if !publish(db, &mut c, next, true, key).await? {
                        return Err(AppError::Conflict(
                            "Country tax state changed during receipt verification".into(),
                        ));
                    }
                }
                Ok(None) => {
                    let config = lago
                        .tax_config(
                            &c.wallet.lago_customer_id,
                            c.wallet
                                .lago_subscription_id
                                .as_deref()
                                .ok_or_else(claim::unavailable)?,
                        )
                        .await?;
                    //404 cannot consume an immutable operation. Unchanged,
                    // unverified SG eligibility can resume that exact request.
                    pending_same_context = operation_context_matches(&op, &config)
                        && policy_matches_operation(&op, policy)
                        && !full_plan_coverage(&config)?
                        && state::country(c.profile.as_ref()).as_deref() == Some("SG")
                        && validated_config(&c, policy, &config).is_ok()
                        && c.state.managed_country.is_none()
                        && c.state.verified_country.is_none()
                        && taxes_at(&config.customer)?.is_empty()
                        && taxes_at(&config.billing_entity)?.is_empty();
                    if !pending_same_context {
                        return Err(AppError::Conflict(
                            "pending_operation_receipt_not_definitive: Pending operation outcome requires verification before reverify"
                                .into(),
                        ));
                    }
                }
            }
        }
        let needs_baseline = c.state.managed_country.is_some() || c.state.verified_country.is_some();
        let mut next = status(&c, Status::PendingEvaluation, "operator_reverify_requested");
        next.next_retry_at = None;
        next.attempts = 0;
        if needs_baseline && !pending_same_context {
            let config = lago
                .tax_config(
                    &c.wallet.lago_customer_id,
                    c.wallet
                        .lago_subscription_id
                        .as_deref()
                        .ok_or_else(claim::unavailable)?,
                )
                .await?;
            if !qualified_baseline(&c, policy, &config)? {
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
        let _ = reconcile_owner(db, lago, owner, policy, key, ttl).await;
        Ok(())
    }
    .await;
    if result.is_err() {
        claim::release(db, owner, &c.token).await?;
    }
    result
}

#[cfg(test)]
pub(crate) fn legacy_cursor(database: &str) -> Option<String> {
    CURSORS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(database)
        .cloned()
}
