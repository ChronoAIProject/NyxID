//! Leased, adapter-driven polling. No message bodies or credentials are persisted here.

use super::coordination_service::{lease_deadline, within_lease};
use std::time::Duration;
use tokio::time::Instant;

use bson::doc;
use chrono::Utc;
use futures::{StreamExt, TryStreamExt, stream};
use mongodb::options::ReturnDocument;

use super::channel_inbound_service::{InboundDeps, process_inbound_messages};
use super::channel_platform::{BotCredentials, Ingestion, PlatformAdapter};
use crate::errors::{AppError, AppResult};
use crate::models::channel_bot::{COLLECTION_NAME, ChannelBot};

const LEASE_SECS: i64 = 90;
const POLL_LIMIT: Duration = Duration::from_secs(15 * 60);
const FINAL_WRITE_LIMIT: Duration = Duration::from_secs(5);
pub const ERROR_THRESHOLD: u32 = 5;

pub async fn sweep(state: &crate::AppState) -> AppResult<()> {
    sweep_with_adapters(
        state,
        super::channel_adapters::registered_adapters(&state.token_exchange_cache),
    )
    .await
}

pub(crate) async fn sweep_with_adapters(
    state: &crate::AppState,
    adapters: Vec<Box<dyn PlatformAdapter>>,
) -> AppResult<()> {
    for adapter in adapters {
        let Ingestion::Poll { min_interval_secs } = adapter.ingestion() else {
            continue;
        };
        let now = Utc::now();
        let filter = due_filter(adapter.platform_id(), min_interval_secs, now);
        let bots: Vec<ChannelBot> = state
            .db
            .collection::<ChannelBot>(COLLECTION_NAME)
            .find(filter)
            .sort(doc! { "last_polled_at": 1, "_id": 1 })
            .limit(100)
            .await?
            .try_collect()
            .await?;
        super::job_health::checkpoint(true);
        let adapter = adapter.as_ref();
        stream::iter(bots)
            .for_each_concurrent(8, |bot| async move {
                let result = poll_bot(state, adapter, &bot.id, min_interval_secs).await;
                super::job_health::checkpoint(result.is_ok());
                if result.is_err() {
                    tracing::warn!(bot_id = %bot.id, "Channel poll failed; continuing sweep");
                }
            })
            .await;
    }
    Ok(())
}

fn due_filter(
    platform: &str,
    min_interval_secs: u64,
    now: chrono::DateTime<Utc>,
) -> bson::Document {
    let now_bson = bson::DateTime::from_chrono(now);
    doc! {
        "platform": platform, "is_active": true, "status": "active", "webhook_registered": { "$ne": true },
        "$and": [
            { "$or": [{ "poll_lease_until": null }, { "poll_lease_until": { "$lte": now_bson } }] },
            { "$or": [{ "poll_backoff_until": null }, { "poll_backoff_until": { "$lte": now_bson } }] },
            { "$or": [{ "last_polled_at": null }, { "last_polled_at": { "$lte": bson::DateTime::from_chrono(now - chrono::Duration::seconds(min_interval_secs.min(i64::MAX as u64) as i64)) } }] },
        ],
    }
}

async fn finish_renewal<W, R>(
    poll_deadline: Instant,
    lease_deadline: Instant,
    work: impl std::future::Future<Output = W>,
    renewal: impl std::future::Future<Output = R>,
) -> (Option<R>, Option<W>) {
    let renewal = within_lease(poll_deadline.min(lease_deadline), renewal);
    tokio::pin!(renewal);
    tokio::select! {
        biased;
        reply = &mut renewal => (reply, None),
        result = work => (renewal.await, Some(result)),
    }
}

#[tokio::test(start_paused = true)]
async fn completed_poll_waits_for_the_new_cursor_fence() {
    let finished = tokio::sync::Notify::new();
    let work = async {
        finished.notify_one();
        "cursor"
    };
    let renewal = async {
        finished.notified().await;
        "new fence"
    };
    let deadline = Instant::now() + Duration::from_secs(1);
    let result = finish_renewal(deadline, deadline, work, renewal).await;
    assert_eq!(result, (Some("new fence"), Some("cursor")));
}

#[tokio::test(start_paused = true)]
async fn pending_renewal_ends_at_the_earlier_poll_or_lease_limit() {
    for (poll, lease) in [(1, 3), (3, 1)] {
        let start = Instant::now();
        let result = finish_renewal(
            start + Duration::from_secs(poll),
            start + Duration::from_secs(lease),
            std::future::ready("cursor"),
            std::future::pending::<()>(),
        )
        .await;
        assert_eq!(result, (None, Some("cursor")));
        assert_eq!(start.elapsed(), Duration::from_secs(1));
    }
}

pub(crate) async fn poll_bot(
    state: &crate::AppState,
    adapter: &dyn PlatformAdapter,
    bot_id: &str,
    min_interval_secs: u64,
) -> AppResult<()> {
    let Some(_work) = state.shutdown.background() else {
        return Ok(());
    };
    let collection = state.db.collection::<ChannelBot>(COLLECTION_NAME);
    let mut filter = due_filter(adapter.platform_id(), min_interval_secs, Utc::now());
    filter.insert("_id", bot_id);
    let ttl = Duration::from_secs(LEASE_SECS as u64);
    let mut deadline = lease_deadline(Instant::now(), ttl);
    let mut lease_until =
        bson::DateTime::from_chrono(Utc::now() + chrono::Duration::seconds(LEASE_SECS));
    let lost = || {
        AppError::ChannelPlatformError("Channel polling lease was lost; retry later".to_string())
    };
    let Some(bot) = within_lease(deadline, async {
        collection
            .find_one_and_update(filter, doc! { "$set": { "poll_lease_until": lease_until } })
            .return_document(ReturnDocument::After)
            .await
    })
    .await
    .ok_or_else(lost)??
    else {
        return Ok(());
    };

    let release = state.shutdown.register_release(super::shutdown::Release {
        safe_after_stop: false,
        db: state.db.clone(), collection: COLLECTION_NAME,
        filter: doc! {"_id": &bot.id, "poll_lease_until": lease_until, "connection_id": &bot.connection_id},
        update: doc! {"$set": {"poll_lease_until": null}},
    });

    if super::channel_billing_service::require_webhooks(&state.config, &bot.platform).is_err()
        || (bot.platform == "x" && super::channel_adapters::x::webhook_events_enabled(&bot))
    {
        super::channel_credentials::fail_bot(
            &state.db,
            &bot,
            super::channel_bot_health::codes::WEBHOOK_REQUIRED,
            "This X channel requires webhook delivery. Configure webhook credentials and select Verify.",
        )
        .await?;
        return Ok(());
    }

    let work = async {
        let token = super::channel_credentials::resolve_bot_token(
            &state.db,
            &state.encryption_keys,
            adapter,
            &bot,
        )
        .await?;
        let credentials = BotCredentials {
            billing: None,
            token: &token,
            platform_bot_id: Some(&bot.platform_bot_id),
            platform_secrets: None,
        };
        let outcome = adapter
            .poll_inbound(&state.http_client, &credentials, bot.poll_cursor.as_deref())
            .await?;
        let complete = process_inbound_messages(
            crate::services::channel_inbound_service::InboundSource::Poll,
            InboundDeps::from(state),
            &bot,
            adapter,
            &outcome.messages,
        )
        .await
        .map_err(|_| {
            AppError::ChannelPlatformError(
                "Inbound channel processing failed; the cursor was retained".to_string(),
            )
        })?;
        if !complete {
            return Err(AppError::ChannelPlatformError(
                "Inbound channel processing failed; the cursor was retained".to_string(),
            ));
        }
        Ok(outcome)
    };
    let result = {
        let poll_deadline = Instant::now() + POLL_LIMIT;
        let work = super::job_health::bounded_wait(POLL_LIMIT, work);
        tokio::pin!(work);
        let mut renew = tokio::time::interval(Duration::from_secs(20));
        renew.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        renew.tick().await;
        let completed = loop {
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(deadline) => break None,
                result = &mut work => break Some(result),
                _ = renew.tick() => {}
            }
            let started = Instant::now();
            let next =
                bson::DateTime::from_chrono(Utc::now() + chrono::Duration::seconds(LEASE_SECS));
            let update = async {
                collection.update_one(doc! { "_id": &bot.id, "is_active": true, "status": "active", "connection_id": &bot.connection_id,
                    "poll_lease_until": { "$eq": lease_until, "$gt": bson::DateTime::now() } },
                    doc! { "$set": { "poll_lease_until": next } }).await
            };
            // The expiry is also the cursor write fence. If work finishes
            // during the update, resolve that write before using the fence.
            let (reply, finished) =
                Box::pin(finish_renewal(poll_deadline, deadline, &mut work, update)).await;
            if !matches!(reply, Some(Ok(result)) if result.modified_count == 1) {
                break None;
            }
            deadline = lease_deadline(started, ttl);
            lease_until = next;
            release.update_filter(doc! {"_id": &bot.id, "poll_lease_until": lease_until, "connection_id": &bot.connection_id});
            if finished.is_some() {
                break finished;
            }
        };
        match completed {
            None => Err(lost()),
            Some(result) => result.unwrap_or_else(|_| {
                Err(AppError::ChannelPlatformError(
                    "Channel poll timed out; retry later".to_string(),
                ))
            }),
        }
    };

    // Every outcome releases only this claim; a reconnect or replacement claim fences the write.
    let fence = doc! { "_id": &bot.id, "poll_lease_until": lease_until, "connection_id": &bot.connection_id };
    let mut set = doc! { "last_polled_at": bson::DateTime::now(), "poll_lease_until": null };
    let poll_succeeded = result.is_ok();
    let failure = match result {
        Ok(outcome) => {
            if let Some(notice) = outcome.notice {
                set.insert("last_poll_notice", notice);
            }
            set.insert("poll_cursor", outcome.cursor);
            set.insert(
                "poll_backoff_until",
                outcome.backoff.map(|d| {
                    bson::DateTime::from_chrono(
                        Utc::now() + chrono::Duration::seconds(d.as_secs().min(86400) as i64),
                    )
                }),
            );
            set.insert("poll_error_count", 0);
            set.insert("error", bson::Bson::Null);
            set.insert("diagnostics.last_inbound_source", "poll");
            set.insert("diagnostics.consecutive_errors", 0);
            set.insert("diagnostics.failure_reason", bson::Bson::Null);
            None
        }
        Err(error) => {
            let code = super::channel_bot_health::failure_code(&error);
            let cause = match error {
                AppError::ChannelPlatformError(cause) | AppError::ValidationError(cause) => cause,
                _ => "Channel polling is unavailable; retry or reconnect the account".to_string(),
            };
            let count = bot.poll_error_count.saturating_add(1);
            set.insert("poll_error_count", i64::from(count));
            set.insert("error", &cause);
            set.insert("diagnostics.consecutive_errors", i64::from(count));
            set.insert("diagnostics.failure_reason", code);
            set.insert(
                "poll_backoff_until",
                bson::DateTime::from_chrono(
                    Utc::now() + chrono::Duration::seconds(30 * 2_i64.pow(count.min(6))),
                ),
            );
            (count >= ERROR_THRESHOLD).then_some((code, cause))
        }
    };
    // Check expiry at commit as well as renewal. An expired worker cannot advance the cursor.
    let mut active_fence = fence.clone();
    active_fence.insert("is_active", true);
    active_fence.insert("status", "active");
    active_fence.insert(
        "poll_lease_until",
        doc! { "$eq": lease_until, "$gt": bson::DateTime::now() },
    );
    if failure.is_some() {
        set.insert("status", "failed");
        set.insert("updated_at", bson::DateTime::now());
    }
    // A delayed command must still match the exact, live expiry on the server.
    active_fence.insert("$expr", doc! {"$gt":["$poll_lease_until","$$NOW"]});
    let write_deadline = deadline.min(Instant::now() + FINAL_WRITE_LIMIT);
    let (committed, notice) = within_lease(write_deadline, async {
        let outcome = if let Some((code, cause)) = failure {
            let (recommendation, data) =
                super::channel_credentials::failure_details(&state.db, &bot, code, &cause).await;
            let result = Box::pin(commit_failure(&state.db, active_fence, set, data)).await;
            (result, Some(recommendation))
        } else {
            let result = collection
                .update_one(active_fence, doc! { "$set": set })
                .await;
            (result.map_err(AppError::from), None)
        };
        #[cfg(test)]
        tests::delay(tests::Fault::DelayedReply).await;
        outcome
    })
    .await
    .ok_or_else(lost)?;
    // A matched write already clears the exact lease. Only a miss or error
    // needs a separate release, and a successor cannot match its fence.
    if let Ok(update) = &committed
        && update.matched_count == 1
    {
        release.completed();
        super::job_health::checkpoint(poll_succeeded);
        if let Some(recommendation) = notice {
            super::channel_bot_health::notify_failure(&state.db, &bot, &recommendation);
        }
        return Ok(());
    }
    let released = within_lease(write_deadline, async {
        #[cfg(test)]
        tests::delay(tests::Fault::DelayedRelease).await;
        collection
            .update_one(fence, doc! { "$set": { "poll_lease_until": null } })
            .await
    })
    .await
    .ok_or_else(lost)?;
    committed?;
    released?;
    release.completed();
    Ok(())
}

// Failed bots leave the sweep. Commit the audit with the status change
// so a lost commit reply cannot leave a failed bot without an audit.
async fn commit_failure(
    db: &mongodb::Database,
    fence: bson::Document,
    set: bson::Document,
    data: serde_json::Value,
) -> AppResult<mongodb::results::UpdateResult> {
    use super::{audit_service, transaction_service};
    let key = audit_service::audit_chain_hmac_key()
        .ok_or_else(|| AppError::Internal("Audit chain key unavailable".into()))?;
    let context = (db.clone(), fence, set, data);
    transaction_service::run_db_only(db, &context, move |session, (db, fence, set, data)| {
        Box::pin(async move {
            let update = db
                .collection::<ChannelBot>(COLLECTION_NAME)
                .update_one(fence.clone(), doc! { "$set": set.clone() })
                .session(&mut *session)
                .await?;
            if update.matched_count == 1 {
                audit_service::log_system_event_in_session(
                    db,
                    session,
                    key,
                    "channel_bot_failed",
                    data.clone(),
                )
                .await?;
            }
            Ok(update)
        })
    })
    .await
}

#[cfg(test)]
mod tests;
