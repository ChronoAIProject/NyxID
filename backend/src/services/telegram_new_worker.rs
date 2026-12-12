use bson::doc;
use chrono::{Duration, Utc};
use futures::{StreamExt, stream};
use mongodb::options::ReturnDocument;

use super::telegram_new_service::TelegramNewService;
use crate::errors::AppResult;
use crate::models::telegram_bot_request::{COLLECTION_NAME, TelegramBotRequest};

impl TelegramNewService<'_> {
    pub async fn complete_pending_creations(&self) -> AppResult<()> {
        // Both expiration and connection claims require an active request.
        if self
            .db
            .collection::<bson::Document>(COLLECTION_NAME)
            .find_one(doc! {"active": true})
            .projection(doc! {"active":1,"_id":0})
            .await?
            .is_none()
        {
            return Ok(());
        }
        self.expire().await?;
        let requests = self.db.collection::<TelegramBotRequest>(COLLECTION_NAME);
        let mut claimed = Vec::new();
        for _ in 0..25 {
            let Some(work) = super::shutdown::process().background() else {
                break;
            };
            let Some(request) = requests.find_one_and_update(
                doc! {
                    "auto_connect": true, "active": true,
                    "status": {"$in": ["ready", "provisioning"]},
                    "$or": [{"next_connection_attempt_at": null}, {"next_connection_attempt_at": {"$lte": bson::DateTime::now()}}],
                },
                doc! {
                    "$set": {"next_connection_attempt_at": bson::DateTime::from_chrono(Utc::now() + Duration::seconds(60))},
                    "$inc": {"connection_attempts": 1_i64, "connection_generation": 1_i64},
                },
            ).sort(doc! {"next_connection_attempt_at": 1, "created_at": 1})
                .return_document(ReturnDocument::After).await? else { break };
            let release = super::shutdown::process().register_release(super::shutdown::Release {
        safe_after_stop: false,
                db: self.db.clone(), collection: COLLECTION_NAME,
                filter: doc! {"_id": &request.id, "connection_generation": request.connection_generation,
                    "auto_connect": true, "active": true, "status": {"$in": ["ready", "provisioning"]}},
                update: doc! {"$set": {"next_connection_attempt_at": bson::DateTime::from_millis(0)}},
            });
            claimed.push((request, work, release));
        }
        stream::iter(claimed).for_each_concurrent(8, |(request, work, release)| {
            let requests = &requests;
            async move {
            let _work = work;
            let Some(bot_id) = request.telegram_bot_id else { return };
            if let Err(error) = self.connect_claimed(&request, bot_id).await {
                let delay = 2_i64.pow(request.connection_attempts.min(5));
                let _ = requests.update_one(
                    doc! {"_id": &request.id, "connection_generation": request.connection_generation, "auto_connect": true, "active": true, "status": {"$in": ["ready", "provisioning"]}},
                    doc! {"$set": {
                        "next_connection_attempt_at": bson::DateTime::from_chrono(Utc::now() + Duration::seconds(delay)),
                        "connection_error": "Telegram setup is taking longer than usual. We are retrying automatically.",
                    }},
                ).await;
                // Stable code and key only: error text may carry provider detail.
                tracing::warn!(
                    request_id = %request.id,
                    attempts = request.connection_attempts,
                    error_code = error.error_code(),
                    error_key = error.error_key(),
                    "Telegram creation connection will retry"
                );
            }
            release.completed();
            }
        }).await;
        Ok(())
    }
}
