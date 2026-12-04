use super::claim;
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_country_tax_state::{
            BillingCountryTaxState as State, COLLECTION_NAME, CountryTaxReadiness as Status,
        },
        billing_profile::BillingProfile,
        billing_topup_session::{BillingTopUpSession, StripeCheckoutParamsVersion},
        billing_wallet::BillingWallet,
    },
    services::transaction_service,
};
use bson::{Document, doc};
use chrono::Utc;
use mongodb::{ClientSession, Database};

pub(super) fn fresh_state(owner: &str, customer: &str) -> State {
    State {
        id: uuid::Uuid::new_v4().to_string(),
        owner_id: owner.into(),
        status: Status::PendingEvaluation,
        reason: "pending_evaluation".into(),
        revision: 0,
        lago_customer_id: customer.into(),
        evaluated_profile_version: 0,
        country: None,
        verified_country: None,
        managed_country: None,
        managed_tax_code: None,
        effective_tax_fingerprint: None,
        pending_checkout_id: None,
        pending_operation: None,
        attempts: 0,
        next_retry_at: None,
        updated_at: Utc::now(),
    }
}
pub(super) fn country(profile: Option<&BillingProfile>) -> Option<String> {
    profile
        .and_then(|p| p.address.as_ref())
        .map(|a| a.country.clone())
}
pub(super) async fn invalidate_in_session(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
) -> AppResult<()> {
    db.collection::<Document>(crate::models::billing_wallet::COLLECTION_NAME).update_one(doc! {"owner_id":owner},
        doc! {"$inc":{"tax_generation":1_i64},"$unset":{"stripe_enrollment.usage_verified_until":""}}).session(&mut *tx).await?;
    db.collection::<Document>(crate::models::billing_tax_profile::COLLECTION_NAME)
        .update_many(
            doc! {"owner_id":owner},
            doc! {"$set":{"fetched_at":bson::DateTime::from_millis(0)},"$inc":{"revision":1_i64}},
        )
        .session(&mut *tx)
        .await?;
    Ok(())
}
fn semantic_change(old: &State, next: &State) -> bool {
    old.status != next.status
        || old.reason != next.reason
        || old.lago_customer_id != next.lago_customer_id
        || old.country != next.country
        || old.evaluated_profile_version != next.evaluated_profile_version
        || old.verified_country != next.verified_country
        || old.managed_country != next.managed_country
        || old.managed_tax_code != next.managed_tax_code
        || old.effective_tax_fingerprint != next.effective_tax_fingerprint
        || old.pending_checkout_id != next.pending_checkout_id
        || old.pending_operation != next.pending_operation
}
pub(super) async fn save_state(
    db: &Database,
    tx: &mut ClientSession,
    mut value: State,
    key: &[u8],
) -> AppResult<State> {
    let rows = db.collection::<State>(COLLECTION_NAME);
    let old = rows
        .find_one(doc! {"owner_id":&value.owner_id})
        .session(&mut *tx)
        .await?;
    let changed = old
        .as_ref()
        .is_none_or(|prior| semantic_change(prior, &value));
    let revision = old.as_ref().map_or(0, |prior| prior.revision);
    value.revision = if changed {
        revision
            .checked_add(1)
            .ok_or_else(|| AppError::Conflict("Country tax revision exhausted".into()))?
    } else {
        revision
    };
    value.updated_at = Utc::now();
    rows.replace_one(doc! {"owner_id":&value.owner_id}, &value)
        .upsert(true)
        .session(&mut *tx)
        .await?;
    if changed {
        crate::services::audit_service::log_system_event_in_session(db,tx,key,"billing_country_tax_readiness_updated",
            serde_json::json!({"owner_id":value.owner_id,"status":value.status,"reason":value.reason,"profile_version":value.evaluated_profile_version,"revision":value.revision})).await?;
    }
    Ok(value)
}
pub(crate) async fn profile_changed_in_session(
    db: &Database,
    tx: &mut ClientSession,
    old: Option<&BillingProfile>,
    next: &BillingProfile,
    enabled: bool,
    key: &[u8],
) -> AppResult<()> {
    if !enabled {
        return Ok(());
    }
    let wallet = db
        .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
        .find_one(doc! {"owner_id":&next.owner_id})
        .session(&mut *tx)
        .await?;
    let rows = db.collection::<State>(COLLECTION_NAME);
    let mut state = rows
        .find_one(doc! {"owner_id":&next.owner_id})
        .session(&mut *tx)
        .await?
        .unwrap_or_else(|| {
            fresh_state(
                &next.owner_id,
                wallet.as_ref().map_or("", |w| w.lago_customer_id.as_str()),
            )
        });
    let next_country = country(Some(next));
    if state.status == Status::Ready
        && state.country == next_country
        && old.is_some_and(|p| p.version == state.evaluated_profile_version)
    {
        state.evaluated_profile_version = next.version;
    } else {
        let held = matches!(
            state.status,
            Status::CountryChangeReviewRequired
                | Status::TaxConfigConflict
                | Status::EuAutoTaxGuardHeld
        );
        state.status = if held {
            state.status
        } else if (state.verified_country.is_some() && state.verified_country != next_country)
            || (state.managed_country.is_some() && state.managed_country != next_country)
        {
            Status::CountryChangeReviewRequired
        } else if next_country.is_none() {
            Status::MissingBillingCountry
        } else {
            Status::PendingEvaluation
        };
        state.reason = match state.status {
            Status::CountryChangeReviewRequired => "country_change_review_required",
            Status::MissingBillingCountry => "missing_billing_country",
            _ => "profile_changed",
        }
        .into();
        state.country = next_country;
        state.evaluated_profile_version = next.version;
        state.effective_tax_fingerprint = None;
        state.attempts = 0;
        state.next_retry_at = None;
        invalidate_in_session(db, tx, &next.owner_id).await?;
    }
    state.pending_checkout_id = None;
    save_state(db, tx, state, key).await.map(|_| ())
}
pub(crate) async fn terminal_capture_in_session(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    order: &str,
    enabled: bool,
    key: &[u8],
) -> AppResult<()> {
    if !enabled {
        return Ok(());
    }
    match crate::services::erasure_admission::fence_in_session(db, owner, tx).await {
        Ok(()) => {}
        Err(AppError::Conflict(_)) => return Ok(()),
        Err(e) => return Err(e),
    }
    let live = db
        .collection::<Document>("users")
        .update_one(
            doc! {"_id":owner,"is_active":{"$ne":false},"credit_funding_deleting":{"$ne":true}},
            doc! {"$inc":{"billing_profile_fence":1_i64}},
        )
        .session(&mut *tx)
        .await?;
    if live.matched_count != 1 {
        return Ok(());
    }
    let Some(mut value) = db
        .collection::<State>(COLLECTION_NAME)
        .find_one(
            doc! {"owner_id":owner,"pending_checkout_id":order,"status":"pending_checkout_capture"},
        )
        .session(&mut *tx)
        .await?
    else {
        return Ok(());
    };
    let profile = db
        .collection::<BillingProfile>(crate::models::billing_profile::COLLECTION_NAME)
        .find_one(doc! {"owner_id":owner})
        .session(&mut *tx)
        .await?;
    value.country = country(profile.as_ref());
    value.evaluated_profile_version = profile.as_ref().map_or(0, |p| p.version);
    value.status = if value.country.is_none() {
        Status::MissingBillingCountry
    } else {
        Status::PendingEvaluation
    };
    value.reason = if value.country.is_none() {
        "missing_billing_country"
    } else {
        "capture_terminal"
    }
    .into();
    value.pending_checkout_id = None;
    value.attempts = 0;
    value.next_retry_at = None;
    save_state(db, tx, value, key).await.map(|_| ())
}
pub(crate) async fn before_credit(
    db: &Database,
    order: &BillingTopUpSession,
    enabled: bool,
    key: &[u8],
) -> AppResult<()> {
    if !enabled {
        return Ok(());
    }
    let context = (db, order, key);
    transaction_service::run_db_only(db,&context,|tx,c|Box::pin(async move {
        let (db,order,key)=c;
        crate::services::erasure_admission::fence_in_session(db,&order.owner_id,tx).await?;
        let live=db.collection::<Document>("users").update_one(doc! {"_id":&order.owner_id,"credit_funding_deleting":{"$ne":true},"is_active":{"$ne":false}},doc! {"$inc":{"billing_profile_fence":1_i64}}).session(&mut *tx).await?;
        if live.matched_count!=1{return Err(AppError::NotFound("Billing owner unavailable".into()))}
        let wallet=db.collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME).find_one(doc! {"owner_id":&order.owner_id}).session(&mut *tx).await?.ok_or_else(claim::unavailable)?;
        let profile=db.collection::<BillingProfile>(crate::models::billing_profile::COLLECTION_NAME).find_one(doc! {"owner_id":&order.owner_id}).session(&mut *tx).await?;
        let canonical=country(profile.as_ref());let version=profile.as_ref().map_or(0,|p|p.version);
        let mut state=db.collection::<State>(COLLECTION_NAME).find_one(doc! {"owner_id":&order.owner_id}).session(&mut *tx).await?.unwrap_or_else(||fresh_state(&order.owner_id,&wallet.lago_customer_id));
        if state.status==Status::Ready&&state.evaluated_profile_version==version&&state.country==canonical&&canonical.is_some(){return Ok(())}
        // Commit before the EXTERNAL credit call: wallet.updated can expose the
        // balance independently of this process's later refresh/receipt writes.
        let capture_pending=order.stripe_purchase.as_ref().is_some_and(|p|p.checkout_params_version==StripeCheckoutParamsVersion::BuyerDetailsV1&&p.profile_version_at_checkout==Some(version)&&p.profile_capture.as_ref().is_none_or(|m|m.state==crate::models::billing_topup_session::StripeProfileCaptureState::Pending));
        if !matches!(state.status,Status::CountryChangeReviewRequired|Status::TaxConfigConflict|Status::EuAutoTaxGuardHeld){
            state.status=if capture_pending{Status::PendingCheckoutCapture}else if canonical.is_none(){Status::MissingBillingCountry}else{Status::PendingEvaluation};
            state.reason="paid_checkout_awaits_country_readiness".into();
            state.pending_checkout_id=capture_pending.then(||order.id.clone());
        }
        state.country=canonical;state.evaluated_profile_version=version;state.effective_tax_fingerprint=None;
        invalidate_in_session(db,tx,&order.owner_id).await?;
        save_state(db,tx,state,key).await.map(|_|())
    })).await
}
fn matches(state: &State, profile: Option<&BillingProfile>, wallet: &BillingWallet) -> bool {
    state.status == Status::Ready
        && state.lago_customer_id == wallet.lago_customer_id
        && state.evaluated_profile_version == profile.map_or(0, |p| p.version)
        && state.country == country(profile)
        && state.country.is_some()
        && state.pending_operation.is_none()
}
pub(crate) async fn require_ready_in_session(
    db: &Database,
    tx: &mut ClientSession,
    wallet: &BillingWallet,
) -> AppResult<()> {
    let state = db
        .collection::<State>(COLLECTION_NAME)
        .find_one(doc! {"owner_id":&wallet.owner_id})
        .session(&mut *tx)
        .await?
        .ok_or_else(claim::unavailable)?;
    let profile = db
        .collection::<BillingProfile>(crate::models::billing_profile::COLLECTION_NAME)
        .find_one(doc! {"owner_id":&wallet.owner_id})
        .session(&mut *tx)
        .await?;
    if !matches(&state, profile.as_ref(), wallet) {
        return Err(claim::unavailable());
    }
    let tax = db
        .collection::<crate::models::billing_tax_profile::BillingTaxProfile>(
            crate::models::billing_tax_profile::COLLECTION_NAME,
        )
        .find_one(doc! {"owner_id":&wallet.owner_id})
        .session(&mut *tx)
        .await?
        .ok_or_else(claim::unavailable)?;
    if state.effective_tax_fingerprint.as_deref() != Some(tax.fingerprint.as_str()) {
        return Err(claim::unavailable());
    }
    Ok(())
}
pub(crate) async fn require_ready(db: &Database, wallet: &BillingWallet) -> AppResult<()> {
    let state = db
        .collection::<State>(COLLECTION_NAME)
        .find_one(doc! {"owner_id":&wallet.owner_id})
        .await?
        .ok_or_else(claim::unavailable)?;
    let profile = super::super::profile::get(db, &wallet.owner_id).await?;
    if !matches(&state, profile.as_ref(), wallet) {
        return Err(claim::unavailable());
    }
    let tax = db
        .collection::<crate::models::billing_tax_profile::BillingTaxProfile>(
            crate::models::billing_tax_profile::COLLECTION_NAME,
        )
        .find_one(doc! {"owner_id":&wallet.owner_id})
        .await?
        .ok_or_else(claim::unavailable)?;
    if state.effective_tax_fingerprint.as_deref() != Some(tax.fingerprint.as_str()) {
        return Err(claim::unavailable());
    }
    Ok(())
}
