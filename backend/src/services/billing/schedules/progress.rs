use chrono::{DateTime, Utc};
use mongodb::bson::{self, doc};

use crate::errors::{AppError, AppResult};
use crate::models::credit_grant::{COLLECTION_NAME as CREDIT_GRANTS, CreditGrant};

pub(super) async fn count_period_grants(
    db: &mongodb::Database,
    schedule_id: &str,
    period_start: DateTime<Utc>,
    session: Option<&mut mongodb::ClientSession>,
) -> AppResult<i64> {
    let grants = db.collection::<CreditGrant>(CREDIT_GRANTS);
    let query = grants.count_documents(doc! {
        "schedule_origin.schedule_id": schedule_id,
        "schedule_origin.period_start": bson::DateTime::from_chrono(period_start),
    });
    let count = match session {
        Some(tx) => query.session(tx).await?,
        None => query.await?,
    };
    i64::try_from(count)
        .map_err(|_| AppError::Internal("credit schedule grant count overflowed".to_string()))
}

// Publish only a lower bound derived from durable grant identities. Other
// issuers can count the same grants before this update reaches MongoDB.
pub(in crate::services::billing) async fn refresh_count(
    db: &mongodb::Database,
    period: &crate::models::credit_schedule_period::CreditSchedulePeriod,
    mut session: Option<&mut mongodb::ClientSession>,
) -> AppResult<()> {
    use crate::models::credit_schedule_period::{COLLECTION_NAME, CreditSchedulePeriod};

    let count = count_period_grants(
        db,
        &period.schedule_id,
        period.period_start,
        session.as_deref_mut(),
    )
    .await?;
    let periods = db.collection::<CreditSchedulePeriod>(COLLECTION_NAME);
    let update = periods.update_one(
        doc! { "_id": &period.id },
        doc! { "$max": { "disbursed_count": count } },
    );
    match session {
        Some(tx) => update.session(tx).await?,
        None => update.await?,
    };
    Ok(())
}
