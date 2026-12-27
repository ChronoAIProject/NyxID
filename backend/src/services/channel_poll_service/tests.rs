use super::*;
use crate::models::audit_log::COLLECTION_NAME as AUDITS;
use crate::services::{audit_chain_service, audit_service, channel_bot_service, channel_x_tests};
use wiremock::{Mock, ResponseTemplate, matchers::method};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Fault {
    DelayedReply,
    DelayedRelease,
    RejectedAudit,
}

tokio::task_local! {
    static FAULT: Fault;
}

pub(super) async fn delay(stage: Fault) {
    if FAULT.try_with(|target| *target == stage).unwrap_or(false) {
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

async fn fifth_failure(fault: Fault) -> (mongodb::Database, ChannelBot, AppResult<()>) {
    let (state, adapter, server, owner, key) = channel_x_tests::fixture().await;
    let bot = channel_x_tests::insert_bot(&state, &owner, &key).await;
    state
        .db
        .collection::<ChannelBot>(COLLECTION_NAME)
        .update_one(doc! {"_id": &bot.id}, doc! {"$set":{"poll_error_count":4}})
        .await
        .unwrap();
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&server)
        .await;
    if fault == Fault::RejectedAudit {
        if !state
            .db
            .list_collection_names()
            .await
            .unwrap()
            .iter()
            .any(|name| name == AUDITS)
        {
            state.db.create_collection(AUDITS).await.unwrap();
        }
        state
            .db
            .run_command(doc! {
                "collMod": AUDITS,
                "validator": {"event_type":{"$ne":"channel_bot_failed"}},
            })
            .await
            .unwrap();
    }
    let poll = Box::pin(poll_bot(&state, &adapter, &bot.id, 60));
    let start = Instant::now();
    let result = FAULT.scope(fault, poll).await;
    if fault == Fault::DelayedReply {
        assert_eq!(FINAL_WRITE_LIMIT, Duration::from_secs(5));
        assert!((Duration::from_secs(5)..Duration::from_secs(10)).contains(&start.elapsed()));
    }
    let current = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert_eq!(current.poll_cursor, bot.poll_cursor);
    (state.db.clone(), current, result)
}

async fn assert_audited_once(db: &mongodb::Database, bot: &ChannelBot) {
    assert_eq!(bot.status, "failed");
    assert_eq!(bot.poll_error_count, ERROR_THRESHOLD);
    assert!(bot.poll_lease_until.is_none());
    let audits = db.collection::<bson::Document>(AUDITS);
    let filter = doc! {"event_type":"channel_bot_failed","event_data.bot_id":&bot.id};
    assert_eq!(audits.count_documents(filter).await.unwrap(), 1);
    let key = audit_service::audit_chain_hmac_key().unwrap();
    let report = audit_chain_service::verify_chain(db, key, None, None, None)
        .await
        .unwrap();
    assert_eq!(report.status, audit_chain_service::AuditChainStatus::Ok);
}

#[tokio::test]
async fn delayed_release_cannot_skip_the_committed_failure_audit() {
    let (db, bot, result) = fifth_failure(Fault::DelayedRelease).await;
    assert_audited_once(&db, &bot).await;
    result.unwrap();
}

#[tokio::test]
async fn final_writes_stop_after_five_seconds_even_if_commit_reply_is_missing() {
    let (db, bot, result) = fifth_failure(Fault::DelayedReply).await;
    assert!(matches!(result, Err(AppError::ChannelPlatformError(_))));
    assert_audited_once(&db, &bot).await;
}

#[tokio::test]
async fn rejected_failure_audit_rolls_back_the_status_change() {
    let (db, bot, result) = fifth_failure(Fault::RejectedAudit).await;
    assert_eq!(bot.status, "active");
    assert_eq!(bot.poll_error_count, 4);
    assert!(bot.poll_lease_until.is_none());
    assert!(result.is_err());
    assert_eq!(
        db.collection::<bson::Document>(AUDITS)
            .count_documents(doc! {"event_type":"channel_bot_failed","event_data.bot_id":&bot.id})
            .await
            .unwrap(),
        0
    );
}
