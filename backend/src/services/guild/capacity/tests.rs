use super::*;
use crate::services::{
    assistant_service_execution,
    guild::{registration, sync, worker::tests::id},
};
use serde_json::{Value, json};

async fn deliver_once(state: &crate::AppState, notice: &Document) -> AppResult<()> {
    deliver(state, notice, &mut false).await
}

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
                    json!({"work":"start","reason":"day","limit":20_000,"resumes_at":at.to_chrono()})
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
async fn a_goal_is_marked_while_its_hosted_agent_only_waits_for_the_parts() {
    registration::TEST_READY
        .scope((), async {
            let (state, owner, _, server) = sync::tests::fixture().await;
            let ws = id("wsp");
            let runs = state.db.collection::<Document>(guild_run::COLLECTION_NAME);
            runs.insert_one(
                doc! {"workspace_id":&ws,"item":id("wrk"),"remote_id":id("agt"),
                "user_id":&owner,"runtime_id":&state.guild.as_ref().unwrap().runtime_id,
                "active":true,"phase":"settled","has_children":true},
            )
            .await
            .unwrap();
            let marked = async |workspace: &str, viewer: Option<&str>, row: Value| {
                let mut results = Vec::new();
                for (surface, mut page) in [
                    (Surface::Item, row.clone()),
                    (Surface::Items, json!({"items":[row]})),
                    (Surface::Facts, json!({"items":[row]})),
                ] {
                    annotate(&state, workspace, viewer, surface, &mut page)
                        .await
                        .unwrap();
                    results.push(surface.rows(&mut page)[0]["waits_for_parts"] == true);
                }
                assert!(results.iter().all(|marked| *marked == results[0]));
                results[0]
            };
            let agent = json!({"type":"agent","id":id("agt")});
            let goal = json!({"id":id("wrk"),"status":"working","assignee":&agent});
            for viewer in [Some(owner.as_str()), Some("other"), None] {
                assert!(marked(&ws, viewer, goal.clone()).await);
            }
            let with = |key: &str, value: Value| {
                let mut row = goal.clone();
                row[key] = value;
                row
            };
            let department = json!({"type":"department","id":id("dep")});
            assert!(marked(&ws, None, with("assignee", department)).await);
            for row in [
                with("status", json!("waiting")),
                with("status", json!("completed")),
                with(
                    "holder",
                    json!({"type":"agent","id":format!("agt_{:026}", 2)}),
                ),
                with("holder", json!({"type":"member","id":id("mem")})),
            ] {
                assert!(!marked(&ws, None, row).await);
            }
            assert!(!marked("other", None, goal.clone()).await);
            for change in [
                doc! {"phase":"running"},
                doc! {"phase":"settled","reason":"Waiting for you"},
                doc! {"reason":null,"has_children":false},
                doc! {"has_children":true,"active":false},
            ] {
                runs.update_one(doc! {}, doc! {"$set":change})
                    .await
                    .unwrap();
                assert!(!marked(&ws, None, goal.clone()).await);
            }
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
                    Box::pin(deliver_once(&state, &first)),
                    Box::pin(deliver_once(&state, &first))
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

#[tokio::test]
async fn workspace_organization_waits_and_spend_follow_visible_agents_and_current_maintenance() {
    use crate::services::guild;
    registration::TEST_READY.scope((),Box::pin(async{
        let (state,org,remote,server)=guild::worker::tests::organization::fixture().await;
        let db=&state.db;
        let ws=id("wsp");
        let viewer=sync::tests::reviewer(db,&remote,&org,"member").await;
        let outside=sync::tests::reviewer(db,&remote,&org,"viewer").await;
        db.collection::<Document>("users").update_one(doc!{"_id":&org},doc!{"$set":{"display_name":"Studio"}}).await.unwrap();
        let mut job=doc!{"runtime_id":&state.guild.as_ref().unwrap().runtime_id,"workspace_id":&ws,"owner_kind":"organization",
           "agent_id":remote.agent.lock().unwrap().clone(),"user_id":&org,"phase":"waiting","item":id("wrk"),"credit_wait":true,"credit_reason":"payment_review","remote_id":id("agt")};
        db.collection::<Document>(guild_run::COLLECTION_NAME).insert_one(job.clone()).await.unwrap();
        let mut page=json!({"agents":[{"id":id("agt")},{"id":"other"}]});
        annotate(&state,&ws,Some(&outside),Surface::Team,&mut page).await.unwrap();
        assert_eq!(page["agents"][0]["local_wait"],json!({"reason":"organization_credit","work":"start","organization":"Studio"}));
        annotate(&state,&ws,Some(&viewer),Surface::Team,&mut page).await.unwrap();
        assert_eq!(page["agents"][0]["local_wait"]["funding"],"payment_review");
        assert!(page["agents"][1]["local_wait"].is_null());
        job.extend(doc!{"phase":"pending","ask":id("ask"),"credit_reason":"billing_setup"});
        db.collection::<Document>(guild_answer::COLLECTION_NAME).insert_one(job).await.unwrap();
        let mut questions=json!({"items":[{"id":id("ask"),"state":"open"}]});
        annotate(&state,&ws,None,Surface::Questions,&mut questions).await.unwrap();
        assert_eq!(questions["items"][0]["local_wait"]["work"],"question");
        assert!(questions["items"][0]["local_wait"]["funding"].is_null());
        annotate(&state,&ws,Some(&viewer),Surface::Questions,&mut questions).await.unwrap();
        assert_eq!(questions["items"][0]["local_wait"]["funding"],"billing_setup");
        let query=serde_json::from_value(json!({"by":"agent","from":"2026-12-01","to":"2026-12-21"})).unwrap();
        let workspace=ws.try_into().unwrap();
        for (actor,allowed) in [(&viewer,true),(&outside,false),(&viewer,false)]{
            let mut rows=[json!({"id":id("agt"),"runs":"3","runs_of_unknown_cost":"1","spend_micros":null}),
                json!({"id":"other","spend_micros":null})];
            Box::pin(guild::agent_spend(&state,actor,&workspace,&query,&mut rows)).await.unwrap();
            assert_eq!(rows[0]["spend_micros"],if allowed { json!("77") } else {serde_json::Value::Null});
            assert!(rows[1]["spend_micros"].is_null());
            db.collection::<Document>("org_memberships").update_one(doc!{"member_user_id":&viewer},doc!{"$set":{"revoked_at":DateTime::now()}}).await.unwrap();
        }
        server.abort();
    })).await;
}

#[tokio::test]
async fn workspace_confirmation_is_live_for_later_work_and_questions() {
    use crate::{models::guild_share, services::guild};
    let check = async {
        let (state, org, remote, server) = guild::worker::tests::organization::fixture().await;
        let db = &state.db;
        let agent = remote.agent.lock().unwrap().clone();
        let ws = id("wsp");
        let share = registration::current(db, &org, &agent, &ws)
            .await
            .unwrap()
            .unwrap();
        guild::organization::confirmation(db, &share).await.unwrap();
        let mut item = json!({"id":id("wrk"),"status":"queued"});
        let mut question = json!({"items":[{"id":id("ask"),"state":"open"}]});
        let mut job = doc! {"user_id":&org,"owner_kind":"organization","agent_id":&agent,
        "workspace_id":&ws,"runtime_id":&share.runtime_id,"generation":share.generation,
        "remote_id":&share.remote_id,"phase":"offered","item":id("wrk")};
        db.collection::<Document>(guild_run::COLLECTION_NAME)
            .insert_one(job.clone())
            .await
            .unwrap();
        job.extend(doc! {"phase":"pending","ask":id("ask")});
        db.collection::<Document>(guild_answer::COLLECTION_NAME)
            .insert_one(job)
            .await
            .unwrap();
        annotate(&state, &ws, None, Surface::Item, &mut item)
            .await
            .unwrap();
        annotate(&state, &ws, None, Surface::Questions, &mut question)
            .await
            .unwrap();
        assert_eq!(item["local_wait"]["reason"], "needs_confirmation");
        assert_eq!(
            question["items"][0]["local_wait"]["reason"],
            "needs_confirmation"
        );
        db.collection::<Document>(guild_share::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&share.id},
                doc! {"$set":{"organization.requires_confirmation":false}},
            )
            .await
            .unwrap();
        let mut item = json!({"id":id("wrk"),"status":"queued"});
        annotate(&state, &ws, None, Surface::Item, &mut item)
            .await
            .unwrap();
        assert!(item["local_wait"].is_null());
        server.abort();
        db.drop().await.unwrap();
    };
    registration::TEST_READY.scope((), Box::pin(check)).await;
}

#[tokio::test]
async fn workspace_confirmation_groups_agents_and_guides_outside_administrators() {
    use crate::{
        models::{assistant_agent, guild_share},
        services::guild,
    };
    let check = async {
        let (state, org, remote, server) = guild::worker::tests::organization::fixture().await;
        let db = &state.db;
        let admin = sync::tests::reviewer(db, &remote, &org, "admin").await;
        remote.reviewers.lock().unwrap().clear();
        let agent = remote.agent.lock().unwrap().clone();
        let share = registration::current(db, &org, &agent, &id("wsp"))
            .await
            .unwrap()
            .unwrap();
        let mut second = share.clone();
        second.id = uuid::Uuid::new_v4().to_string();
        second.agent_id = uuid::Uuid::new_v4().to_string();
        second.workspace_id = format!("wsp_{:026}", 3);
        remote
            .workspace_read_status
            .store(403, std::sync::atomic::Ordering::SeqCst);
        second.remote_id = Some(format!("agt_{:026}", 2));
        let agents = db.collection::<Document>(assistant_agent::COLLECTION_NAME);
        let mut other = agents.find_one(doc! {"_id":&agent}).await.unwrap().unwrap();
        other.extend(doc! {"_id":&second.agent_id,"name":"scout"});
        agents.insert_one(other).await.unwrap();
        db.collection::<guild_share::Share>(guild_share::COLLECTION_NAME)
            .insert_one(&second)
            .await
            .unwrap();
        for row in [&share, &second] {
            guild::organization::confirmation(db, row).await.unwrap();
        }
        let queue = db.collection::<Document>(assistant_service_execution::COLLECTION);
        let filter = doc! {"user_id":&admin,"pending":true,"reason":"needs_confirmation"};
        let first = queue.find_one(filter.clone()).await.unwrap().unwrap();
        let second = queue
            .find_one(filter.clone())
            .sort(doc! {"created_at":-1})
            .await
            .unwrap()
            .unwrap();
        let (a, b) = tokio::join!(
            Box::pin(deliver_once(&state, &first)),
            Box::pin(deliver_once(&state, &second))
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(queue.count_documents(filter).await.unwrap(), 0);
        let messages = db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME);
        let event = doc! {"user_id":&admin,"role":"event"};
        assert_eq!(messages.count_documents(event.clone()).await.unwrap(), 1);
        let msg = messages.find_one(event).await.unwrap().unwrap();
        let text = msg.get_str("text").unwrap();
        for label in [
            "atlas",
            "scout (a workspace that is no longer connected)",
            "Test",
            "administrator who is a member",
        ] {
            assert!(text.contains(label), "{label}");
        }
        server.abort();
        db.drop().await.unwrap();
    };
    registration::TEST_READY.scope((), Box::pin(check)).await;
}

#[tokio::test]
async fn failed_notices_leave_room_for_another_person_and_retry_after_recovery() {
    use crate::handlers::nyxbot::guest_model_notices::sweep;
    use crate::services::{assistant_service_execution::readiness_notice, guild};
    let check = async {
        let (state, org, remote, server) = guild::worker::tests::organization::fixture().await;
        let db = &state.db;
        let admin = sync::tests::reviewer(db, &remote, &org, "admin").await;
        let other = sync::tests::reviewer(db, &remote, &org, "viewer").await;
        let agent = remote.agent.lock().unwrap().clone();
        let mut share = registration::current(db, &org, &agent, &id("wsp"))
            .await
            .unwrap()
            .unwrap();
        share.workspace_id = format!("wsp_{:026}", 3);
        db.collection::<crate::models::guild_share::Share>(
            crate::models::guild_share::COLLECTION_NAME,
        )
        .replace_one(doc! {"_id":&share.id}, &share)
        .await
        .unwrap();
        remote
            .workspace_read_status
            .store(503, std::sync::atomic::Ordering::SeqCst);
        guild::organization::confirmation(db, &share).await.unwrap();
        let queue = db.collection::<Document>(assistant_service_execution::COLLECTION);
        let now = Utc::now();
        let expires = DateTime::from_chrono(now + TimeDelta::hours(1));
        // Invalid setup notices exercise the same queue independently of the directory.
        queue.insert_many((0..24).map(|i|doc!{"_id":format!("guest-{i}"),"user_id":&admin,
            "kind":readiness_notice::KIND,"pending":true,"created_at":DateTime::from_chrono(now),
            "expires_at":expires})).await.unwrap();
        let later = DateTime::from_chrono(now + TimeDelta::milliseconds(1));
        queue
            .insert_one(
                doc! {"_id":"ordinary","user_id":&other,"kind":KIND,"reason":"hour","pending":true,
                "created_at":later,"expires_at":expires},
            )
            .await
            .unwrap();
        Box::pin(sweep(&state)).await.unwrap();
        assert_eq!(
            queue
                .count_documents(doc! {"pending":true,"notice_due_at":{"$gt":DateTime::now()}})
                .await
                .unwrap(),
            25
        );
        assert_eq!(
            queue
                .count_documents(doc! {"pending":true,"user_id":&other})
                .await
                .unwrap(),
            1
        );
        Box::pin(sweep(&state)).await.unwrap();
        assert_eq!(
            queue
                .count_documents(doc! {"pending":true,"user_id":&other})
                .await
                .unwrap(),
            0
        );
        let filter = doc! {"pending":true,"reason":"needs_confirmation","user_id":&admin};
        assert_eq!(queue.count_documents(filter.clone()).await.unwrap(), 1);
        queue
            .update_one(
                filter.clone(),
                doc! {"$set":{"notice_due_at":DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        remote
            .workspace_read_status
            .store(404, std::sync::atomic::Ordering::SeqCst);
        Box::pin(sweep(&state)).await.unwrap();
        assert_eq!(queue.count_documents(filter).await.unwrap(), 0);
        server.abort();
        db.drop().await.unwrap();
    };
    registration::TEST_READY.scope((), Box::pin(check)).await;
}

#[tokio::test]
async fn workspace_outage_retries_after_new_notices_and_checks_the_directory_once_per_sweep() {
    use crate::{
        handlers::nyxbot::guest_model_notices::sweep, models::guild_share, services::guild,
    };
    use std::sync::atomic::Ordering::SeqCst;
    let check = async {
        let (state, org, remote, server) = guild::worker::tests::organization::fixture().await;
        let db = &state.db;
        for _ in 0..25 {
            sync::tests::reviewer(db, &remote, &org, "admin").await;
        }
        let person = sync::tests::reviewer(db, &remote, &org, "viewer").await;
        let agent = remote.agent.lock().unwrap().clone();
        let mut share = registration::current(db, &org, &agent, &id("wsp"))
            .await
            .unwrap()
            .unwrap();
        share.workspace_id = format!("wsp_{:026}", 3);
        db.collection::<guild_share::Share>(guild_share::COLLECTION_NAME)
            .replace_one(doc! {"_id":&share.id}, &share)
            .await
            .unwrap();
        remote.workspace_read_status.store(503, SeqCst);
        guild::organization::confirmation(db, &share).await.unwrap();
        let queue = db.collection::<Document>(assistant_service_execution::COLLECTION);
        let waiting = doc! {"pending":true, "reason":"needs_confirmation"};
        Box::pin(sweep(&state)).await.unwrap();
        assert_eq!(remote.failed_workspace_reads.load(SeqCst), 1);
        assert_eq!(
            queue
                .count_documents(doc! {"pending":true,"notice_due_at":{"$gt":DateTime::now()}})
                .await
                .unwrap(),
            25
        );

        // Simulate a slow sweep. Even the last failed confirmation is due again.
        let now = Utc::now();
        let past = DateTime::from_chrono(now - TimeDelta::seconds(1));
        queue.update_many(waiting.clone(),doc!{"$set":{"notice_due_at":past,"created_at":DateTime::from_chrono(now-TimeDelta::minutes(2))}}).await.unwrap();
        queue
            .insert_one(
                doc! {"_id":"ordinary","kind":KIND,"user_id":&person,"reason":"hour",
                "pending":true,"created_at":DateTime::from_chrono(now),
                "expires_at":DateTime::from_chrono(now+TimeDelta::hours(1))},
            )
            .await
            .unwrap();
        Box::pin(sweep(&state)).await.unwrap();
        assert_eq!(remote.failed_workspace_reads.load(SeqCst), 2);
        assert_eq!(queue.count_documents(waiting).await.unwrap(), 25);
        assert_eq!(
            queue
                .count_documents(doc! {"pending":true,"notice_due_at":past})
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            queue
                .count_documents(doc! {"_id":"ordinary","pending":false})
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
                .count_documents(doc! {"user_id":&person,"role":"event"})
                .await
                .unwrap(),
            1
        );
        server.abort();
        db.drop().await.unwrap();
    };
    registration::TEST_READY.scope((), Box::pin(check)).await;
}
