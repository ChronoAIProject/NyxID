use super::*;
use crate::services::{
    assistant_service_execution,
    guild::{registration, sync, worker::tests::id},
};
use serde_json::json;

#[tokio::test]
async fn wait_details_are_private_and_only_annotate_visible_rows_in_the_same_workspace() {
    registration::TEST_READY
        .scope((), async {
            let (state, owner, _, server) = sync::tests::fixture().await;
            let runtime = &state.guild.as_ref().unwrap().runtime_id;
            let ws = id("wsp");
            let at = DateTime::from_chrono(Utc::now() + TimeDelta::minutes(26));
            let queue = state.db.collection::<Document>(guild_run::COLLECTION_NAME);
            queue
                .insert_one(
                    doc! {"workspace_id":&ws,"item":id("wrk"),"remote_id":id("agt"),
                        "user_id":&owner,"runtime_id":runtime,"phase":"offered","sequence":1,
                        "local_wait":{"reason":"day","until":at}
                    },
                )
                .await
                .unwrap();
            for viewer in [Some(owner.as_str()), Some("other"), None] {
                let expected = if viewer == Some(owner.as_str()) {
                    json!({"work":"start","reason":"day","limit":1000,"resumes_at":at.to_chrono()})
                } else {
                    json!({"work":"start","reason":"owner_limit"})
                };
                for (surface, mut page) in [
                    (
                        Surface::Items,
                        json!({"items":[{"id":id("wrk"),"status":"queued"}]}),
                    ),
                    (Surface::Agents, json!({"items":[{"id":id("agt")}]})),
                    (Surface::Team, json!({"agents":[{"id":id("agt")}]})),
                    (
                        Surface::Activity,
                        json!({"items":[{"item":{"id":id("wrk")}}]}),
                    ),
                    (Surface::Item, json!({"id":id("wrk"),"status":"queued"})),
                ] {
                    annotate(&state, "other", viewer, surface, &mut page)
                        .await
                        .unwrap();
                    assert!(surface.rows(&mut page)[0].get("local_wait").is_none());
                    annotate(&state, &ws, viewer, surface, &mut page)
                        .await
                        .unwrap();
                    assert_eq!(surface.rows(&mut page)[0]["local_wait"], expected);
                }
            }
            queue
                .update_one(doc! {}, doc! {"$set":{"phase":"claiming"}})
                .await
                .unwrap();
            let mut page = json!({"id":id("wrk"),"status":"queued"});
            annotate(&state, &ws, Some(&owner), Surface::Item, &mut page)
                .await
                .unwrap();
            assert!(page.get("local_wait").is_none());
            server.abort();
            state.db.drop().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn two_replicas_deliver_one_private_event_per_window_and_separate_question_notices() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, owner, _, server) = sync::tests::fixture().await;
                let db = &state.db;
                let notices = db.collection::<Document>(assistant_service_execution::COLLECTION);
                let enqueue = || {
                    crate::services::transaction_service::run_db_only(db, &owner, |tx, owner| {
                        let db = db.clone();
                        Box::pin(async move {
                            crate::services::erasure_admission::fence_in_session(&db, owner, tx)
                                .await?;
                            for budget in [Budget::Work, Budget::Questions] {
                                super::notices::enqueue(&db, tx, owner, budget, Reason::Hour, None)
                                    .await?;
                            }
                            Ok(())
                        })
                    })
                };
                let (a, b) = tokio::join!(enqueue(), enqueue());
                a.unwrap();
                b.unwrap();
                assert_eq!(
                    notices.count_documents(doc! {"kind":KIND}).await.unwrap(),
                    2
                );
                let first = notices
                    .find_one(doc! {"kind":KIND,"questions":false})
                    .await
                    .unwrap()
                    .unwrap();
                use crate::services::assistant_notification_service as feed;
                feed::cache_features(db, &owner, &[feed::FLAG_KEY.to_owned()]);
                let (a, b) = tokio::join!(
                    Box::pin(deliver(&state, &first)),
                    Box::pin(deliver(&state, &first))
                );
                a.unwrap();
                b.unwrap();
                enqueue().await.unwrap();
                let feed = db
                    .collection::<Document>(crate::models::assistant_notification::COLLECTION_NAME);
                assert_eq!(
                    feed.count_documents(doc! {"user_id":&owner,"kind":"agent_update",
                    "reason":"workspace_limit","count":1})
                        .await
                        .unwrap(),
                    1
                );
                let messages =
                    db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME);
                assert_eq!(
                    messages
                        .count_documents(doc! {"role":"event","user_id":&owner})
                        .await
                        .unwrap(),
                    1
                );
                assert_eq!(
                    notices
                        .count_documents(doc! {"kind":KIND,"pending":true})
                        .await
                        .unwrap(),
                    1
                );
                notices
                    .update_one(
                        doc! {"kind":KIND,"questions":false},
                        doc! {"$set":{"expires_at":DateTime::from_millis(0)}},
                    )
                    .await
                    .unwrap();
                enqueue().await.unwrap();
                assert_eq!(
                    notices
                        .count_documents(doc! {"kind":KIND,"pending":true})
                        .await
                        .unwrap(),
                    2
                );
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}
