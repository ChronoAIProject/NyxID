//! Settlement-adjacent buyer-details capture. Orders retain metadata only.
use super::{
    lago_client::LagoApi,
    owner_resolver::BillingOwnerResolver,
    profile::{self, ProfileUpdate},
    provisioning,
    stripe::{Checkout, Stripe},
};
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_profile::{
            BillingAddress, BillingCustomerType, BillingProfile, BillingProfileSyncStatus,
            COLLECTION_NAME as PROFILES,
        },
        billing_topup_session::{
            BillingTopUpSession, COLLECTION_NAME as ORDERS, StripeCheckoutParamsVersion,
            StripeCustomerResyncStatus, StripeProfileCapture, StripeProfileCaptureReason as Reason,
            StripeProfileCaptureState as CaptureState,
        },
        billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS},
        user::COLLECTION_NAME as USERS,
    },
    services::{
        audit_service::{self, AuditActor},
        transaction_service,
    },
};
use bson::{Document, doc};
use chrono::{Duration, Utc};
use mongodb::{Database, options::ReturnDocument};
use serde_json::Value;
use uuid::Uuid;

pub(crate) const MAX_CAPTURE_ATTEMPTS: u32 = 5;
fn invalid() -> Reason {
    Reason::InvalidField
}
fn optional_text(value: Option<&Value>, max: usize) -> Result<Option<String>, Reason> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let text = value.as_str().ok_or_else(invalid)?;
    if text.chars().any(char::is_control) {
        return Err(invalid());
    }
    let text = text.trim();
    if text.chars().count() > max {
        return Err(invalid());
    }
    Ok((!text.is_empty()).then(|| text.to_owned()))
}
fn current_input(old: Option<&BillingProfile>) -> ProfileUpdate {
    ProfileUpdate {
        customer_type: old.map_or(BillingCustomerType::Individual, |p| p.customer_type),
        legal_name: old.and_then(|p| p.legal_name.clone()),
        registration_number: old.and_then(|p| p.registration_number.clone()),
        tax_id: old.and_then(|p| p.tax_id.clone()),
        address: old.and_then(|p| p.address.clone()),
    }
}
/// Validates only fields eligible for adoption. Closed tax adoption ignores the
/// entire tax payload, including malformed or multiple returning Stripe IDs.
pub(crate) fn merge(
    old: Option<&BillingProfile>,
    details: &Value,
    custom: &Value,
) -> Result<(ProfileUpdate, bool), Reason> {
    if !details.is_null() && !details.is_object() {
        return Err(invalid());
    }
    let mut next = current_input(old);
    let before = next.clone();
    let mut company = None;
    let mut uen = None;
    if !custom.is_null() {
        let fields = custom.as_array().ok_or_else(invalid)?;
        if fields.len() > 3 {
            return Err(invalid());
        }
        let mut seen = std::collections::BTreeSet::new();
        for field in fields {
            let Some(key) = field["key"].as_str() else {
                return Err(invalid());
            };
            if !matches!(key, "companyname" | "companyuen") {
                continue;
            }
            if !seen.insert(key) || field["type"] != "text" {
                return Err(invalid());
            }
            let value = optional_text(
                field.pointer("/text/value"),
                if key == "companyname" { 200 } else { 64 },
            )?;
            if key == "companyname" {
                company = value
            } else {
                uen = value
            }
        }
    }
    if let Some(name) = company {
        next.customer_type = BillingCustomerType::Company;
        next.legal_name = Some(name);
    }
    if let Some(uen) = uen {
        if next.customer_type != BillingCustomerType::Company || next.legal_name.is_none() {
            return Err(Reason::UenWithoutCompany);
        }
        next.registration_number = Some(uen);
    }
    let mut adopted_tax = false;
    if next.tax_id.is_none()
        && !old.is_some_and(|p| p.checkout_tax_id_closed)
        && let Some(taxes) = details.get("tax_ids").filter(|v| !v.is_null())
    {
        let taxes = taxes.as_array().ok_or_else(invalid)?;
        if taxes.len() > 1 {
            return Err(Reason::AmbiguousTaxId);
        }
        if let Some(tax) = taxes.first() {
            if tax["type"] != "sg_gst" {
                return Err(Reason::AmbiguousTaxId);
            }
            next.tax_id = Some(optional_text(tax.get("value"), 64)?.ok_or_else(invalid)?);
            adopted_tax = true;
        }
    }
    if next.address.is_none()
        && let Some(address) = details.get("address").filter(|v| !v.is_null())
    {
        let address = address.as_object().ok_or_else(invalid)?;
        // Stripe may add response fields independently of the pinned API.
        // Adopt only the known fields; human profile PUT remains strict.
        next.address = Some(BillingAddress {
            line1: optional_text(address.get("line1"), 200)?,
            line2: optional_text(address.get("line2"), 200)?,
            city: optional_text(address.get("city"), 100)?,
            state: optional_text(address.get("state"), 100)?,
            postal_code: optional_text(address.get("postal_code"), 32)?,
            country: optional_text(address.get("country"), 2)?.ok_or_else(invalid)?,
        });
    }
    next = next.validate().map_err(|_| invalid())?;
    if next == before {
        return Err(Reason::NoChange);
    }
    Ok((next, adopted_tax))
}
fn changed_fields(old: Option<&BillingProfile>, next: &ProfileUpdate) -> Vec<&'static str> {
    let before = current_input(old);
    let mut fields = Vec::new();
    if before.customer_type != next.customer_type {
        fields.push("customer_type")
    }
    if before.legal_name != next.legal_name {
        fields.push("legal_name")
    }
    if before.registration_number != next.registration_number {
        fields.push("registration_number")
    }
    if before.tax_id != next.tax_id {
        fields.push("tax_id")
    }
    if before.address != next.address {
        fields.push("address")
    }
    fields
}
fn claim_filter(order: &BillingTopUpSession, attempt: u32) -> Document {
    let Some(purchase) = order.stripe_purchase.as_ref() else {
        // A malformed marker must never select or mutate a different order.
        return doc! {"_id":&order.id,"$expr":false};
    };
    doc! {"_id":&order.id,"owner_id":&order.owner_id,"stripe_purchase.account_id":&purchase.account_id,
    "stripe_purchase.customer_id":&purchase.customer_id,"stripe_purchase.checkout_session_id":&purchase.checkout_session_id,
    "stripe_purchase.credits_available_at":{"$type":"date"},"stripe_purchase.profile_capture.state":"pending","stripe_purchase.profile_capture.attempts":i64::from(attempt)}
}
fn matching_wallet(wallet: &BillingWallet, order: &BillingTopUpSession, stripe: &Stripe) -> bool {
    let Some(purchase) = &order.stripe_purchase else {
        return false;
    };
    wallet.owner_id == order.owner_id
        && wallet.lago_wallet_id.as_deref() == Some(order.lago_wallet_id.as_str())
        && wallet.stripe_enrollment.as_ref().is_some_and(|e| {
            e.stripe_account_id == purchase.account_id
                && e.stripe_account_id == stripe.settings.account_id
                && e.livemode == purchase.livemode
                && e.livemode == stripe.settings.mode.livemode()
                && e.stripe_customer_id == purchase.customer_id
                && e.lago_wallet_id == order.lago_wallet_id
                && wallet.lago_subscription_id.as_deref() == Some(e.lago_subscription_id.as_str())
        })
}
async fn unavailable_owner(db: &Database, owner: &str) -> AppResult<bool> {
    if crate::services::erasure_admission::is_erasure_accepted(db, owner).await? {
        return Ok(true);
    }
    let row = db
        .collection::<Document>(USERS)
        .find_one(doc! {"_id":owner})
        .await?;
    Ok(row.is_none_or(|u| {
        u.get_bool("credit_funding_deleting").unwrap_or(false)
            || !u.get_bool("is_active").unwrap_or(true)
    }))
}
async fn finish(
    db: &Database,
    order: &BillingTopUpSession,
    attempt: u32,
    reason: Reason,
    country_tax_enabled: bool,
    key: &[u8],
) -> AppResult<()> {
    let context = (db, order, attempt, reason, key);
    crate::services::transaction_service::run_db_only(db,&context,|tx,c|Box::pin(async move {
        let (db,order,attempt,reason,key)=c;
        let changed=db.collection::<Document>(ORDERS).update_one(claim_filter(order,*attempt),doc!{"$set":{
            "stripe_purchase.profile_capture.state":"skipped","stripe_purchase.profile_capture.reason_code":bson::to_bson(reason).map_err(|_|AppError::Internal("Invalid capture reason".into()))?,
            "stripe_purchase.profile_capture.next_attempt_at":bson::Bson::Null}}).session(&mut *tx).await?;
        if changed.matched_count==1 {super::country_tax::terminal_capture_in_session(db,tx,&order.owner_id,&order.id,country_tax_enabled,key).await?;}
        Ok(())
    })).await
}
enum Apply {
    Applied,
    Skipped(Reason),
    LostClaim,
}
struct ApplyContext<'a> {
    db: &'a Database,
    order: &'a BillingTopUpSession,
    attempt: u32,
    checkout: &'a Checkout,
    actor: &'a str,
    key: &'a [u8],
    stripe: &'a Stripe,
}
async fn apply(c: ApplyContext<'_>) -> AppResult<Apply> {
    let Some(expected) = c
        .order
        .stripe_purchase
        .as_ref()
        .and_then(|p| p.profile_version_at_checkout)
    else {
        return Ok(Apply::Skipped(Reason::LegacyOrder));
    };
    let result = transaction_service::run_db_only(c.db, &c, |tx, c| {
        Box::pin(async move {
            let claim = claim_filter(c.order, c.attempt);
            if c.db.collection::<Document>(ORDERS).find_one(claim.clone())
                .session(&mut *tx).await?.is_none() {
                return Ok(Apply::LostClaim);
            }
            match crate::services::erasure_admission::fence_in_session(c.db, &c.order.owner_id, tx).await {
                Ok(()) => {},
                Err(AppError::Conflict(_)) => return Ok(Apply::Skipped(Reason::OwnerUnavailable)),
                Err(error) => return Err(error),
            }
            let live = c.db.collection::<Document>(USERS).update_one(
                doc! {"_id":&c.order.owner_id,"credit_funding_deleting":{"$ne":true},"is_active":{"$ne":false}},
                doc! {"$inc":{"billing_profile_fence":1_i64}},
            ).session(&mut *tx).await?;
            if live.matched_count != 1 {
                return Ok(Apply::Skipped(Reason::OwnerUnavailable));
            }
            if c.actor != c.order.owner_id {
                match crate::services::erasure_admission::fence_in_session(c.db, c.actor, tx).await {
                    Ok(()) => {},
                    Err(AppError::Conflict(_)) => return Ok(Apply::Skipped(Reason::AuthorityLost)),
                    Err(error) => return Err(error),
                }
                let actor = c.db.collection::<Document>(USERS).update_one(
                    doc! {"_id":c.actor,"credit_funding_deleting":{"$ne":true},"is_active":{"$ne":false}},
                    doc! {"$inc":{"billing_profile_fence":1_i64}},
                ).session(&mut *tx).await?;
                let org = c.db.collection::<Document>(USERS).find_one(
                    doc! {"_id":&c.order.owner_id,"user_type":"org"},
                ).session(&mut *tx).await?;
                if actor.matched_count != 1 || org.is_none() {
                    return Ok(Apply::Skipped(Reason::AuthorityLost));
                }
                let admin = c.db.collection::<Document>(crate::models::org_membership::COLLECTION_NAME).update_one(
                    doc! {"org_user_id":&c.order.owner_id,"member_user_id":c.actor,"role":"admin","revoked_at":bson::Bson::Null},
                    doc! {"$inc":{"billing_profile_fence":1_i64}},
                ).session(&mut *tx).await?;
                if admin.matched_count != 1 {
                    return Ok(Apply::Skipped(Reason::AuthorityLost));
                }
            }
            let wallet = c.db.collection::<BillingWallet>(WALLETS)
                .find_one(doc! {"owner_id":&c.order.owner_id}).session(&mut *tx).await?;
            if wallet.as_ref().is_none_or(|w| !matching_wallet(w, c.order, c.stripe)) {
                return Err(AppError::BillingProviderUnavailable("Checkout profile wallet identity could not be verified".into()));
            }
            let profiles = c.db.collection::<BillingProfile>(PROFILES);
            let old = profiles.find_one(doc! {"owner_id":&c.order.owner_id}).session(&mut *tx).await?;
            if (expected == 0 && old.is_some()) || (expected != 0 && old.as_ref().is_none_or(|p| p.version != expected)) {
                return Ok(Apply::Skipped(Reason::StaleProfileVersion));
            }
            let (input, adopted_tax) = match merge(old.as_ref(), &c.checkout.customer_details, &c.checkout.custom_fields) {
                Ok(value) => value,
                Err(reason) => return Ok(Apply::Skipped(reason)),
            };
            let fields = changed_fields(old.as_ref(), &input);
            let mut next = old.clone().unwrap_or_else(|| BillingProfile {
                id: Uuid::new_v4().to_string(), owner_id: c.order.owner_id.clone(), version: 0,
                customer_type: BillingCustomerType::Individual, legal_name: None, registration_number: None,
                tax_id: None, address: None, source: "user_profile".into(), updated_at: Utc::now(),
                lago_sync_status: BillingProfileSyncStatus::PendingRetry, lago_synced_version: 0,
                lago_synced_at: None, stripe_synced_version: 0, stripe_resync_epoch: 0, checkout_tax_id_closed: false,
                sync_claim_id: None, sync_claim_until: None, sync_retry_count: 0, sync_next_retry_at: None,
                lago_sync_error: None,
            });
            next.version = expected.checked_add(1)
                .ok_or_else(|| AppError::Conflict("Billing profile version exhausted".into()))?;
            next.customer_type = input.customer_type;
            next.legal_name = input.legal_name;
            next.registration_number = input.registration_number;
            next.tax_id = input.tax_id;
            next.address = input.address;
            next.checkout_tax_id_closed |= adopted_tax;
            next.source = "user_profile".into();
            next.updated_at = Utc::now();
            if next.lago_sync_status != BillingProfileSyncStatus::HeldTaxGuard {
                next.lago_sync_status = BillingProfileSyncStatus::PendingRetry;
                next.lago_sync_error = None;
            }
            next.sync_retry_count = 0;
            next.sync_next_retry_at = None;
            if let Some(old) = &old {
                if profiles.replace_one(doc! {"_id":&old.id,"version":expected}, &next)
                    .session(&mut *tx).await?.matched_count != 1 {
                    return Err(AppError::Conflict("Billing profile changed during capture".into()));
                }
            } else {
                profiles.insert_one(&next).session(&mut *tx).await?;
            }
            super::country_tax::profile_changed_in_session(c.db,tx,old.as_ref(),&next,c.stripe.country_tax.enabled,c.key).await?;
            let changed = c.db.collection::<Document>(ORDERS).update_one(claim, doc! {"$set":{
                "stripe_purchase.profile_capture.state":"applied",
                "stripe_purchase.profile_capture.reason_code":bson::Bson::Null,
                "stripe_purchase.profile_capture.next_attempt_at":bson::Bson::Null,
            }}).session(&mut *tx).await?;
            if changed.matched_count != 1 {
                return Err(AppError::Conflict("Checkout capture claim changed".into()));
            }
            let actor = AuditActor {user_id:c.actor.into(),ip_address:None,user_agent:None,api_key_id:None,api_key_name:None};
            audit_service::log_actor_event_in_session(c.db, tx, c.key, &actor,
                "billing_profile_updated", serde_json::json!({
                    "owner_id":c.order.owner_id,"version":next.version,"fields":fields,
                    "source":"stripe_checkout","purchase_id":c.order.id,
                }),
            ).await?;
            Ok(Apply::Applied)
        })
    }).await;
    match result {
        Err(AppError::DatabaseError(error))
            if expected == 0 && super::provisioning::is_duplicate_key_error(&error) =>
        {
            Ok(Apply::Skipped(Reason::StaleProfileVersion))
        }
        other => other,
    }
}
async fn capture(
    db: &Database,
    lago: &dyn LagoApi,
    stripe: &Stripe,
    order: &BillingTopUpSession,
    key: &[u8],
    hint: Option<&Checkout>,
) -> AppResult<()> {
    let Some(purchase) = &order.stripe_purchase else {
        return Ok(());
    };
    let Some(marker) = &purchase.profile_capture else {
        return Ok(());
    };
    if marker.state != CaptureState::Pending
        || marker.next_attempt_at.is_some_and(|at| at > Utc::now())
    {
        return Ok(());
    }
    if marker.attempts >= MAX_CAPTURE_ATTEMPTS {
        return finish(
            db,
            order,
            marker.attempts,
            Reason::AttemptsExhausted,
            stripe.country_tax.enabled,
            key,
        )
        .await;
    }
    let attempt = marker.attempts + 1;
    let next = Utc::now() + Duration::seconds(60_i64 * (1_i64 << (attempt - 1)));
    let mut eligible = claim_filter(order, marker.attempts);
    eligible.insert("$or",bson::bson!([{"stripe_purchase.profile_capture.next_attempt_at":null},{"stripe_purchase.profile_capture.next_attempt_at":{"$lte":bson::DateTime::now()}}]));
    let claimed=db.collection::<BillingTopUpSession>(ORDERS).find_one_and_update(
        eligible,
        doc!{"$inc":{"stripe_purchase.profile_capture.attempts":1_i64},"$set":{"stripe_purchase.profile_capture.next_attempt_at":bson::DateTime::from_chrono(next)}})
        .return_document(ReturnDocument::After).await?;
    let Some(order) = claimed else { return Ok(()) };
    #[cfg(test)]
    capture_claim_test_gate(&order.id).await;
    let work = async {
        if unavailable_owner(db, &order.owner_id).await? {
            return Ok(Apply::Skipped(Reason::OwnerUnavailable));
        }
        let Some(actor) = purchase.initiated_by_user_id.as_deref() else {
            return Ok(Apply::Skipped(Reason::AuthorityLost));
        };
        if unavailable_owner(db, actor).await? {
            return Ok(Apply::Skipped(Reason::AuthorityLost));
        }
        match BillingOwnerResolver::new(db.clone())
            .resolve_for_wallet_management(actor, Some(&order.owner_id))
            .await
        {
            Ok(_) => {}
            Err(AppError::Forbidden(_) | AppError::NotFound(_)) => {
                return Ok(Apply::Skipped(Reason::AuthorityLost));
            }
            Err(error) => return Err(error),
        }
        if purchase.checkout_params_version != StripeCheckoutParamsVersion::BuyerDetailsV1
            || purchase.profile_version_at_checkout.is_none()
        {
            return Ok(Apply::Skipped(Reason::LegacyOrder));
        }
        let fetched;
        let checkout = if let Some(hint) = hint {
            hint
        } else {
            stripe
                .verify_customer(&order.owner_id, &purchase.customer_id)
                .await?;
            fetched = stripe
                .checkout(purchase.checkout_session_id.as_deref().ok_or_else(|| {
                    AppError::Internal("Capture checkout binding is missing".into())
                })?)
                .await?;
            &fetched
        };
        if purchase.account_id != stripe.settings.account_id
            || purchase.livemode != stripe.settings.mode.livemode()
            || purchase.checkout_session_id.as_deref() != Some(checkout.id.as_str())
            || checkout.verify_identity(&order.id, purchase).is_err()
            || checkout.verify_paid().is_err()
            || purchase.unit_amount_minor.checked_mul(order.amount_credits)
                != Some(purchase.subtotal_minor)
        {
            return Err(AppError::BillingProviderUnavailable(
                "Checkout profile identity could not be verified".into(),
            ));
        }
        apply(ApplyContext {
            db,
            order: &order,
            attempt,
            checkout,
            actor,
            key,
            stripe,
        })
        .await
    }
    .await;
    match work {
        Ok(Apply::Applied) => {
            if let Some(wallet) = provisioning::get_wallet(db, &order.owner_id).await? {
                let _ = profile::sync(db, lago, Some(stripe), &order.owner_id, Some(&wallet)).await;
            }
        }
        Ok(Apply::Skipped(reason)) => {
            finish(db, &order, attempt, reason, stripe.country_tax.enabled, key).await?
        }
        Ok(Apply::LostClaim) => {}
        Err(error) => {
            if attempt >= MAX_CAPTURE_ATTEMPTS {
                finish(
                    db,
                    &order,
                    attempt,
                    Reason::AttemptsExhausted,
                    stripe.country_tax.enabled,
                    key,
                )
                .await?;
            }
            return Err(error);
        }
    }
    Ok(())
}
async fn resync(
    db: &Database,
    lago: &dyn LagoApi,
    stripe: &Stripe,
    id: &str,
    key: &[u8],
) -> AppResult<()> {
    let ctx = (db, id, stripe, key);
    let owner = transaction_service::run_db_only(db, &ctx, |tx, c| {
        Box::pin(async move {
            let (db, id, stripe,key) = c;
            let Some(order) = db.collection::<BillingTopUpSession>(ORDERS)
                .find_one(doc! {"_id":*id,"stripe_purchase.customer_resync":"pending",
                    "stripe_purchase.credits_available_at":{"$type":"date"},
                    "stripe_purchase.profile_capture.state":{"$ne":"pending"}})
                .session(&mut *tx).await? else { return Ok(None) };
            let Some(purchase) = &order.stripe_purchase else { return Ok(None) };
            let applied = purchase.profile_capture.as_ref()
                .is_some_and(|m| m.state == CaptureState::Applied);
            let mut dirty = false;
            if !applied {
                match crate::services::erasure_admission::fence_in_session(db, &order.owner_id, tx).await {
                    Ok(()) => {
                        let live = db.collection::<Document>(USERS).update_one(
                            doc! {"_id":&order.owner_id,"credit_funding_deleting":{"$ne":true},"is_active":{"$ne":false}},
                            doc! {"$inc":{"billing_profile_fence":1_i64}},
                        ).session(&mut *tx).await?;
                        if live.matched_count == 1 {
                            let wallet = db.collection::<BillingWallet>(WALLETS)
                                .find_one(doc! {"owner_id":&order.owner_id}).session(&mut *tx).await?;
                            if wallet.as_ref().is_none_or(|w| !matching_wallet(w, &order, stripe)) {
                                // A successful local read proves this order no longer
                                // targets the enrolled wallet. Consume only the repair
                                // receipt; capture keeps its independent identity refusal.
                                tracing::warn!(order_id=%order.id,reason="wallet_binding_unavailable",
                                    "Checkout customer repair skipped for unavailable wallet binding");
                            } else {
                                let profiles = db.collection::<BillingProfile>(PROFILES);
                                if let Some(p) = profiles.find_one(doc! {"owner_id":&order.owner_id})
                                    .session(&mut *tx).await? {
                                    let changed = profiles.update_one(
                                        doc! {"_id":p.id,"version":p.version},
                                        vec![doc! {"$set":{
                                            "stripe_synced_version":0_i64,
                                            "stripe_resync_epoch":{"$add":[{"$ifNull":["$stripe_resync_epoch",0_i64]},1_i64]},
                                            "lago_sync_status":{"$cond":[{"$eq":["$lago_sync_status","synced"]},"pending_retry","$lago_sync_status"]}
                                        }}],
                                    ).session(&mut *tx).await?;
                                    dirty = changed.matched_count == 1;
                                }
                            }
                        }
                    }
                    Err(AppError::Conflict(_)) => {},
                    Err(error) => return Err(error),
                }
            }
            super::country_tax::terminal_capture_in_session(db,tx,&order.owner_id,&order.id,stripe.country_tax.enabled,key).await?;
            // Commit the one-shot receipt with the re-dirty, so replay cannot
            // produce a second epoch or provider profile write.
            let done = db.collection::<Document>(ORDERS).update_one(
                doc! {"_id":*id,"stripe_purchase.customer_resync":"pending"},
                doc! {"$set":{"stripe_purchase.customer_resync":"done"}},
            ).session(&mut *tx).await?;
            if done.matched_count != 1 {
                return Err(AppError::Conflict("Customer resync marker changed".into()));
            }
            Ok(dirty.then_some(order.owner_id))
        })
    }).await?;
    if let Some(owner) = owner
        && let Some(wallet) = provisioning::get_wallet(db, &owner).await?
    {
        let _ = profile::sync(db, lago, Some(stripe), &owner, Some(&wallet)).await;
    }
    Ok(())
}
/// The financial caller has already committed credits_available_at. Every error
/// here is metadata-only and swallowed; pending markers recover in the bounded sweep.
pub(super) async fn after_settlement(
    db: &Database,
    lago: &dyn LagoApi,
    stripe: &Stripe,
    id: &str,
    key: &[u8],
    hint: Option<&Checkout>,
) {
    if key.is_empty() {
        tracing::warn!(order_id = id, "Checkout profile work awaits the audit key");
        return;
    }
    let work = async {
        let Some(mut order) = db
            .collection::<BillingTopUpSession>(ORDERS)
            .find_one(doc! {"_id":id,"stripe_purchase.credits_available_at":{"$type":"date"}})
            .await?
        else {
            return Ok(());
        };
        let Some(purchase) = &order.stripe_purchase else {
            return Ok(());
        };
        if purchase.checkout_params_version == StripeCheckoutParamsVersion::BuyerDetailsV1
            && purchase.profile_version_at_checkout.is_some()
            && purchase.profile_capture.is_none()
        {
            let marker = StripeProfileCapture {
                state: CaptureState::Pending,
                reason_code: None,
                attempts: 0,
                next_attempt_at: None,
            };
            db.collection::<Document>(ORDERS)
                .update_one(
                    doc! {"_id":id,"stripe_purchase.profile_capture":null},
                    doc! {"$set":{"stripe_purchase.profile_capture":bson::to_document(&marker)
                    .map_err(|_| AppError::Internal("Invalid capture marker".into()))?}},
                )
                .await?;
            let Some(current) = db
                .collection::<BillingTopUpSession>(ORDERS)
                .find_one(doc! {"_id":id})
                .await?
            else {
                return Ok(());
            };
            order = current;
        }
        if capture(db, lago, stripe, &order, key, hint).await.is_err() {
            tracing::warn!(
                order_id = id,
                phase = "capture",
                "Checkout profile capture remains retryable or reached its cap"
            );
        }
        // A losing capture claim must not repair stale canonical details while
        // the winning capture is still pending. Reload the terminal marker;
        // resync also checks it inside its transaction against concurrent work.
        let terminal = db
            .collection::<BillingTopUpSession>(ORDERS)
            .find_one(doc! {"_id":id,"stripe_purchase.profile_capture.state":{"$ne":"pending"}})
            .await?;
        if terminal
            .as_ref()
            .and_then(|o| o.stripe_purchase.as_ref())
            .is_some_and(|p| p.customer_resync == Some(StripeCustomerResyncStatus::Pending))
        {
            resync(db, lago, stripe, id, key).await?;
        }
        if stripe.country_tax.enabled {
            super::country_tax::reconcile_owner(
                db,
                lago,
                &order.owner_id,
                &stripe.country_tax,
                key,
                stripe.country_tax_ttl_secs,
            )
            .await?;
        }
        Ok::<(), AppError>(())
    };
    // Credits are already durable. A metadata failure or stalled dependency
    // cannot turn a successful settlement into a failed webhook response.
    match tokio::time::timeout(std::time::Duration::from_secs(20), work).await {
        Ok(Ok(())) => {}
        _ => tracing::warn!(
            order_id = id,
            phase = "resync",
            "Checkout profile reconciliation remains pending"
        ),
    }
}
#[cfg(test)]
pub(crate) async fn process_for_test(
    db: &Database,
    lago: &dyn LagoApi,
    stripe: &Stripe,
    id: &str,
    key: &[u8],
) {
    after_settlement(db, lago, stripe, id, key, None).await;
}

#[cfg(test)]
pub(crate) async fn sweep_for_test(
    db: &Database,
    lago: &dyn LagoApi,
    stripe: &Stripe,
    key: &[u8],
) -> AppResult<u64> {
    super::purchases::reconcile(db, lago, stripe, key).await
}

#[cfg(test)]
type CaptureTestGate = (
    std::sync::Arc<tokio::sync::Notify>,
    std::sync::Arc<tokio::sync::Notify>,
);
#[cfg(test)]
static CAPTURE_TEST_GATES: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, CaptureTestGate>>,
> = std::sync::OnceLock::new();
#[cfg(test)]
async fn capture_claim_test_gate(id: &str) {
    let gate = CAPTURE_TEST_GATES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .remove(id);
    if let Some((entered, resume)) = gate {
        entered.notify_one();
        resume.notified().await;
    }
}
#[cfg(test)]
pub(crate) fn pause_capture_after_claim_for_test(id: &str) -> CaptureTestGate {
    let gate = (
        std::sync::Arc::new(tokio::sync::Notify::new()),
        std::sync::Arc::new(tokio::sync::Notify::new()),
    );
    CAPTURE_TEST_GATES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .insert(id.into(), gate.clone());
    gate
}
