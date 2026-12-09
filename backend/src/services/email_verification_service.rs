use std::time::Duration;

use chrono::Utc;
use mongodb::{Database, bson::doc};
use zeroize::Zeroizing;

use crate::{
    crypto::token::{generate_random_token, hash_token},
    errors::{AppError, AppResult},
    models::user::{COLLECTION_NAME as USERS, User},
};

use super::{coordination_service::RateWindowStore, transaction_service::durable_database};

pub(crate) fn normalize_email(email: &str) -> String {
    email.trim().to_lowercase()
}

async fn require_attempt(
    db: &Database,
    namespace: &str,
    key: &str,
    limit: u64,
    seconds: u64,
) -> AppResult<()> {
    let admission =
        RateWindowStore::admit(db, namespace, key, limit, Duration::from_secs(seconds)).await?;
    if admission.allowed {
        return Ok(());
    }
    let delay = (admission.reset_at - Utc::now()).num_milliseconds().max(1) as u64;
    Err(AppError::RateLimitedWithRetry {
        retry_after: delay.div_ceil(1000),
    })
}

pub(crate) async fn prepare_resend(
    db: &Database,
    email: &str,
    ip: &str,
    delivery_enabled: bool,
) -> AppResult<Option<Zeroizing<String>>> {
    let db = durable_database(db);
    let email = normalize_email(email);
    // Unknown addresses consume the same shared budgets as existing accounts.
    require_attempt(&db, "verification_resend_ip", ip, 5, 60).await?;
    require_attempt(&db, "verification_resend_email_minute", &email, 1, 60).await?;
    require_attempt(&db, "verification_resend_email_hour", &email, 5, 3600).await?;
    if !delivery_enabled {
        return Ok(None);
    }

    let token = Zeroizing::new(generate_random_token());
    let updated = db
        .collection::<User>(USERS)
        .update_one(
            doc! {
                "email": &email,
                "is_active": true,
                "email_verified": false,
                "password_hash": {"$type": "string"},
                "platform_personal_deleting": {"$ne": true},
                "$or": [{"user_type": "person"}, {"user_type": {"$exists": false}}],
            },
            vec![doc! {"$set": {
                "email_verification_token": hash_token(&token),
                "email_verification_expires_at": {"$dateAdd": {
                    "startDate": "$$NOW", "unit": "hour", "amount": 24,
                }},
                "updated_at": "$$NOW",
            }}],
        )
        .await?;
    tracing::debug!(
        issued = updated.matched_count == 1,
        "Processed email verification recovery"
    );
    Ok((updated.matched_count == 1).then_some(token))
}

#[cfg(test)]
#[path = "email_verification_tests.rs"]
mod tests;
