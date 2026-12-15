use mongodb::{
    ClientSession, Database,
    bson::{DateTime, Document, doc},
};

use crate::{
    db::SCHEMA_MIGRATIONS,
    errors::{AppError, AppResult},
    services::{security_readiness_service, transaction_service::durable_database},
};

pub(crate) const CAPABILITY: &str = "billing:sandbox-raw-finance-v1";
pub(in crate::services::billing) const FINANCIAL_FLOOR: &str = "sandbox_raw_financial_protocol_v1";

pub(in crate::services::billing) async fn require_raw_financial_fleet(
    db: &Database,
) -> AppResult<()> {
    let report = security_readiness_service::report(&durable_database(db), CAPABILITY).await?;
    if report.ready && report.activated {
        Ok(())
    } else {
        Err(AppError::SecurityReadinessUnavailable)
    }
}

pub(in crate::services::billing) async fn record_raw_financial_floor_in_session(
    db: &Database,
    session: &mut ClientSession,
) -> AppResult<()> {
    db.collection::<Document>(SCHEMA_MIGRATIONS)
        .update_one(
            doc! { "_id": FINANCIAL_FLOOR },
            doc! { "$setOnInsert": { "created_at": DateTime::now() } },
        )
        .upsert(true)
        .session(session)
        .await?;
    Ok(())
}
