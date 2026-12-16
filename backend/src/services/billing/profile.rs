//! One canonical profile and a bounded, version-fenced outbound writer.
use super::lago_client::{
    LagoApi, LagoCustomerProfileSync, LagoProfileSyncOutcome, ProfileSyncError,
};
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_profile::{
            BillingAddress, BillingCustomerType, BillingProfile, BillingProfileSyncStatus,
            COLLECTION_NAME,
        },
        billing_wallet::BillingWallet,
        user::{COLLECTION_NAME as USERS, User},
    },
    services::{
        audit_service::{self, AuditActor},
        transaction_service,
    },
};
use bson::{Bson, Document, doc};
use chrono::Utc;
use mongodb::{Database, options::ReturnDocument};
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProfileUpdate {
    pub customer_type: BillingCustomerType,
    pub legal_name: Option<String>,
    pub registration_number: Option<String>,
    pub tax_id: Option<String>,
    pub address: Option<BillingAddress>,
}
impl std::fmt::Debug for ProfileUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProfileUpdate([REDACTED])")
    }
}
fn text(value: &mut Option<String>, max: usize) -> AppResult<()> {
    *value = value
        .take()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    if value
        .as_ref()
        .is_some_and(|v| v.chars().count() > max || v.chars().any(char::is_control))
    {
        return Err(AppError::ValidationError(
            "Billing detail exceeds its length limit or contains control characters".into(),
        ));
    }
    Ok(())
}
impl ProfileUpdate {
    pub fn validate(mut self) -> AppResult<Self> {
        text(&mut self.legal_name, 200)?;
        text(&mut self.registration_number, 64)?;
        text(&mut self.tax_id, 64)?;
        if self.customer_type == BillingCustomerType::Company && self.legal_name.is_none() {
            return Err(AppError::ValidationError(
                "Company legal name is required".into(),
            ));
        }
        if let Some(a) = &mut self.address {
            text(&mut a.line1, 200)?;
            text(&mut a.line2, 200)?;
            text(&mut a.city, 100)?;
            text(&mut a.state, 100)?;
            text(&mut a.postal_code, 32)?;
            a.country = a.country.trim().to_ascii_uppercase();
            // ISO 3166-1 alpha-2, including dependent territories.
            const COUNTRIES: &str = "AD AE AF AG AI AL AM AO AQ AR AS AT AU AW AX AZ BA BB BD BE BF BG BH BI BJ BL BM BN BO BQ BR BS BT BV BW BY BZ CA CC CD CF CG CH CI CK CL CM CN CO CR CU CV CW CX CY CZ DE DJ DK DM DO DZ EC EE EG EH ER ES ET FI FJ FK FM FO FR GA GB GD GE GF GG GH GI GL GM GN GP GQ GR GS GT GU GW GY HK HM HN HR HT HU ID IE IL IM IN IO IQ IR IS IT JE JM JO JP KE KG KH KI KM KN KP KR KW KY KZ LA LB LC LI LK LR LS LT LU LV LY MA MC MD ME MF MG MH MK ML MM MN MO MP MQ MR MS MT MU MV MW MX MY MZ NA NC NE NF NG NI NL NO NP NR NU NZ OM PA PE PF PG PH PK PL PM PN PR PS PT PW PY QA RE RO RS RU RW SA SB SC SD SE SG SH SI SJ SK SL SM SN SO SR SS ST SV SX SY SZ TC TD TF TG TH TJ TK TL TM TN TO TR TT TV TW TZ UA UG UM US UY UZ VA VC VE VG VI VN VU WF WS YE YT ZA ZM ZW";
            if !COUNTRIES.split_ascii_whitespace().any(|c| c == a.country) {
                return Err(AppError::ValidationError("Invalid billing country".into()));
            }
        }
        Ok(self)
    }
}
pub async fn get(db: &Database, owner: &str) -> AppResult<Option<BillingProfile>> {
    Ok(db
        .collection::<BillingProfile>(COLLECTION_NAME)
        .find_one(doc! {"owner_id":owner})
        .await?)
}
struct Save<'a> {
    db: &'a Database,
    owner: &'a str,
    input: ProfileUpdate,
    actor: &'a AuditActor,
    key: &'a [u8],
    country_tax_enabled: bool,
}
// Flag-off compatibility entrypoint retained for existing behavioral fixtures.
#[cfg(test)]
pub async fn save(
    db: &Database,
    owner: &str,
    input: ProfileUpdate,
    actor: &AuditActor,
    key: &[u8],
) -> AppResult<BillingProfile> {
    save_with_country(db, owner, input, actor, key, false).await
}
pub async fn save_with_country(
    db: &Database,
    owner: &str,
    input: ProfileUpdate,
    actor: &AuditActor,
    key: &[u8],
    country_tax_enabled: bool,
) -> AppResult<BillingProfile> {
    let ctx = Save {
        db,
        owner,
        input: input.validate()?,
        actor,
        key,
        country_tax_enabled,
    };
    transaction_service::run_db_only(db, &ctx, |tx, c| {
        Box::pin(async move {
            crate::services::erasure_admission::fence_in_session(c.db, c.owner, tx).await?;
            // Serialize with organization departure and refuse missing/deleting owners.
            let live =
                c.db.collection::<Document>(USERS)
                    .update_one(
                        doc! {"_id":c.owner,"credit_funding_deleting":{"$ne":true}},
                        doc! {"$inc":{"billing_profile_fence":1_i64}},
                    )
                    .session(&mut *tx)
                    .await?;
            if live.matched_count != 1 {
                return Err(AppError::NotFound("Billing owner unavailable".into()));
            }
            let coll = c.db.collection::<BillingProfile>(COLLECTION_NAME);
            let old = coll
                .find_one(doc! {"owner_id":c.owner})
                .session(&mut *tx)
                .await?;
            let version = old.as_ref().map_or(Ok(1), |p| {
                p.version
                    .checked_add(1)
                    .ok_or_else(|| AppError::Conflict("Billing profile version exhausted".into()))
            })?;
            let now = Utc::now();
            let mut next = BillingProfile {
                stripe_resync_epoch: old.as_ref().map_or(0, |p| p.stripe_resync_epoch),
                checkout_tax_id_closed: old.as_ref().is_some_and(|p| p.checkout_tax_id_closed)
                    || old.as_ref().and_then(|p| p.tax_id.as_ref()) != c.input.tax_id.as_ref(),
                id: old
                    .as_ref()
                    .map_or_else(|| Uuid::new_v4().to_string(), |p| p.id.clone()),
                owner_id: c.owner.into(),
                version,
                customer_type: c.input.customer_type,
                legal_name: c.input.legal_name.clone(),
                registration_number: c.input.registration_number.clone(),
                tax_id: c.input.tax_id.clone(),
                address: c.input.address.clone(),
                source: "user_profile".into(),
                updated_at: now,
                lago_sync_status: BillingProfileSyncStatus::NotProvisioned,
                lago_synced_version: 0,
                lago_synced_at: None,
                stripe_synced_version: 0,
                sync_claim_id: None,
                sync_claim_until: None,
                sync_retry_count: 0,
                sync_next_retry_at: None,
                lago_sync_error: None,
            };
            let has_wallet =
                c.db.collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
                    .find_one(doc! {"owner_id":c.owner})
                    .session(&mut *tx)
                    .await?
                    .is_some();
            if has_wallet {
                next.lago_sync_status = BillingProfileSyncStatus::PendingRetry;
            }
            if let Some(old) = &old {
                next.lago_synced_version = old.lago_synced_version;
                next.lago_synced_at = old.lago_synced_at;
                next.stripe_synced_version = old.stripe_synced_version;
                // Do not release another request's provider claim on edit.
                next.sync_claim_id = old.sync_claim_id.clone();
                next.sync_claim_until = old.sync_claim_until;
                next.lago_sync_status =
                    if old.lago_sync_status == BillingProfileSyncStatus::HeldTaxGuard {
                        BillingProfileSyncStatus::HeldTaxGuard
                    } else if has_wallet {
                        BillingProfileSyncStatus::PendingRetry
                    } else {
                        BillingProfileSyncStatus::NotProvisioned
                    };
                if old.lago_sync_status == BillingProfileSyncStatus::HeldTaxGuard {
                    next.lago_sync_error = old.lago_sync_error.clone();
                }
                if coll
                    .replace_one(doc! {"_id":&old.id,"version":old.version}, &next)
                    .session(&mut *tx)
                    .await?
                    .matched_count
                    != 1
                {
                    return Err(AppError::Conflict("Billing profile changed; retry".into()));
                }
            } else {
                coll.insert_one(&next).session(&mut *tx).await?;
            }
            super::country_tax::profile_changed_in_session(
                c.db,
                tx,
                old.as_ref(),
                &next,
                c.country_tax_enabled,
                c.key,
            )
            .await?;
            let mut fields = Vec::new();
            if old
                .as_ref()
                .is_none_or(|p| p.customer_type != next.customer_type)
            {
                fields.push("customer_type");
            }
            if old.as_ref().is_none_or(|p| p.legal_name != next.legal_name) {
                fields.push("legal_name");
            }
            if old
                .as_ref()
                .is_none_or(|p| p.registration_number != next.registration_number)
            {
                fields.push("registration_number");
            }
            if old.as_ref().is_none_or(|p| p.tax_id != next.tax_id) {
                fields.push("tax_id");
            }
            if old.as_ref().is_none_or(|p| p.address != next.address) {
                fields.push("address");
            }
            audit_service::log_actor_event_in_session(
                c.db,
                tx,
                c.key,
                c.actor,
                "billing_profile_updated",
                serde_json::json!({"owner_id":c.owner,"version":version,"fields":fields}),
            )
            .await?;
            Ok(next)
        })
    })
    .await
}

pub(crate) async fn sync(
    db: &Database,
    lago: &dyn LagoApi,
    stripe: Option<&super::stripe::Stripe>,
    owner: &str,
    wallet: Option<&BillingWallet>,
) -> AppResult<Option<BillingProfile>> {
    let Some(wallet) = wallet else {
        return get(db, owner).await;
    };
    sync_customer(
        db,
        lago,
        stripe,
        owner,
        &wallet.lago_customer_id,
        wallet.stripe_enrollment.as_ref(),
    )
    .await
}

pub(super) async fn sync_customer(
    db: &Database,
    lago: &dyn LagoApi,
    stripe: Option<&super::stripe::Stripe>,
    owner: &str,
    customer_id: &str,
    enrollment: Option<&crate::models::billing_wallet::StripeWalletEnrollment>,
) -> AppResult<Option<BillingProfile>> {
    let coll = db.collection::<BillingProfile>(COLLECTION_NAME);
    let Some(p) = get(db, owner).await? else {
        return Ok(None);
    };
    let stripe_needed = enrollment.is_some();
    if p.lago_sync_status == BillingProfileSyncStatus::HeldTaxGuard
        || (p.lago_synced_version == p.version
            && p.lago_sync_status == BillingProfileSyncStatus::Synced
            && (!stripe_needed || p.stripe_synced_version == p.version))
    {
        return Ok(Some(p));
    }
    if crate::services::erasure_admission::is_erasure_accepted(db, owner).await? {
        return Err(AppError::Conflict("Billing owner unavailable".into()));
    }
    let claim = Uuid::new_v4().to_string();
    let context = (db, owner, &claim, &p);
    let acquired=transaction_service::run_db_only(db,&context,|tx,c|Box::pin(async move {
        let (db,owner,claim,p)=c;
        if !super::country_tax::claim::acquire_in_session(db,tx,owner,claim).await? {return Ok(None)}
        let next=db.collection::<BillingProfile>(COLLECTION_NAME).find_one_and_update(
            doc! {"_id":&p.id,"version":p.version,"lago_sync_status":{"$ne":"held_tax_guard"},"$or":[{"sync_claim_until":Bson::Null},{"$expr":{"$lte":["$sync_claim_until","$$NOW"]}}]},
            vec![doc! {"$set":{"stripe_resync_epoch":{"$ifNull":["$stripe_resync_epoch",0_i64]},"sync_claim_id":*claim,
                "sync_claim_until":{"$dateAdd":{"startDate":"$$NOW","unit":"second","amount":120}},"lago_sync_status":"pending_retry"}}]
        ).return_document(ReturnDocument::After).session(&mut *tx).await?;
        if next.is_none(){super::country_tax::claim::release_in_session(db,tx,owner,claim).await?;}
        Ok(next)
    })).await;
    let p = match acquired {
        Ok(Some(p)) => p,
        Ok(None) => return get(db, owner).await,
        Err(AppError::DatabaseError(e)) if super::provisioning::is_duplicate_key_error(&e) => {
            return get(db, owner).await;
        }
        Err(e) => return Err(e),
    };
    let result = tokio::time::timeout(std::time::Duration::from_secs(8), async {
        let owner_row = db
            .collection::<User>(USERS)
            .find_one(doc! {"_id":owner})
            .await
            .map_err(|_| ProfileSyncError::DefiniteNoWrite)?
            .ok_or(ProfileSyncError::DefiniteNoWrite)?;
        let name = p
            .legal_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(owner_row
                .display_name
                .as_deref()
                .filter(|s| !s.trim().is_empty()))
            .unwrap_or(&owner_row.email)
            .to_owned();
        if name.trim().is_empty() {
            return Err(ProfileSyncError::DefiniteNoWrite);
        }
        let input = LagoCustomerProfileSync {
            name,
            customer_type: p.customer_type,
            legal_name: p.legal_name.clone(),
            legal_number: p.registration_number.clone(),
            tax_identification_number: p.tax_id.clone(),
            address: p.address.clone(),
        };
        let stripe = if let Some(enrollment) = enrollment {
            let stripe = stripe.ok_or(ProfileSyncError::DefiniteNoWrite)?;
            if stripe.settings.account_id != enrollment.stripe_account_id
                || stripe.settings.mode.livemode() != enrollment.livemode
            {
                return Err(ProfileSyncError::DefiniteNoWrite);
            }
            Some(stripe)
        } else {
            None
        };
        let outcome = lago.sync_customer_profile(customer_id, &input).await?;
        if outcome != LagoProfileSyncOutcome::Synced {
            return Ok(outcome);
        }
        if let (Some(stripe), Some(enrollment)) = (stripe, enrollment) {
            stripe
                .update_customer_profile(owner, &enrollment.stripe_customer_id, &input)
                .await?;
        }
        Ok(LagoProfileSyncOutcome::Synced)
    })
    .await;
    let (status, error, uncertain) = match result {
        Ok(Ok(LagoProfileSyncOutcome::Synced)) => ("synced", None, false),
        Ok(Ok(LagoProfileSyncOutcome::HeldEuAutoTax)) => {
            ("held_tax_guard", Some("eu_auto_tax"), false)
        }
        Ok(Ok(LagoProfileSyncOutcome::HeldPostWriteTaxDrift)) => {
            ("held_tax_guard", Some("post_write_tax_drift"), false)
        }
        Ok(Err(ProfileSyncError::DefiniteNoWrite)) => {
            ("pending_retry", Some("provider_retry"), false)
        }
        Ok(Err(ProfileSyncError::Uncertain)) => ("pending_retry", Some("provider_retry"), true),
        Err(_) => ("pending_retry", Some("provider_timeout"), true),
    };
    let mut set =
        doc! {"lago_sync_status":status,"lago_sync_error":error,"sync_next_retry_at":Bson::Null};
    if status == "synced" {
        set.insert("lago_synced_version", p.version);
        set.insert("lago_synced_at", bson::DateTime::now());
        if stripe_needed {
            set.insert("stripe_synced_version", p.version);
        }
    }
    if !uncertain {
        set.insert("sync_claim_id", Bson::Null);
        set.insert("sync_claim_until", Bson::Null);
    }
    let updated = coll
        .update_one(
            doc! {"_id":&p.id,"version":p.version,"sync_claim_id":&claim,"stripe_resync_epoch":p.stripe_resync_epoch},
            doc! {"$set":set,"$inc":{"sync_retry_count":1_i64}},
        )
        .await?;
    if status == "held_tax_guard" && updated.matched_count == 0 {
        // Tax drift belongs to the owner/provider state even when an edit
        // superseded the request. Never lose the alarm on a stale version.
        coll.update_one(
            doc! {"_id":&p.id,"sync_claim_id":&claim},
            doc! {"$set":{"lago_sync_status":"held_tax_guard","lago_sync_error":error}},
        )
        .await?;
    }
    if updated.matched_count == 0 && !uncertain {
        coll.update_one(
            doc! {"_id":&p.id,"sync_claim_id":&claim},
            doc! {"$set":{"sync_claim_id":Bson::Null,"sync_claim_until":Bson::Null}},
        )
        .await?;
    }
    if !uncertain {
        super::country_tax::claim::release(db, owner, &claim).await?;
    }
    get(db, owner).await
}

/// Called only for new checkouts; settlements and replays never enter here.
pub(crate) async fn checkout_ready(
    db: &Database,
    lago: &dyn LagoApi,
    stripe: Option<&super::stripe::Stripe>,
    owner: &str,
    wallet: &BillingWallet,
    sync_needed: bool,
) -> AppResult<()> {
    // Cold provisioning has already made this request's sole provider attempt.
    let p = if sync_needed {
        sync(db, lago, stripe, owner, Some(wallet)).await?
    } else {
        get(db, owner).await?
    };
    if p.is_some_and(|p| {
        p.lago_sync_status != BillingProfileSyncStatus::Synced
            || p.lago_synced_version != p.version
            || (wallet.stripe_enrollment.is_some() && p.stripe_synced_version != p.version)
    }) {
        return Err(AppError::BillingProfileSyncPending);
    }
    Ok(())
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReleaseTaxGuard {
    pub reason: String,
}
pub async fn release_tax_guard(
    db: &Database,
    owner: &str,
    input: ReleaseTaxGuard,
    actor: &AuditActor,
    key: &[u8],
) -> AppResult<()> {
    if Uuid::parse_str(owner).is_err()
        || input.reason.trim().is_empty()
        || input.reason.len() > 500
        || input.reason.chars().any(char::is_control)
    {
        return Err(AppError::ValidationError(
            "A valid owner and bounded release reason are required".into(),
        ));
    }
    let release_token = Uuid::new_v4().to_string();
    let ctx = (db, owner, input, actor, key, &release_token);
    transaction_service::run_db_only(db,&ctx,|tx,c|Box::pin(async move {
        let (db,owner,input,actor,key,release_token)=c;
        crate::services::erasure_admission::fence_in_session(db, owner, tx).await?;
        let live = db.collection::<Document>(USERS).update_one(
            doc!{"_id":*owner,"credit_funding_deleting":{"$ne":true}},
            doc!{"$inc":{"billing_profile_fence":1_i64}}).session(&mut *tx).await?;
        if live.matched_count != 1 { return Err(AppError::NotFound("Billing owner unavailable".into())); }
        if super::country_tax::claim::active_in_session(db,tx,owner).await? {return Err(AppError::Conflict("Profile provider sync is still active".into()))}
        if !super::country_tax::claim::acquire_in_session(db,tx,owner,release_token).await? {return Err(AppError::Conflict("Profile provider sync is still active".into()))}
        let changed=db.collection::<Document>(COLLECTION_NAME).find_one_and_update(
            doc!{"owner_id":*owner,"lago_sync_status":"held_tax_guard","$or":[{"sync_claim_until":Bson::Null},{"$expr":{"$lte":["$sync_claim_until","$$NOW"]}}]},
            doc!{"$set":{"lago_sync_status":"pending_retry","lago_sync_error":Bson::Null,"sync_claim_id":Bson::Null,"sync_claim_until":Bson::Null,"sync_retry_count":0_i64,"sync_next_retry_at":Bson::Null}})
            .session(&mut *tx).await?.ok_or_else(||AppError::Conflict("Profile is not held or its sync is still active".into()))?;
        super::country_tax::claim::release_in_session(db,tx,owner,release_token).await?;
        audit_service::log_actor_event_in_session(db,tx,key,actor,"billing_profile_tax_guard_released",serde_json::json!({"owner_id":owner,"version":changed.get_i64("version").ok(),"hold_kind":changed.get_str("lago_sync_error").unwrap_or("legacy_unspecified"),"reason":input.reason})).await?;Ok(())
    })).await.map_err(|error| match error {
        AppError::DatabaseError(ref e) if super::provisioning::is_duplicate_key_error(e) =>
            AppError::Conflict("Profile provider sync is still active".into()),
        other => other,
    })
}
