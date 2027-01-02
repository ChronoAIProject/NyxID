//! Small clock differences, and two servers that take the same item.
use std::cell::Cell;

use super::*;
use crate::{
    models::sandbox_usage::stream::COLLECTION_NAME as STREAMS,
    services::{
        billing::sandbox_usage::{Producer, golden_tests::CLOCK, validation},
        transaction_service::begin_journaled,
    },
};

async fn writer(f: &Fixture) -> Producer {
    sandbox_usage::schema::migrate(&f.db).await.unwrap();
    let (actor, jti) = (f.producer.id(), &f.producer.token_jti);
    f.db.collection::<Document>(crate::models::service_account::COLLECTION_NAME)
        .update_one(
            doc! {"_id":actor},
            doc! {"$set":{"allowed_scopes":WRITE_SCOPE}},
        )
        .await
        .unwrap();
    f.db.collection::<Document>(crate::models::service_account_token::COLLECTION_NAME)
        .update_one(doc! {"jti":jti}, doc! {"$set":{"scope":WRITE_SCOPE}})
        .await
        .unwrap();
    let config = AppConfig {
        sandbox_usage: Config::test_ingest(NAMESPACE),
        jwt_issuer: ISSUER.into(),
        ..crate::test_utils::test_app_config()
    };
    sandbox_usage::authorize(&f.db, &config, actor, WRITE_SCOPE, jti, WRITE_SCOPE)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_event_from_a_clock_slightly_ahead_is_kept() {
    let f = fixture("sandbox-raw-clock").await;
    let writer = writer(&f).await;
    let event = || {
        let mut event = opening_event(&f.owner, &Uuid::new_v4().to_string());
        event["produced_at_ms"] = json!("15000");
        serde_json::to_vec(&event).unwrap()
    };
    let accept = async |bytes: &[u8]| {
        let (created, answer) = custody::accept(&f.db, &writer, bytes).await?;
        Ok::<_, Error>((created, serde_json::to_value(answer).unwrap()))
    };
    CLOCK
        .scope(Cell::new(10_000), async {
            let ahead = event();
            let (created, first) = accept(&ahead).await.unwrap();
            assert!(created);
            assert_eq!(first["receipt"]["accepted_at_ms"], "15000");
            CLOCK.with(|clock| clock.set(20_000));
            assert_eq!(accept(&ahead).await.unwrap(), (false, first));
            let (_, later) = accept(&event()).await.unwrap();
            assert_eq!(later["receipt"]["accepted_at_ms"], "20000");

            CLOCK.with(|clock| clock.set(9_999));
            let early = event();
            assert!(matches!(accept(&early).await, Err(Error::ProducedInFuture)));
            CLOCK.with(|clock| clock.set(10_000));
            assert!(accept(&early).await.unwrap().0);
        })
        .await;
}

#[tokio::test]
async fn a_server_that_loses_an_item_to_another_one_reports_a_conflict() {
    let f = fixture("sandbox-raw-contention").await;
    let writer = writer(&f).await;
    let stream = Uuid::new_v4().to_string();
    let opening = serde_json::to_vec(&opening_event(&f.owner, &stream)).unwrap();
    custody::accept(&f.db, &writer, &opening).await.unwrap();

    let mut other = begin_journaled(&f.db).await.unwrap();
    f.db.collection::<Document>(STREAMS)
        .update_one(doc! {"_id":&stream}, doc! {"$inc":{"revision":1}})
        .session(&mut other)
        .await
        .unwrap();
    let lost = validation::process(&f.db, ISSUER).await.unwrap_err();
    assert!(lost.is_write_conflict(), "{lost}");
    assert!(!Error::Unavailable.is_write_conflict());

    other.abort_transaction().await.unwrap();
    assert!(validation::process(&f.db, ISSUER).await.unwrap());
}
