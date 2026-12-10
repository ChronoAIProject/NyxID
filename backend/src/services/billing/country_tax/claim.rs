//! One actual common Mongo write fence; never read-both/write-own claim skew.
use crate::{
    errors::{AppError, AppResult},
    models::billing_lago_customer_claim::{BillingLagoCustomerClaim, COLLECTION_NAME},
    services::erasure_admission,
};
use bson::{Document, doc};
use mongodb::{ClientSession, Database};

pub(crate) async fn acquire_in_session(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    token: &str,
) -> AppResult<bool> {
    erasure_admission::fence_in_session(db, owner, tx).await?;
    let live = db
        .collection::<Document>("users")
        .find_one(
            doc! {"_id":owner,"credit_funding_deleting":{"$ne":true},"is_active":{"$ne":false}},
        )
        .session(&mut *tx)
        .await?;
    if live.is_none() {
        return Err(AppError::NotFound("Billing owner unavailable".into()));
    }
    let rows = db.collection::<Document>(COLLECTION_NAME);
    if rows
        .find_one(doc! {"_id":owner})
        .session(&mut *tx)
        .await?
        .is_none()
    {
        // A cold insert race can abort the transaction with11000; callers map
        // that exact error to normal contention, never continue an aborted tx.
        db.collection::<BillingLagoCustomerClaim>(COLLECTION_NAME)
            .insert_one(BillingLagoCustomerClaim {
                id: owner.into(),
                owner_id: owner.into(),
                token: None,
                claim_until: None,
            })
            .session(&mut *tx)
            .await?;
    }
    let changed=rows.update_one(
        doc! {"_id":owner,"$or":[{"claim_until":null},{"$expr":{"$lte":["$claim_until","$$NOW"]}}]},
        vec![doc! {"$set":{"token":token,"claim_until":{"$dateAdd":{"startDate":"$$NOW","unit":"second","amount":120}}}}],
    ).session(&mut *tx).await?;
    Ok(changed.matched_count == 1)
}
pub(crate) async fn release_in_session(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    token: &str,
) -> AppResult<()> {
    db.collection::<Document>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":owner,"token":token},
            doc! {"$set":{"token":null,"claim_until":null}},
        )
        .session(&mut *tx)
        .await?;
    Ok(())
}
pub(crate) async fn release(db: &Database, owner: &str, token: &str) -> AppResult<()> {
    db.collection::<Document>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":owner,"token":token},
            doc! {"$set":{"token":null,"claim_until":null}},
        )
        .await?;
    Ok(())
}
pub(crate) async fn active_in_session(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
) -> AppResult<bool> {
    Ok(db
        .collection::<Document>(COLLECTION_NAME)
        .find_one(doc! {"_id":owner,"$expr":{"$gt":["$claim_until","$$NOW"]}})
        .session(&mut *tx)
        .await?
        .is_some())
}
pub(super) fn unavailable() -> AppError {
    AppError::BillingProviderUnavailable(
        "Billing country tax readiness requires verification".into(),
    )
}
