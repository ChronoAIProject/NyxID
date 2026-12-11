use mongodb::{
    ClientSession, Database,
    bson::{Bson, DateTime, Document, doc},
};

use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_wallet::{BillingWallet, COLLECTION_NAME},
        credits::Credits,
    },
};

pub(super) const REVISION_FIELD: &str = "sandbox_financial_revision";

/// Publish locally settled exposure with the same transaction as its ledger
/// entry. The provider snapshot generation also fences an in-flight readback.
pub(super) async fn apply_pending_in_session(
    db: &Database,
    session: &mut ClientSession,
    wallet: &BillingWallet,
    adjustment: Credits,
) -> AppResult<()> {
    let filter = doc! {
        "_id": &wallet.id, "owner_id": &wallet.owner_id,
        "lago_wallet_id": &wallet.lago_wallet_id,
        "lago_customer_id": &wallet.lago_customer_id,
        "lago_subscription_id": &wallet.lago_subscription_id,
        "active_settlement": Bson::Null,
        "active_topup_expiry": Bson::Null,
        "active_wallet_transfer": Bson::Null,
    };
    // Earlier metrics in the same transaction may have changed the exposure.
    let current = db
        .collection::<BillingWallet>(COLLECTION_NAME)
        .find_one(filter.clone())
        .session(&mut *session)
        .await?
        .ok_or_else(|| {
            AppError::Conflict("Sandbox wallet changed during financial application".into())
        })?;
    let pending = current.pending_lago_debits.checked_add(adjustment)?;
    let result = db
        .collection::<Document>(COLLECTION_NAME)
        .update_one(
            filter,
            doc! {
                "$set": {"pending_lago_debits": pending, "updated_at": DateTime::now()},
                "$inc": {REVISION_FIELD: 1_i64, "snapshot_generation": 1_i64},
            },
        )
        .session(session)
        .await?;
    if result.matched_count == 1 {
        Ok(())
    } else {
        Err(AppError::Conflict(
            "Sandbox wallet changed during financial application".into(),
        ))
    }
}

/// Preserve the applied wallet exposure until a provider refresh can replace
/// it in full. A dead-lettered raw delivery still owns unsettled exposure.
pub(super) async fn can_publish_provider_balance(
    db: &Database,
    session: &mut ClientSession,
    wallet: &BillingWallet,
    can_clear_existing_pending: bool,
) -> AppResult<bool> {
    let filter = if can_clear_existing_pending {
        doc! {"lago_acked":false}
    } else {
        doc! {"$or": [
            {"lago_acked":false},
            {"updated_at":{"$gte":DateTime::from_chrono(wallet.balance_synced_at)}},
        ]}
    };
    let mut filter = filter;
    filter.insert("wallet_id", wallet.id.as_str());
    filter.insert("operation", super::sandbox_usage::application::RAW_ORIGIN);
    Ok(db
        .collection::<Document>(crate::models::usage_meter::COLLECTION_NAME)
        .find_one(filter)
        .projection(doc! {"_id":1})
        .session(session)
        .await?
        .is_none())
}
