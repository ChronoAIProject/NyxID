use super::*;
use mongodb::ClientSession;

pub(super) fn configuration_changed() -> AppError {
    AppError::Conflict(
        "The webhook configuration changed. Refresh its delivery history before replaying.".into(),
    )
}

pub(super) async fn claim(
    db: &Database,
    trigger: &Trigger,
    record: &TriggerDeliveryRecord,
    expectation: Option<ReplayExpectation<'_>>,
) -> AppResult<chrono::DateTime<Utc>> {
    let Some(expected) = expectation else {
        return claim_record(db, record, None, None).await;
    };
    let db = db.clone();
    let trigger = trigger.clone();
    let record = record.clone();
    let revision = expected.revision;
    let attempts = expected.attempts;
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .write_concern(mongodb::options::WriteConcern::majority())
        .and_run2(async move |session| {
            let result: AppResult<chrono::DateTime<Utc>> = async {
                // Share the scheduler's write fence without changing its
                // configuration generation: active runs retain that generation
                // through completion. A snapshot read alone allows write skew.
                let admitted = db
                    .collection::<Trigger>(TRIGGERS)
                    .update_one(
                        doc! {
                            "_id": &trigger.id,
                            "user_id": &trigger.user_id,
                            "updated_at": bson::DateTime::from_millis(revision),
                        },
                        doc! { "$inc": { "run_version": 1_i64 } },
                    )
                    .session(&mut *session)
                    .await?;
                if admitted.modified_count != 1 {
                    return Err(configuration_changed());
                }
                claim_record(&db, &record, Some(attempts), Some(session)).await
            }
            .await;
            transactions::transaction_result(result)
        })
        .await
        .map_err(transactions::map_transaction_error)
}

async fn claim_record(
    db: &Database,
    record: &TriggerDeliveryRecord,
    attempts: Option<u32>,
    session: Option<&mut ClientSession>,
) -> AppResult<chrono::DateTime<Utc>> {
    let mut filter = doc! {
        "_id": &record.id,
        "trigger_id": &record.trigger_id,
        "expires_at": { "$gt": bson::DateTime::now() },
    };
    filter.insert("created_at", bson::DateTime::from_chrono(record.created_at));
    filter.insert("attempts", i64::from(attempts.unwrap_or(record.attempts)));
    filter.insert("status", doc! { "$in": ["delivered", "failed"] });
    let reserved_at = Utc::now();
    let records = db.collection::<TriggerDeliveryRecord>(TRIGGER_DELIVERIES);
    let update = records.update_one(
        filter,
        doc! {
            "$set": { "status": "pending", "updated_at": bson::DateTime::from_chrono(reserved_at) },
            "$unset": { "delivered_at": "" },
        },
    );
    let result = match session {
        Some(session) => update.session(session).await?,
        None => update.await?,
    };
    if result.matched_count != 1 {
        return Err(AppError::Conflict(
            "The delivery changed. Refresh its history before replaying.".into(),
        ));
    }
    Ok(reserved_at)
}
