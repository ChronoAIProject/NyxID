mod continuation;
use super::super::parents::{Step, Wait};
use super::*;
use crate::{
    handlers::{assistant_team::execute_tool, mcp_transport::async_operations},
    models::async_service_operation::COLLECTION_NAME as WATCHES,
    services::{
        assistant_service_execution as service, async_service_operation as watches,
        mcp_service as mcp,
    },
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const BLOCK: &str = r#"{"nyxid_work":"blocked","reason":"My job is still running."}"#;

#[derive(PartialEq, Eq, Clone, Copy)]
enum Case {
    Answer,
    Guidance,
    Restart,
    Failed,
    Expired,
    Canceled,
    Finished,
    Withdrawn,
}

async fn submit(state: &AppState, thread: &AssistantConversation, operation: &str) -> String {
    let db = &state.db;
    let owner = &thread.user_id;
    let catalog = mcp::load_operation_catalog(
        db,
        &state.node_ws_manager,
        owner,
        mcp::NodeScope::Allowed(&[]),
        mcp::ServiceScope::Allowed(&["first".to_string()]),
    )
    .await
    .unwrap();
    let connection = catalog
        .services
        .iter()
        .find(|s| s.service_id == "first")
        .unwrap();
    let endpoint = connection
        .endpoints
        .iter()
        .find(|e| e.name == "submit_job")
        .unwrap();
    let chat = acks::chat_for_conversation(db, thread)
        .await
        .unwrap()
        .unwrap();
    let binding = service::connection_binding(db, "first", &chat.api_key_id)
        .await
        .unwrap();
    let contract = service::async_contract_binding(connection, endpoint).unwrap();
    let watch = watches::reserve(db, &chat, connection, endpoint)
        .await
        .unwrap();
    assert_eq!(watch.workspace_run_id, thread.guild_run_id);
    db.collection::<Document>(WATCHES).update_one(doc!{"_id":&watch.id},
        doc!{"$set":{"operation_id":operation,"state":"waiting","execution_binding":binding,"contract_binding":contract}}).await.unwrap();
    watch.id
}

async fn service_fixture(db: &Database, owner: &str, case: Case) -> MockServer {
    let mock = MockServer::start().await;
    let status = if case == Case::Failed {
        "failed"
    } else {
        "done"
    };
    Mock::given(method("GET"))
        .and(path("/jobs/candidate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status":status})))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/jobs/candidate/result"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"artifact":"candidate-42"})))
        .mount(&mock)
        .await;
    execution::install_service(db, owner, &mock.uri()).await;
    db.collection("user_services")
        .insert_one(crate::test_utils::test_user_service(
            "first",
            owner,
            "service",
            "endpoint",
            Some("catalog"),
            None,
        ))
        .await
        .unwrap();
    for (name, verb, route) in [
        ("submit_job", "POST", "/jobs"),
        ("job_status", "GET", "/jobs/{id}"),
        ("job_result", "GET", "/jobs/{id}/result"),
    ] {
        let mut e = crate::test_utils::test_service_endpoint("catalog", name, verb, route);
        if name == "submit_job" {
            e.async_operation = Some(
                serde_json::from_value(
                    json!({"status_operation":"job_status","result_operation":"job_result",
                "id_field":"/id","id_parameter":"id","status_field":"/status",
                "success_states":["done"],"failure_states":["failed"]}),
                )
                .unwrap(),
            );
        } else {
            e.parameters =
                Some(json!([{"name":"id","in":"path","required":true,"schema":{"type":"string"}}]));
        }
        db.collection("service_endpoints")
            .insert_one(e)
            .await
            .unwrap();
    }
    mock
}

async fn question(state: &AppState, thread: &AssistantConversation) {
    let chat = acks::chat_for_conversation(&state.db, thread)
        .await
        .unwrap()
        .unwrap();
    let (list, error) = Box::pin(execute_tool(
        state,
        &chat,
        "nyxid__guild_list_workspaces",
        &json!({}),
    ))
    .await;
    assert!(!error);
    let args = json!({"workspace":list["workspaces"][0]["workspace"],"agent_id":format!("agt_{:026}",2),"text":"Which draft?","wait":true});
    let (reply, error) =
        Box::pin(execute_tool(state, &chat, "nyxid__guild_ask_agent", &args)).await;
    assert!(!error && reply["asked"] == true);
}

async fn answer(state: &AppState, stub: &Remote, row: &Run, driver: &Driver) {
    let db = &state.db;
    let step = async || {
        let link = requester::acquire(db, &row.runtime_id)
            .await
            .unwrap()
            .unwrap();
        Box::pin(requester::drive(state, db, link, driver)).await;
    };
    step().await;
    let path = format!("/v1/workspaces/{}/asks/{}", id("wsp"), id("ask"));
    let mut snapshot = stub.ask_data.lock().unwrap()[&path].clone();
    snapshot["revision"] = json!(2);
    snapshot["state"] = json!("answered");
    snapshot["answered_by"] = snapshot["to"].clone();
    snapshot["answer"] = json!({"kind":"question","text":"The second draft."});
    stub.ask_data.lock().unwrap().insert(path, snapshot.clone());
    push(state,4,"ask.answered",json!({"id":id("ask"),"work_item_id":id("wrk"),"revision":2,"state":"answered",
        "kind":"question","from":party(),"to":snapshot["to"],"answered_by":snapshot["answered_by"]})).await;
    step().await;
}

async fn park(state: &AppState, row: &Run, session: &remote::Session, driver: &Driver) -> Wait {
    let db = &state.db;
    let (_tx, current) = tokio::sync::watch::channel(session.clone());
    let mut wake = state.guild.as_ref().unwrap().wake.subscribe();
    let draft = store::owned(db, row).await.unwrap();
    assert!(draft.has_children && draft.phase == "settled");
    assert_eq!(draft.parked.as_deref(), Some(draft.id.as_str()));
    assert!(draft.deadline.unwrap().to_chrono() > Utc::now() + chrono::Duration::hours(23));
    let mut waiting = Box::pin(execute(state, db, draft, driver, &mut wake, current))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        waiting.check(state, db).await.unwrap(),
        Step::Sleep
    ));
    waiting
}

async fn views(state: &AppState, row: &Run, open: bool) {
    use guild::capacity::{Surface, annotate};
    let team = json!({"agents":[{"id":&row.remote_id,"active_runs":0,"work":[{"id":&row.item}]}]});
    let mut item = work();
    if row.phase == "waiting" {
        item["status"] = json!("waiting");
    }
    if open {
        for assigned in [json!("a person"), json!({"agent":format!("agt_{:026}",2)})] {
            let mut facts =
                json!({"items":[{"id":row.item,"status":item["status"],"assigned_to":assigned}]});
            annotate(
                state,
                &row.workspace_id,
                Some(&row.user_id),
                Surface::Facts,
                &mut facts,
            )
            .await
            .unwrap();
            assert!(facts["items"][0].get("local_working").is_none(), "{facts}");
            assert!(facts["items"][0].get("service_wait").is_none());
        }
    }
    for (surface, page) in [
        (Surface::Team, team),
        (Surface::Item, item.clone()),
        (Surface::Items, json!({"items":[item]})),
    ] {
        for viewer in [Some(row.user_id.as_str()), Some("other")] {
            let mut result = page.clone();
            annotate(state, &row.workspace_id, viewer, surface, &mut result)
                .await
                .unwrap();
            let data = match surface {
                Surface::Team => &result["agents"][0],
                Surface::Item => &result,
                _ => &result["items"][0],
            };
            assert_eq!(data["local_working"] == true, open);
            if open && viewer == Some(row.user_id.as_str()) {
                assert_eq!(data["service_wait"]["item"], row.item);
                assert!(data["service_wait"]["service"].is_string());
                assert!(data["service_wait"]["since"].is_string());
                assert!(!result.to_string().contains("candidate"));
            } else {
                assert!(data.get("service_wait").is_none());
            }
        }
    }
}

async fn scenario(case: Case) {
    let (state, owner, stub, server) = guild::sync::tests::fixture().await;
    let db = &state.db;
    crate::services::security_readiness_service::ready_test_replica(db).await;
    let mock = Box::pin(service_fixture(db, &owner, case)).await;
    let agent = stub.agent.lock().unwrap().clone();
    db.collection::<Document>("assistant_agents").update_one(doc!{"_id":&agent},
        doc!{"$set":{"kind":"specialist","name":"atlas","access_mode_override":"autopilot","grants.service_ids":["first"]}}).await.unwrap();
    let (held, session) = ready(&state).await;
    let driver = Driver::default();
    let (mut row, thread) = start(&state, &driver, &held, &session).await;
    response(db, &thread).await;
    let watch = Box::pin(submit(&state, &thread, "candidate")).await;
    let ops = db.collection::<Document>(WATCHES);
    if case == Case::Answer {
        Box::pin(question(&state, &thread)).await;
    }
    if case == Case::Finished {
        Box::pin(finish_values(
            &state,
            &row,
            &thread,
            "Already solved".into(),
        ))
        .await;
        assert_eq!(
            stub.finishes.lock().unwrap()[0].1["result"]["summary"],
            "Already solved"
        );
    } else {
        modes::finish_model(
            db,
            &thread,
            match case {
                Case::Answer => "Draft",
                Case::Expired => "",
                _ => BLOCK,
            },
        )
        .await;
        let mut waiting = Box::pin(park(&state, &row, &session, &driver)).await;
        assert!(stub.finishes.lock().unwrap().is_empty());
        Box::pin(views(&state, &row, true)).await;
        let key =
            crate::services::key_service::get_api_key(db, &owner, &thread.credential_api_key_id)
                .await
                .unwrap();
        assert!(
            Box::pin(crate::mw::auth::api_key_auth_user(
                db, &key, None, None, None
            ))
            .await
            .is_err()
        );
        if case == Case::Guidance {
            ops.update_one(doc! {"_id":&watch}, doc! {"$currentDate":{"poll_at":true}})
                .await
                .unwrap();
            let leased = watches::claim(db).await.unwrap().unwrap();
            let checked = Box::pin(acks::workspace_watch_chat(db, &key, &leased))
                .await
                .unwrap();
            assert!(!checked.turn_live && checked.turn_id.is_none());
            let mut foreign = leased.clone();
            foreign.api_key_id = Uuid::new_v4().to_string();
            assert!(
                Box::pin(acks::workspace_watch_chat(db, &key, &foreign))
                    .await
                    .is_err()
            );
            foreign = leased.clone();
            foreign.workspace_run_id = Some(Uuid::new_v4().to_string());
            assert!(
                Box::pin(acks::workspace_watch_chat(db, &key, &foreign))
                    .await
                    .is_err()
            );
            watches::defer(db, &leased).await.unwrap();
            assert!(
                Box::pin(acks::workspace_watch_chat(db, &key, &leased))
                    .await
                    .is_err()
            );
        }
        if case == Case::Restart {
            jobs(db)
                .update_one(
                    store::local(&row),
                    doc! {"$currentDate":{"lease_until":true,"synthesis_due_at":true}},
                )
                .await
                .unwrap();
            let next = store::take(db, &row.runtime_id, true)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(next.epoch, row.epoch + 1);
            assert!(matches!(
                waiting.check(&state, db).await.unwrap(),
                Step::Done
            ));
            waiting = Wait::new(&next, None);
            assert!(matches!(
                waiting.check(&state, db).await.unwrap(),
                Step::Sleep
            ));
            row = next;
        }
        if matches!(case, Case::Answer | Case::Guidance | Case::Restart) {
            if case == Case::Answer {
                Box::pin(answer(&state, &stub, &row, &driver)).await;
            } else {
                guidance(&state).await;
            }
            let Step::Start(current) = waiting.check(&state, db).await.unwrap() else {
                panic!("lost wake")
            };
            let correction = input::correction(db, &current, &session, &mut vec![])
                .await
                .unwrap();
            assert!(
                Box::pin(requester::resume(&state, db, &current, &driver, correction))
                    .await
                    .unwrap()
            );
            let briefing = driver.reports.lock().unwrap().last().unwrap().clone();
            assert!(briefing.contains("candidate") && briefing.contains("Do not submit"));
            assert!(briefing.contains(if case == Case::Answer {
                "The second draft."
            } else {
                "Additional data"
            }));
            let round = engine::get(db, &owner, &thread.id).await.unwrap();
            response(db, &round).await;
            modes::finish_model(db, &round, BLOCK).await;
            waiting = Box::pin(park(&state, &row, &session, &driver)).await;
            assert!(stub.finishes.lock().unwrap().is_empty());
            assert_eq!(driver.starts.load(SeqCst), 2);
        }
        if case == Case::Canceled {
            let mut revoked = run(&row.runtime_id);
            revoked["state"] = json!("revoked");
            let mut item = work();
            item["status"] = json!("canceled");
            push(
                &state,
                7,
                "work_item.moved",
                json!({"work_item":item,"run":revoked,"from":"working","cause":"cancel"}),
            )
            .await;
            assert!(matches!(
                waiting.check(&state, db).await.unwrap(),
                Step::Done
            ));
            assert!(stub.finishes.lock().unwrap().is_empty());
        } else {
            if case == Case::Expired {
                ops.update_one(doc! {"_id":&watch}, doc! {"$currentDate":{"deadline":true}})
                    .await
                    .unwrap();
            } else {
                if case == Case::Withdrawn {
                    db.collection::<Document>("assistant_agents")
                        .update_one(doc! {"_id":&agent}, doc! {"$set":{"grants.service_ids":[]}})
                        .await
                        .unwrap();
                }
                ops.update_one(doc! {"_id":&watch}, doc! {"$currentDate":{"poll_at":true}})
                    .await
                    .unwrap();
                Box::pin(async_operations::sweep(&state)).await.unwrap();
            }
            let Step::Start(current) = waiting.check(&state, db).await.unwrap() else {
                panic!("lost service outcome")
            };
            assert!(
                Box::pin(requester::resume(&state, db, &current, &driver, None))
                    .await
                    .unwrap()
            );
            let active = engine::get(db, &owner, &thread.id).await.unwrap();
            let context = watches::input_context(&state, &active).await.unwrap();
            let expected = match case {
                Case::Expired => "timeout",
                Case::Failed => "operation_failed",
                Case::Withdrawn => "authority_lost",
                _ => "candidate-42",
            };
            assert!(context.contains(expected), "missing {expected}");
            assert!(active.pending_events.is_empty());
            response(db, &active).await;
            Box::pin(finish_values(&state, &row, &active, expected.into())).await;
            let result = ops
                .find_one(doc! {"_id":&watch,"state":"delivered","result_encrypted":null})
                .await
                .unwrap();
            assert!(result.is_some());
            assert_eq!(stub.finishes.lock().unwrap().len(), 1);
            assert_eq!(
                stub.finishes.lock().unwrap()[0].1["result"]["summary"],
                expected
            );
        }
    }
    if matches!(case, Case::Canceled | Case::Finished) {
        assert_eq!(
            ops.count_documents(doc! {"_id":&watch,"state":"cancelled"})
                .await
                .unwrap(),
            1
        );
        assert!(mock.received_requests().await.unwrap().is_empty());
    }
    Box::pin(views(&state, &row, false)).await;
    assert_eq!(stub.claims.lock().unwrap().len(), 1);
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_goal_waiting_for_its_job_lets_another_goal_return() {
    guild::registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, owner, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let _mock = Box::pin(service_fixture(db, &owner, Case::Answer)).await;
                let agent = stub.agent.lock().unwrap().clone();
                db.collection::<Document>("assistant_agents")
                    .update_one(
                        doc! {"_id":&agent},
                        doc! {"$set":{"kind":"specialist","name":"atlas",
                        "access_mode_override":"autopilot","grants.service_ids":["first"]}},
                    )
                    .await
                    .unwrap();
                let driver = Driver::default();
                let (first, _, mut returning) = parents::park(&state, &driver).await;
                let step = async || {
                    let child = requester::acquire(db, &first.runtime_id)
                        .await
                        .unwrap()
                        .unwrap();
                    Box::pin(requester::drive(&state, db, child, &driver)).await;
                };
                step().await;
                let (held, session) =
                    parents::claim_goal(&state, &stub, &first.workspace_id, 10).await;
                let (second, thread) = start(&state, &driver, &held, &session).await;
                parents::complete_part(&state, &stub, &first.workspace_id, 12).await;
                step().await;
                assert!(matches!(
                    returning.check(&state, db).await.unwrap(),
                    Step::Sleep
                ));
                response(db, &thread).await;
                Box::pin(submit(&state, &thread, "candidate")).await;
                modes::finish_model(db, &thread, BLOCK).await;
                Box::pin(park(&state, &second, &session, &driver)).await;
                assert!(matches!(
                    returning.check(&state, db).await.unwrap(),
                    Step::Start(_)
                ));
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn answer_returns_to_job_then_uses_result() {
    registration::TEST_READY
        .scope((), Box::pin(scenario(Case::Answer)))
        .await;
}

#[tokio::test]
async fn guidance_returns_to_job_then_uses_result() {
    registration::TEST_READY
        .scope((), Box::pin(scenario(Case::Guidance)))
        .await;
}

#[tokio::test]
async fn restart_recovers_wait_then_uses_result() {
    registration::TEST_READY
        .scope((), Box::pin(scenario(Case::Restart)))
        .await;
}

#[tokio::test]
async fn failed_job_is_input() {
    registration::TEST_READY
        .scope((), Box::pin(scenario(Case::Failed)))
        .await;
}

#[tokio::test]
async fn expired_job_is_input() {
    registration::TEST_READY
        .scope((), Box::pin(scenario(Case::Expired)))
        .await;
}

#[tokio::test]
async fn canceled_item_retires_watch() {
    registration::TEST_READY
        .scope((), Box::pin(scenario(Case::Canceled)))
        .await;
}

#[tokio::test]
async fn final_answer_retires_watch() {
    registration::TEST_READY
        .scope((), Box::pin(scenario(Case::Finished)))
        .await;
}

#[tokio::test]
async fn service_access_loss_is_input() {
    registration::TEST_READY
        .scope((), Box::pin(scenario(Case::Withdrawn)))
        .await;
}
