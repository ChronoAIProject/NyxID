use super::transcript::{Segment, Speaker};
use super::{control, echo, session};
use crate::models::assistant_voice_session::{COLLECTION_NAME, VoiceSession};
use chrono::{Duration, Utc};
use mongodb::bson::{self, doc};

#[tokio::test]
async fn late_stale_heartbeat_must_not_retime_an_earlier_playback_advance() {
    let (state, _, call) = super::tests::setup("voice_lag_stale_heartbeat").await;
    let created = Utc::now() - Duration::seconds(20);
    let advanced_at = bson::DateTime::from_chrono(created + Duration::milliseconds(2000));
    let sessions = state.db.collection::<VoiceSession>(COLLECTION_NAME);
    sessions.update_one(doc! {"_id": &call.id}, doc! {"$set": {
        "created_at": bson::DateTime::from_chrono(created), "state": "active",
        "heartbeat_at": advanced_at,
        "playback_ms": 1500_i64, "playback_revision": 1_i64,
        "playback_advance": {"watermark_ms": 1500_i64, "generation": call.generation, "at": advanced_at},
    }}).await.unwrap();
    let prior = sessions
        .find_one(doc! {"_id": &call.id})
        .await
        .unwrap()
        .unwrap();
    for (revision, watermark) in [(2, 1400), (3, 1500)] {
        session::heartbeat(
            &state.db,
            &prior,
            prior.generation,
            watermark,
            true,
            revision,
        )
        .await
        .unwrap();
        let latest = sessions
            .find_one(doc! {"_id": &call.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.playback_ms, 1500);
        assert!(latest.heartbeat_at > prior.heartbeat_at);
        // First observation deliberately occurs after the stale report is accepted.
        let mut lag = echo::PlaybackLag::default();
        lag.observe_session(&latest);
        let input = Segment {
            id: "caller".into(),
            speaker: Speaker::User,
            text: "hang up".into(),
            start_ms: 19_000,
            end_ms: 19_500,
            sealed: true,
            complete: true,
            interrupted: false,
            fragments: vec![],
        };
        let output = Segment {
            id: "assistant".into(),
            speaker: Speaker::Assistant,
            text: "The weather is sunny.".into(),
            start_ms: 1000,
            end_ms: 1500,
            ..input.clone()
        };
        let now = tokio::time::Instant::now();
        let hangup = control::Hangup::from_speech(&input, now).unwrap();
        assert!(
            !control::possible_echo(&input, [&output].into_iter(), lag.milliseconds()),
            "a stale heartbeat retimed old playback; sampled lag={}ms",
            lag.milliseconds()
        );
        assert_eq!(lag.milliseconds(), 500);
        assert!(hangup.ready(
            std::iter::empty(),
            0,
            now + std::time::Duration::from_secs(5)
        ));
    }
    let closing = session::end_from_speech(&state.db, &prior).await.unwrap();
    assert_eq!(
        closing.state,
        crate::models::assistant_voice_session::SessionState::Closing
    );
    assert!(closing.end_requested);
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn playback_samples_follow_atomic_advances_and_survive_mixed_writers() {
    let (state, _, call) = super::tests::setup("voice_playback_samples").await;
    let rows = state.db.collection::<bson::Document>(COLLECTION_NAME);
    // An old row has no advance evidence; serde must still admit it.
    rows.update_one(
        doc! {"_id": &call.id},
        doc! {
            "$set": {"created_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(30))},
            "$unset": {"playback_advance": ""},
        },
    )
    .await
    .unwrap();
    let read = async || {
        let raw = rows
            .find_one(doc! {"_id": &call.id})
            .await
            .unwrap()
            .unwrap();
        let row = bson::from_document::<VoiceSession>(raw.clone()).unwrap();
        (raw, row)
    };
    let (_, legacy) = read().await;
    assert!(legacy.playback_advance.is_none());
    let mut lag = echo::PlaybackLag::default();
    lag.observe_session(&legacy);
    assert_eq!(lag.milliseconds(), 0);

    session::heartbeat(&state.db, &legacy, legacy.generation, 1000, true, 1)
        .await
        .unwrap();
    let (advanced_raw, advanced) = read().await;
    let sample = advanced.playback_advance.as_ref().unwrap();
    assert_eq!(sample.watermark_ms, 1000);
    assert_eq!(sample.generation, advanced.generation);
    assert_eq!(sample.at, advanced.heartbeat_at);
    assert_eq!(
        advanced_raw
            .get_document("playback_advance")
            .unwrap()
            .get_datetime("at")
            .unwrap()
            .to_chrono(),
        sample.at
    );
    lag.observe_session(&advanced);
    assert_eq!(
        lag.milliseconds(),
        (sample.at - advanced.created_at).num_milliseconds() - 1000
    );

    // Rejected revisions change neither the maximum nor its evidence or liveness.
    session::heartbeat(&state.db, &advanced, advanced.generation, 2000, true, 1)
        .await
        .unwrap();
    assert_eq!(read().await.0, advanced_raw);
    for (revision, watermark) in [(2, 900), (3, 1000)] {
        session::heartbeat(
            &state.db,
            &advanced,
            advanced.generation,
            watermark,
            false,
            revision,
        )
        .await
        .unwrap();
        let (raw, row) = read().await;
        assert_eq!(
            raw.get_document("playback_advance").unwrap(),
            advanced_raw.get_document("playback_advance").unwrap()
        );
        assert_eq!(row.playback_ms, 1000);
        assert!(row.inaudible_until_ms >= 30_000);
        assert_eq!(row.playback_revision, revision);
    }
    session::heartbeat(&state.db, &advanced, advanced.generation, 2000, true, 4)
        .await
        .unwrap();
    let (_, next) = read().await;
    let next_sample = next.playback_advance.as_ref().unwrap();
    assert_eq!(next_sample.watermark_ms, next.playback_ms);
    assert_eq!(next_sample.at, next.heartbeat_at);
    assert!(next_sample.at >= sample.at);

    // An old replica can update the watermark while leaving an obsolete sample.
    rows.update_one(
        doc! {"_id": &call.id},
        doc! {"$max": {"playback_ms": 2500_i64}},
    )
    .await
    .unwrap();
    let (_, old_writer) = read().await;
    lag.observe_session(&old_writer);
    assert_eq!(lag.milliseconds(), 0);
    session::heartbeat(&state.db, &old_writer, old_writer.generation, 3000, true, 5)
        .await
        .unwrap();
    let (_, valid) = read().await;
    lag.observe_session(&valid);
    assert!(lag.milliseconds() > 0);

    // Generation changes invalidate old evidence even if the watermark is equal.
    rows.update_one(doc! {"_id": &call.id}, doc! {"$inc": {"generation": 1}})
        .await
        .unwrap();
    let (recovered_raw, recovered) = read().await;
    lag.observe_session(&recovered);
    assert_eq!(lag.milliseconds(), 0);
    session::heartbeat(&state.db, &valid, valid.generation, 4000, true, 6)
        .await
        .unwrap();
    assert_eq!(read().await.0, recovered_raw);
    assert!(
        session::heartbeat(&state.db, &recovered, valid.generation, 4000, true, 6)
            .await
            .is_err()
    );
    assert_eq!(read().await.0, recovered_raw);
    session::heartbeat(&state.db, &recovered, recovered.generation, 4000, true, 6)
        .await
        .unwrap();
    let (_, current) = read().await;
    let current_sample = current.playback_advance.as_ref().unwrap();
    assert_eq!(current_sample.generation, recovered.generation);
    assert_eq!(current_sample.watermark_ms, current.playback_ms);
    assert_eq!(current_sample.at, current.heartbeat_at);
    lag.observe_session(&current);
    assert!(lag.milliseconds() > 0);
    state.db.drop().await.unwrap();
}
