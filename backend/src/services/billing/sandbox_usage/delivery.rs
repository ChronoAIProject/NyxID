use mongodb::{
    ClientSession, Database,
    bson::{DateTime, Document, doc},
};

use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_wallet::BillingWallet,
        usage_meter::{COLLECTION_NAME, UsageMeterRow},
    },
};

use super::{fleet::require_raw_financial_fleet_in_session, sandbox_runtime::METRICS};

pub(in crate::services::billing) const RAW_ORIGIN: &str = "raw_usage_v2";

pub(in crate::services::billing) fn is_raw_origin(row: &UsageMeterRow) -> bool {
    row.operation.as_deref() == Some(RAW_ORIGIN) && METRICS.contains(&row.metric)
}

pub(in crate::services::billing) fn raw_usage_filter() -> Document {
    doc! { "operation": RAW_ORIGIN, "metric": { "$in": METRICS.map(|metric| metric.as_str()).to_vec() } }
}

pub(in crate::services::billing) async fn can_publish_provider_balance(
    db: &Database,
    session: &mut ClientSession,
    wallet: &BillingWallet,
    can_clear_existing_pending: bool,
) -> AppResult<bool> {
    match require_raw_financial_fleet_in_session(db, session).await {
        Ok(()) => (),
        Err(AppError::SecurityReadinessUnavailable) => return Ok(false),
        Err(error) => return Err(error),
    }

    let mut filter = raw_usage_filter();
    filter.insert("wallet_id", wallet.id.as_str());
    if can_clear_existing_pending {
        filter.insert("lago_acked", false);
    } else {
        // Pending exposure still includes every component until the snapshot can
        // replace it in full, including ones Lago has accepted since the last sync.
        filter.insert(
            "$or",
            vec![
                doc! { "lago_acked": false },
                doc! { "updated_at": { "$gte": DateTime::from_chrono(wallet.balance_synced_at) } },
            ],
        );
    }
    Ok(db
        .collection::<Document>(COLLECTION_NAME)
        .find_one(filter)
        .projection(doc! { "_id": 1 })
        .session(session)
        .await?
        .is_none())
}
