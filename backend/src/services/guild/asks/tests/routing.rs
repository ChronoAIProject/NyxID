use super::*;

fn step(c: &Case, number: u64) {
    let path = format!("/v1/workspaces/{}", id("wsp"));
    let mut data = c.stub.ask_data.lock().unwrap();
    let mut w = data[&format!("{path}/work-items/{}", id("wrk"))].clone();
    w["id"] = c.event["work_item_id"].clone();
    w["step"] = json!({"run_item_id":id("wrk"),"number":number,"kind":"review","name":"Check"});
    data.insert(
        format!("{path}/work-items/{}", w["id"].as_str().unwrap()),
        w,
    );
    data.get_mut(&format!("{path}/departments")).unwrap()["items"][0]["members"] =
        json!([party(), {"type":"agent","id":other()}]);
}

#[tokio::test]
async fn concurrent_reviews_choose_different_workers_without_a_pass() {
    scenario_for(OwnerKind::Organization, async |mut c| {
        c.routing(2, false);
        c.stub.independent_reviews.store(true, SeqCst);
        // The directory lists Worker 2 before the lead within the department.
        answer(json!({"kind":"routing","index":1}));
        for n in 1..=2 {
            c.event["id"] = json!(format!("ask_{n:026}"));
            c.event["work_item_id"] = json!(format!("wrk_{:026}", n + 1));
            c.ask(json!({"kind":"routing"}));
            step(&c, n);
            c.push(n).await;
        }
        // Both model calls see the same available lead before either publishes.
        let hold = Arc::new((Notify::new(), Notify::new()));
        let first = HOLD.scope(hold.clone(), Box::pin(c.run()));
        let second = async {
            hold.0.notified().await;
            c.run().await;
            hold.1.notify_one();
        };
        tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(first, Box::pin(second))
        })
        .await
        .unwrap();
        assert_eq!(sent(&c).len(), 2);
        c.run().await;
        let writes = sent(&c);
        assert_eq!(writes.len(), 3);
        assert_eq!(writes[0]["answer"]["assignee"], party());
        assert_eq!(writes[1]["answer"]["assignee"], party());
        assert_eq!(writes[2]["answer"]["assignee"]["id"], other());
        assert_ne!(writes[1]["key"], writes[2]["key"]);
        assert!(writes.iter().all(|w| w.get("reason").is_none()));
        assert_eq!(generated().len(), 2);
        assert_eq!(c.stub.start_queries.lock().unwrap().len(), 3);
        assert!(c.take().await.is_none());
        c.close().await;
    })
    .await;
}

#[tokio::test]
async fn three_refusals_exclude_prior_choices_and_pass_once() {
    scenario_for(OwnerKind::Organization, async |c| {
        c.routing(3, false);
        c.push(1).await;
        for _ in 0..3 {
            c.stub.ask_status.store(400, SeqCst);
            c.run().await;
        }
        let writes = sent(&c);
        assert_eq!(writes.len(), 4);
        assert_eq!(writes[0]["answer"]["assignee"], party());
        assert_eq!(
            writes[1]["answer"]["assignee"]["id"],
            format!("agt_{:026}", 3)
        );
        assert_eq!(writes[2]["answer"]["assignee"]["id"], other());
        assert_eq!(writes[3]["reason"], "cannot_judge");
        for (i, w) in writes.iter().enumerate() {
            assert_eq!(w["revision"], 1);
            assert!(writes[..i].iter().all(|prev| prev["key"] != w["key"]));
        }
        let calls = generated();
        assert_eq!(calls.len(), 2);
        let options = calls[1]["options"].as_array().unwrap();
        assert_eq!(options.len(), 2);
        assert!(options.iter().all(|option| option["yourself"] == false));
        MODEL.with(|m| {
            assert!(
                m.requests
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|r| r.payer.as_ref() == Some(&c.owner))
            )
        });
        let job = store::jobs(&c.state.db)
            .find_one(doc! {})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.starts.len(), 1);
        assert_eq!(job.turns.len(), 2);
        assert_ne!(job.turns[0], job.turns[1]);
        assert!(c.take().await.is_none());
        c.close().await;
    })
    .await;
}

#[tokio::test]
async fn restart_reloads_roster_and_an_uncertain_send_replays_the_same_choice() {
    scenario(async |c| {
        c.push(1).await;
        c.stub.ask_status.store(400, SeqCst);
        c.run().await;
        let jobs = store::jobs(&c.state.db);
        let job = jobs.find_one(doc! {}).await.unwrap().unwrap();
        assert_eq!(job.phase, "pending");
        assert!(job.sealed.is_none());
        assert_eq!(sent(&c).len(), 1);
        // A different processor recovers from the row alone. The roster now
        // has a new worker and still incorrectly lists the refused lead.
        c.routing(2, false);
        c.stub.stopped.store(true, SeqCst);
        c.run().await;
        assert_eq!(sent(&c).len(), 1);
        c.stub.stopped.store(false, SeqCst);
        notice(&c.state, 2, false).await;
        c.stub.ask_status.store(503, SeqCst);
        c.run().await;
        assert_eq!(sent(&c)[1]["answer"]["assignee"]["id"], other());
        assert_ne!(sent(&c)[0]["key"], sent(&c)[1]["key"]);
        c.routing(3, false);
        c.expire(&job).await;
        c.run().await;
        let writes = sent(&c);
        assert_eq!(writes.len(), 3);
        assert_eq!(writes[1], writes[2]);
        assert!(generated().is_empty());
        assert_eq!(c.stub.start_queries.lock().unwrap().len(), 2);
        c.close().await;
    })
    .await;
}

#[tokio::test]
async fn refused_only_worker_leaves_no_candidate() {
    scenario(async |c| {
        c.push(1).await;
        c.stub.ask_status.store(400, SeqCst);
        c.run().await;
        c.stub.ask_status.store(503, SeqCst);
        c.run().await;
        let job = store::jobs(&c.state.db)
            .find_one(doc! {})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store::open(&c.state, &job).await.unwrap().decision,
            Err(Reason::NoCandidate)
        );
        assert_eq!(sent(&c)[1]["reason"], "cannot_judge");
        assert!(generated().is_empty());
        c.close().await;
    })
    .await;
}

#[tokio::test]
async fn step_offers_the_child_role_holder_and_excludes_unapproved_parent_members() {
    scenario(async |c| {
        c.routing(3, false);
        step(&c, 1);
        let holder = format!("agt_{:026}", 3);
        {
            let mut data = c.stub.ask_data.lock().unwrap();
            let agents = data
                .get_mut(&format!("/v1/workspaces/{}/agents", id("wsp")))
                .unwrap();
            // Only Worker 3, in a child department, holds the role for this step.
            for agent in agents["items"].as_array_mut().unwrap() {
                if agent["id"] == holder {
                    agent["department_ids"] = json!([format!("dep_{:026}", 2)]);
                    agent["department_count"] = json!(1);
                } else {
                    agent["may_start"] =
                        json!({"allowed":false,"obstacles":["not_approved_for_step"]});
                }
            }
        }
        c.push(1).await;
        c.run().await;
        assert_eq!(*c.stub.start_queries.lock().unwrap(), [id("wrk")]);
        let calls = generated();
        let offers = calls[0]["options"].as_array().unwrap();
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0]["agent"], "Worker 3");
        assert_eq!(offers[0]["own_department"], false);
        assert_eq!(sent(&c)[0]["answer"]["assignee"]["id"], holder);
        c.close().await;
    })
    .await;
}

#[tokio::test]
async fn coordinator_offers_departments_only_for_ordinary_work() {
    scenario(async |mut c| {
        for revision in 1..=2 {
            c.event["revision"] = json!(revision);
            c.routing(2, true);
            if revision == 2 {
                step(&c, 1);
            }
            c.push(revision).await;
            c.run().await;
        }
        let calls = generated();
        let ordinary = calls[0]["options"].as_array().unwrap();
        let workers = calls[1]["options"].as_array().unwrap();
        assert_eq!(ordinary.len(), 3);
        assert_eq!(ordinary[2]["department"], "Primary");
        assert_eq!(workers, &ordinary[..2]);
        assert!(workers.iter().all(|option| option["agent"].is_string()));
        c.close().await;
    })
    .await;
}

#[tokio::test]
async fn coordinator_routes_a_returned_step_after_its_department_is_archived() {
    scenario(async |c| {
        c.routing(2, true);
        step(&c, 1);
        {
            let path = format!("/v1/workspaces/{}", id("wsp"));
            let mut data = c.stub.ask_data.lock().unwrap();
            data.get_mut(&format!("{path}/work-items/{}", id("wrk")))
                .unwrap()["department_id"] = json!(id("dep"));
            data.get_mut(&format!("{path}/departments")).unwrap()["items"][0]["state"] =
                json!("archived");
        }
        c.push(1).await;
        c.run().await;
        let calls = generated();
        let offers = calls[0]["options"].as_array().unwrap();
        assert_eq!(offers.len(), 2);
        assert_eq!(offers[0]["agent"], "Worker 2");
        assert_eq!(offers[1]["agent"], "Worker 1");
        assert!(offers.iter().all(|a| a["own_department"] == false));
        assert_eq!(sent(&c)[0]["answer"]["assignee"]["id"], other());
        c.close().await;
    })
    .await;
}

#[tokio::test]
async fn refused_questions_and_reviews_pass_immediately() {
    scenario(async |mut c| {
        c.routing(2, true);
        c.event["kind"] = json!("question");
        c.event["work_item_id"] = Value::Null;
        c.ask(json!({"kind":"question","text":"Which?","choices":[]}));
        c.set("work-items", json!({"items":[]}));
        c.set("asks", json!({"items":[]}));
        answer(json!({"kind":"question","text":"Neither."}));
        for n in 1..=2 {
            if n == 2 {
                c.event["revision"] = json!(2);
                c.event["work_item_id"] = json!(id("wrk"));
                c.review(json!({}));
                answer(json!({"kind":"review","verdict":"approve","feedback":"All checks pass."}));
            }
            c.push(n).await;
            c.stub.ask_status.store(400, SeqCst);
            c.run().await;
            assert!(c.take().await.is_none());
        }
        assert_eq!(generated().len(), 2);
        let writes = sent(&c);
        assert_eq!(writes.len(), 4);
        for pair in writes.as_chunks::<2>().0 {
            assert!(pair[0].get("answer").is_some());
            assert_eq!(pair[1]["reason"], "cannot_judge");
            assert_ne!(pair[0]["key"], pair[1]["key"]);
        }
        c.close().await;
    })
    .await;
}

#[tokio::test]
async fn fresh_choices_share_the_attempt_limit_and_cumulative_usage() {
    scenario(async |c| {
        c.routing(4, false);
        c.push(1).await;
        let jobs = store::jobs(&c.state.db);
        for _ in 0..2 {
            c.stub.ask_status.store(400, SeqCst);
            c.run().await;
            let job = jobs.find_one(doc!{}).await.unwrap().unwrap();
            let turn = job.turns.last().unwrap();
            c.state.db.collection::<Document>(crate::models::usage_meter::COLLECTION_NAME)
                .insert_one(doc!{"_id":turn,"transaction_id":turn,"billing_request_id":turn,
                    "actor_user_id":&c.owner,"billing_owner_id":&c.owner,
                    "layer":"platform","credential_class":"user_owned","metric":"tokens","lago_metric_code":"tokens",
                    "status":"finalized","forwarded":true,"released":true,"attempt":1,"lago_acked":false,
                    "created_at":DateTime::now(),"updated_at":DateTime::now(),
                    "token_breakdown":{"prompt_tokens":3_i64,"completion_tokens":1_i64}})
                .await.unwrap();
        }
        c.run().await;
        assert_eq!(generated().len(), 2);
        let writes = sent(&c);
        assert_eq!(writes.len(), 3);
        assert_eq!(writes[1]["usage"]["input_tokens"], 3);
        assert_eq!(writes[2]["usage"]["input_tokens"], 6);
        assert_eq!(writes[2]["reason"], "cannot_judge");
        c.close().await;
    }).await;
}

#[tokio::test]
async fn direct_refusal_cannot_extend_the_deadline() {
    scenario(async |c| {
        c.push(1).await;
        c.stub.ask_status.store(400, SeqCst);
        c.run().await;
        let jobs = store::jobs(&c.state.db);
        let job = jobs.find_one(doc! {}).await.unwrap().unwrap();
        assert!(job.deadline.is_some());
        jobs.update_one(
            doc! {"_id":job.id},
            doc! {"$set":{"deadline":DateTime::from_millis(1)}},
        )
        .await
        .unwrap();
        c.routing(2, false);
        c.run().await;
        assert_eq!(sent(&c)[1]["reason"], "took_too_long");
        assert!(generated().is_empty());
        c.close().await;
    })
    .await;
}

#[tokio::test]
async fn older_workers_never_receive_a_requeued_choice() {
    use crate::services::{
        guild::ROUTING_RETRY_READINESS, security_readiness_service as readiness,
    };
    let (state, owner, stub, server) = registration::TEST_READY
        .scope((), sync::tests::fixture())
        .await;
    let c = Case {
        state,
        owner,
        stub,
        server,
        event: json!({"id":id("ask"),"revision":1,"kind":"routing","from":{"type":"system"},
            "to":party(),"state":"open","work_item_id":id("wrk")}),
    };
    let db = &c.state.db;
    readiness::ready_test_replica(db).await;
    assert!(
        registration::capability_ready(db, ROUTING_RETRY_READINESS)
            .await
            .unwrap()
    );
    let older = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &older, ROUTING_RETRY_READINESS).await;
    c.routing(1, false);
    c.stub.ask_status.store(400, SeqCst);
    c.push(1).await;
    c.run().await;
    assert_eq!(sent(&c)[1]["reason"], "cannot_judge");
    assert!(c.take().await.is_none());
    readiness::stop_test_replica(db).await;
    c.close().await;
}
