use super::session;
use crate::models::assistant_voice::{REQUESTS, RequestState, VoiceRequest};
use crate::models::assistant_voice_session::{COLLECTION_NAME, SessionState};
use mongodb::bson::doc;

#[tokio::test]
async fn spoken_end_is_generation_fenced_idempotent_and_preserves_accepted_work() {
    let (state, thread, call) = super::tests::setup("spoken_end_fences").await;
    let call = session::write(&state.db, &call, doc! {"state": "active"})
        .await
        .unwrap();
    let request = crate::services::assistant_voice::enqueue(
        &state.db,
        &call.user_id,
        &thread.id,
        &call.id,
        "accepted-before-hangup",
        "List connected services",
    )
    .await
    .unwrap();
    let mut future = call.clone();
    future.generation += 1;
    assert!(session::end_from_speech(&state.db, &future).await.is_err());
    let current = session::get(&state.db, &call.user_id, &thread.id, &call.id)
        .await
        .unwrap();
    assert_eq!(current.state, SessionState::Active);
    assert!(!current.end_requested);

    let closing = session::end_from_speech(&state.db, &call).await.unwrap();
    assert_eq!(closing.state, SessionState::Closing);
    assert!(closing.end_requested && closing.live_slot);
    assert_eq!(closing.end_reason.as_deref(), Some("user_ended"));
    assert_eq!(closing.control_revision, call.control_revision + 1);
    let duplicate = session::end_from_speech(&state.db, &call).await.unwrap();
    assert_eq!(duplicate.control_revision, closing.control_revision);
    let accepted = state
        .db
        .collection::<VoiceRequest>(REQUESTS)
        .find_one(doc! {"_id": &request.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(accepted.state, RequestState::Queued);
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn older_generation_spoken_end_leaves_recovered_row_unchanged() {
    let (state, _, call) = super::tests::setup("spoken_end_older_generation").await;
    let rows = state
        .db
        .collection::<mongodb::bson::Document>(COLLECTION_NAME);
    // Keep the owner and lease valid so only generation can reject the old worker.
    rows.update_one(
        doc! {"_id": &call.id},
        doc! {"$set": {"state": "active"}, "$inc": {"generation": 1}},
    )
    .await
    .unwrap();
    let before = rows
        .find_one(doc! {"_id": &call.id})
        .await
        .unwrap()
        .unwrap();
    let result = session::end_from_speech(&state.db, &call).await;
    let after = rows
        .find_one(doc! {"_id": &call.id})
        .await
        .unwrap()
        .unwrap();
    state.db.drop().await.unwrap();
    assert_eq!(
        after, before,
        "an old worker must not mutate any recovered field"
    );
    assert!(result.is_err());
}
