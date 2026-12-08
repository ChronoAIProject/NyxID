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
                token: (*token).clone(),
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
async fn publish_with_actor(
    db: &Database,
    c: &mut Claim,
    next: State,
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
        if own.matched_count!=1{return Ok(None)}
        let current=db.collection::<State>(COLLECTION_NAME).find_one(doc! {"owner_id":&old.owner_id}).session(&mut *tx).await?;
        if current.as_ref().is_some_and(|s|s.revision!=old.revision){return Ok(None)}
        let live=db.collection::<Document>("users").update_one(doc! {"_id":&old.owner_id,"is_active":{"$ne":false},"credit_funding_deleting":{"$ne":true}},doc! {"$inc":{"billing_profile_fence":1_i64}}).session(&mut *tx).await?;
        if live.matched_count!=1{return Ok(None)}
        let stored=state::save_state(db,tx,(*next).clone(),key).await?;
        if let Some((actor,reason))=actor {
            crate::services::audit_service::log_actor_event_in_session(db,tx,key,actor,"billing_country_tax_reverify_requested",
                serde_json::json!({"owner_id":old.owner_id,"previous_status":old.status,"previous_managed_country":old.managed_country,"previous_managed_tax_code":old.managed_tax_code,"reason":reason})).await?;
        }
        if !quiet{claim::release_in_session(db,tx,&old.owner_id,token).await?;}
        Ok(Some(stored))
    })).await?;
    if let Some(stored) = written {
        c.state = stored;
        return Ok(true);
    }
    if !quiet {
        claim::release(db, &c.wallet.owner_id, &c.token).await?;
    }
    Ok(false)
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
    let mut next = status(c, Status::Ready, reason);
    next.pending_operation = None;
    next.verified_country = next.country.clone();
    next.effective_tax_fingerprint = Some(profile.fingerprint);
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
    publish(db, c, next, false, key).await?;
    Ok(())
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
    let Some(mut c) = acquire(db, owner, false).await? else {
        return Ok(());
    };
    let result = tokio::time::timeout_at(deadline, evaluate(db, lago, &mut c, p, key, ttl)).await;
    if matches!(result, Ok(Ok(()))) {
        return Ok(());
    }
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
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut visited = 0_i64;
    let mut count = 0_u64;
    // Equality prefixes use billing_country_tax_due. Human-action states never
    // enter this queue; lower tiers consume only unused actionable capacity.
    for status in [
        "pending_evaluation",
        "provider_retry_pending",
        "legacy_wallets",
        "tax_assignment_unsupported",
        "policy_misconfigured",
        "ready",
    ] {
        if visited >= 64
            || tokio::time::Instant::now() >= deadline
            || !super::super::reconcile::continue_reconcile()
        {
            break;
        }
        if status == "legacy_wallets" {
            // Keep independent databases' walks separate (including isolated test
            // databases). The cursor is scheduling only, never financial state.
            static CURSORS: std::sync::OnceLock<
                std::sync::Mutex<std::collections::HashMap<String, String>>,
            > = std::sync::OnceLock::new();
            let cursors = CURSORS.get_or_init(Default::default);
            let last = cursors.lock().unwrap().get(db.name()).cloned();
            let mut wallet_match = doc! {"lago_subscription_id":{"$type":"string","$ne":""}};
            if let Some(last) = last {
                wallet_match.insert("_id", doc! {"$gt":last});
            }
            let remaining = 64 - visited;
            let rows: Vec<Document> = db.collection::<Document>(crate::models::billing_wallet::COLLECTION_NAME)
                .aggregate(vec![
                    doc! {"$match":wallet_match},
                    doc! {"$sort":{"_id":1}},
                    doc! {"$lookup":{"from":COLLECTION_NAME,"localField":"owner_id","foreignField":"owner_id","as":"country_tax"}},
                    doc! {"$match":{"country_tax":{"$eq":[]}}},
                    doc! {"$lookup":{"from":crate::models::user::COLLECTION_NAME,"localField":"owner_id","foreignField":"_id","as":"owner_doc"}},
                    doc! {"$match":{"owner_doc.0":{"$exists":true},"owner_doc.0.is_active":{"$ne":false},"owner_doc.0.credit_funding_deleting":{"$ne":true}}},
                    doc! {"$lookup":{"from":crate::services::erasure_admission::COLLECTION,"localField":"owner_id","foreignField":"_id","as":"erasure_fence"}},
                    doc! {"$match":{"erasure_fence.erasure_accepted":{"$ne":true}}},
                    doc! {"$project":{"_id":1,"owner_id":1}},
                    doc! {"$limit":remaining},
                ])
                .max_time(deadline.saturating_duration_since(tokio::time::Instant::now()))
                .await?.try_collect().await?;
            let exhausted = rows.len() < remaining as usize;
            let mut completed = true;
            for row in rows {
                if visited >= 64
                    || tokio::time::Instant::now() >= deadline
                    || !super::super::reconcile::continue_reconcile()
                {
                    completed = false;
                    break;
                }
                let id = row.get_str("_id").map_err(|_| claim::unavailable())?;
                let owner = row.get_str("owner_id").map_err(|_| claim::unavailable())?;
                cursors
                    .lock()
                    .unwrap()
                    .insert(db.name().to_owned(), id.to_owned());
                visited += 1;
                if reconcile_before(db, lago, owner, p, key, ttl, deadline)
                    .await
                    .is_ok()
                {
                    count += 1;
                }
            }
            if exhausted && completed {
                cursors.lock().unwrap().remove(db.name());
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
            .limit(64 - visited)
            .await?;
        while visited < 64
            && tokio::time::Instant::now() < deadline
            && super::super::reconcile::continue_reconcile()
        {
            let Some(value) = cursor.try_next().await? else {
                break;
            };
            visited += 1;
            // Timeout includes evaluation, then token-qualified cleanup runs;
            // dropping the entire owner future would leak read-only claims.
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
