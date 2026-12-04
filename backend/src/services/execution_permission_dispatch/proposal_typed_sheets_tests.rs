//! Real typed MCP, provider-origin routing and owner-channel continuations.
use super::*;
use crate::services::destination_routing::tests::{Echo, connect};
use crate::services::{destination_routing, google_workspace::GoogleProduct, proxy_service};

pub(super) async fn model_tool_call(
    router: Router,
    raw: &str,
    method: &str,
    typed: Option<&str>,
    client: Option<Arc<dyn Fn() -> reqwest::ClientBuilder + Send + Sync>>,
) -> (StatusCode, String) {
    let Some(slug) = typed else {
        return call(router, raw, method).await;
    };
    let mut arguments = json!({"spreadsheetId":"book","range":"Acceptance!A1:B1"});
    if method == "PUT" {
        arguments["valueInputOption"] = json!("RAW");
        arguments["body"] = json!({"values": values()["values"]});
    }
    let operation = if method == "PUT" {
        "sheets_update_values"
    } else {
        "sheets_get_values"
    };
    let send = async {
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header("x-api-key", raw)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":format!("{slug}__{operation}"),"arguments":arguments}})
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let rpc: Value = serde_json::from_slice(&body).unwrap();
        assert!(rpc.get("error").is_none(), "{rpc}");
        let text = rpc["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned();
        if rpc["result"]["isError"] == true {
            if text.contains("Conflict:") {
                (
                    StatusCode::CONFLICT,
                    json!({"error":"conflict"}).to_string(),
                )
            } else {
                (StatusCode::FORBIDDEN, text)
            }
        } else {
            (StatusCode::OK, text)
        }
    };
    if let Some(client) = client {
        proxy_service::TARGET_HTTP_CLIENT_BUILDER
            .scope(client, send)
            .await
    } else {
        send.await
    }
}

pub(super) async fn configure(f: &mut Fixture, slug: &str, product: GoogleProduct) {
    let mut catalog = f
        .state
        .db
        .collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .find_one(doc! {"_id":&f.catalog})
        .await
        .unwrap()
        .unwrap();
    catalog.slug = slug.into();
    catalog.base_url = if product == GoogleProduct::Workspace {
        "https://www.googleapis.com"
    } else {
        "https://sheets.googleapis.com"
    }
    .into();
    catalog.auth_method = "bearer".into();
    catalog.requires_user_credential = true;
    catalog.proxy_operation_policy = Some(product.operation_policy().unwrap());
    if product == GoogleProduct::Workspace {
        catalog.destination_targets = destination_routing::workspace_targets();
    }
    f.state
        .db
        .collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .replace_one(doc! {"_id":&f.catalog}, &catalog)
        .await
        .unwrap();
    crate::services::catalog_spec_sync::sync_seeded_service_endpoints(&f.state.db)
        .await
        .unwrap();
    f.connection = connect(&f.state.db, &f.owner, slug).await.id;
}

#[tokio::test]
async fn typed_workspace_replay_refuses_changed_or_missing_selected_destination() {
    for change in ["origin", "missing"] {
        let (mut f, row, _) =
            channel_turn_transport("typed_sheets_destination_drift", "direct").await;
        configure(&mut f, "api-google-workspace", GoogleProduct::Workspace).await;
        let echo = Echo::start().await;
        let first = model_tool_call(
            f.router(),
            &f.raw,
            "PUT",
            Some("api-google-workspace"),
            Some(echo.client_builder.clone()),
        )
        .await;
        assert_eq!(first.0, StatusCode::FORBIDDEN, "{}", first.1);
        let request = channel_proposal(&f).await;
        proposals::decide(
            &f.state,
            &f.owner,
            &request.id,
            &decision(&request, "persistent"),
        )
        .await
        .unwrap();
        finish(&f, &row, "Review in NyxID").await;
        let update = if change == "origin" {
            doc! {"$set": {"destination_targets.sheets": "https://docs.googleapis.com"}}
        } else {
            doc! {"$unset": {"destination_targets.sheets": ""}}
        };
        f.state
            .db
            .collection::<Document>("downstream_services")
            .update_one(doc! {"_id": &f.catalog}, update)
            .await
            .unwrap();
        let resumed = event_turn(&f, &row).await;
        proxy_service::TARGET_HTTP_CLIENT_BUILDER
            .scope(echo.client_builder.clone(), async {
                let text = resume(&f, &resumed).await;
                assert!(!text.contains("HTTP 200"), "{text}");
            })
            .await;
        assert!(echo.calls.lock().unwrap().is_empty(), "{change}");
        let saved = f
            .state
            .db
            .collection::<ApprovalRequest>("approval_requests")
            .find_one(doc! {"_id": &request.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            proposals::proposal(&saved).unwrap().state,
            "not_sent",
            "{change}"
        );
        f.cleanup().await;
    }
}

#[tokio::test]
async fn owner_channel_typed_sheets_workspace_and_standalone_retain_exact_encoded_effect_and_repeat()
 {
    for (slug, product) in [
        ("api-google-workspace", GoogleProduct::Workspace),
        ("api-google-sheets", GoogleProduct::Sheets),
    ] {
        let (mut f, row, _) = channel_turn_transport("typed_sheets_owner_channel", "direct").await;
        finish(&f, &row, "Ready for the original channel request").await;
        configure(&mut f, slug, product).await;
        let cells = Arc::new(Mutex::new(
            json!({"range":"Acceptance!A1:B1","values":[["before","manual"]]}),
        ));
        let echo = Echo::start_with_shared_sheets_values(cells.clone()).await;
        let relay = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(
                    json!({"ok":true,"result":{"message_id":501,"chat":{"id":200}}}),
                ),
            )
            .mount(&relay)
            .await;
        let source = row
            .active_turn
            .as_ref()
            .unwrap()
            .execution_task
            .as_ref()
            .unwrap()
            .channel_source
            .as_ref()
            .unwrap();
        let channel = f
            .state
            .db
            .collection::<Document>("nyxbot_channels")
            .find_one(doc! {"_id":&source.channel_id})
            .await
            .unwrap()
            .unwrap();
        let bot = channel.get_str("channel_bot_id").unwrap().to_owned();
        crate::handlers::channel_relay::TEST_REPLY_ADAPTERS.lock().unwrap().insert(bot.clone(),Arc::new(crate::services::channel_adapters::telegram::TelegramAdapter::media_test_adapter(&relay.uri())));
        proxy_service::TARGET_HTTP_CLIENT_BUILDER.scope(echo.client_builder.clone(),async {
            let model=controlled_model_tools(&f,true,false,None,Some(slug.into())).await;
            let original_task=normal_channel_request(&f,&row,601).await;
            let write=pending(&f,None).await;
            let p=proposals::proposal(&write).unwrap();
            assert_eq!(p.review.operation,"PUT /v4/spreadsheets/book/values/Acceptance%21A1%3AB1");
            assert_eq!(count(&f,"approval_requests").await,1,"one exact write review");
            assert!(echo.calls.lock().unwrap().is_empty());
            let retained=proposals::record::Field::Payload.open(&f.state.encryption_keys,&write).await.unwrap().unwrap();
            let retained:crate::models::execution_proposal::PreparedEffect=serde_json::from_slice(&retained).unwrap();
            let destination=retained.destination.unwrap();
            assert_eq!(destination.target_id.as_deref(),if product==GoogleProduct::Workspace {Some("sheets")}else{None});
            assert_eq!(destination.origin,"https://sheets.googleapis.com");
            if product==GoogleProduct::Workspace {assert!(p.review.connection.contains("destination sheets (https://sheets.googleapis.com)"));}
            approve(&f,&write,"persistent").await;
            let read=pending(&f,Some(&write.id)).await;
            assert_eq!(echo.calls.lock().unwrap().len(),1);
            assert_eq!(echo.calls.lock().unwrap()[0]["request"],"PUT /v4/spreadsheets/book/values/Acceptance%21A1%3AB1?valueInputOption=RAW HTTP/1.1");
            approve(&f,&read,"persistent").await;
            final_reply(&f,&row,3,&model).await;
            tokio::time::timeout(std::time::Duration::from_secs(30),async {
                loop {if relay.received_requests().await.unwrap().iter().any(|r|r.body_json::<Value>().ok().is_some_and(|v|v["text"]==ANSWER)){break;} tokio::task::yield_now().await;}
            }).await.unwrap();
            proposals::sweep(&f.state).await.unwrap();
            assert_eq!(echo.calls.lock().unwrap().len(),2,"recovery never repeats the write");
            *cells.lock().unwrap()=json!({"range":"Acceptance!A1:B1","values":[["edited","manually"]]});
            let repeat=normal_channel_request(&f,&row,602).await;
            assert_ne!(original_task.task,repeat.task);
            final_reply(&f,&row,4,&model).await;
            assert_eq!(count(&f,"approval_requests").await,2,"covered repeat creates zero reviews");
            assert_eq!(count(&f,"assistant_acknowledgements").await,0);
            assert_eq!(count(&f,"assistant_agent_consents").await,0);
            assert_eq!(*cells.lock().unwrap(),values());
            {let calls=echo.calls.lock().unwrap();assert_eq!(calls.len(),4);assert_eq!(calls.iter().filter(|c|c["request"].as_str().unwrap().starts_with("PUT ")).count(),2);assert!(calls.iter().all(|c|c["host"]=="sheets.googleapis.com"));}
            let replies:Vec<_>=relay.received_requests().await.unwrap().into_iter().filter_map(|r|r.body_json::<Value>().ok()).filter(|v|v["text"]==ANSWER).collect();
            assert_eq!(replies.len(),2);
            for(reply,id)in replies.iter().zip([601,602]) {assert_eq!(reply["chat_id"],"200");assert_eq!(reply["message_thread_id"],77);assert_eq!(reply["reply_to_message_id"],id);}
            drop(model);
        }).await;
        crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
            .lock()
            .unwrap()
            .remove(&bot);
        f.cleanup().await;
    }
}

#[tokio::test]
async fn retained_stop_never_cleans_a_successor_after_either_target_update_outcome() {
    for scoped in [false, true] {
        for boundary in ["before_stop_target_update", "before_retained_stop_cleanup"] {
            let (f, mut row) = assistant("retained_stop_successor_isolation").await;
            row.automation_v2 = scoped;
            row.active_turn
                .as_mut()
                .unwrap()
                .execution_permission_resume = true;
            f.state
                .db
                .collection::<AssistantConversation>("assistant_conversations")
                .replace_one(doc! {"_id":&row.id}, &row)
                .await
                .unwrap();
            let mut successor = row.clone();
            let turn = successor.active_turn.as_mut().unwrap();
            turn.turn_id = Uuid::new_v4().to_string();
            turn.execution_permission_resume = false;
            turn.execution_task = None;
            let next_turn = turn.turn_id.clone();
            let successor_raw = bson::to_document(&successor).unwrap();
            let watch = doc! {"_id":"successor-watch","user_id":&f.owner,"conversation_id":&row.id,"turn_id":&next_turn,"state":"waiting","private":"unchanged"};
            let job = doc! {"_id":"successor-job","user_id":&f.owner,"conversation_id":&row.id,"issuing_turn_id":&next_turn,"state":"running","private":"unchanged"};
            f.state
                .db
                .collection::<Document>("assistant_async_operations")
                .insert_one(&watch)
                .await
                .unwrap();
            f.state
                .db
                .collection::<Document>("machine_jobs")
                .insert_one(&job)
                .await
                .unwrap();
            let expected = successor_raw.clone();
            let target = row.id.clone();
            let once = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let observed = once.clone();
            let hook: proposals::ResumeBoundaryHook = Arc::new(move |db, _, at| {
                let successor = successor_raw.clone();
                let id = target.clone();
                let once = once.clone();
                Box::pin(async move {
                    if at == boundary {
                        assert!(!once.swap(true, std::sync::atomic::Ordering::SeqCst));
                        db.collection::<Document>("assistant_conversations")
                            .replace_one(doc! {"_id":id}, successor)
                            .await
                            .unwrap();
                    }
                })
            });
            let result = proposals::RESUME_BOUNDARY
                .scope(
                    hook,
                    crate::handlers::assistant_nyxagent::stop(
                        axum::extract::State(f.state.clone()),
                        test_utils::test_auth_user(&f.owner),
                        axum::extract::Path(row.id.clone()),
                    ),
                )
                .await
                .unwrap();
            assert_eq!(result, StatusCode::NO_CONTENT);
            assert!(observed.load(std::sync::atomic::Ordering::SeqCst));
            assert_eq!(
                f.state
                    .db
                    .collection::<Document>("assistant_conversations")
                    .find_one(doc! {"_id":&row.id})
                    .await
                    .unwrap()
                    .unwrap(),
                expected
            );
            assert_eq!(
                f.state
                    .db
                    .collection::<Document>("assistant_async_operations")
                    .find_one(doc! {"_id":"successor-watch"})
                    .await
                    .unwrap()
                    .unwrap(),
                watch
            );
            assert_eq!(
                f.state
                    .db
                    .collection::<Document>("machine_jobs")
                    .find_one(doc! {"_id":"successor-job"})
                    .await
                    .unwrap()
                    .unwrap(),
                job
            );
            assert!(f.server.received_requests().await.unwrap().is_empty());
            assert_eq!(count(&f, "execution_permission_deliveries").await, 0);
            f.cleanup().await;
        }
    }
}

#[tokio::test]
async fn retained_worker_fence_rejects_malformed_parents_and_keeps_absent_null_compatibility() {
    let (f, mut row) = assistant("retained_worker_fence_shapes").await;
    let turn = row.active_turn.as_mut().unwrap();
    turn.execution_permission_resume = true;
    turn.execution_attempt = None;
    turn.worker_instance = None;
    let base = bson::to_document(&row).unwrap();
    let collection = f.state.db.collection::<Document>("assistant_conversations");
    for malformed in [
        bson::Bson::String("scalar".into()),
        bson::Bson::Array(vec![]),
        bson::Bson::Document(doc! {"id":null}),
    ] {
        let mut raw = base.clone();
        raw.get_document_mut("active_turn")
            .unwrap()
            .insert("worker_instance", malformed);
        collection
            .replace_one(doc! {"_id":&row.id}, &raw)
            .await
            .unwrap();
        assert!(
            !engine::heartbeat(&f.state.db, &engine::WorkerFence::capture(&row).unwrap())
                .await
                .unwrap()
        );
        let context = (&f.state.db, &row);
        assert!(
            crate::services::transaction_service::run_db_only(
                &f.state.db,
                &context,
                |session, (db, row)| { Box::pin(proposals::fence_checkpoint(db, session, row)) },
            )
            .await
            .is_err(),
            "checkpoint must retain worker shape predicate"
        );
        assert!(
            crate::services::transaction_service::run_db_only(
                &f.state.db,
                &context,
                |session, (db, row)| {
                    Box::pin(proposals::fence_retained_settlement(db, session, row))
                },
            )
            .await
            .is_err(),
            "settlement must retain worker shape predicate"
        );
        assert_eq!(
            collection
                .find_one(doc! {"_id":&row.id})
                .await
                .unwrap()
                .unwrap(),
            raw
        );
    }
    for present in [false, true] {
        let mut raw = base.clone();
        let active = raw.get_document_mut("active_turn").unwrap();
        if present {
            active.insert("worker_instance", bson::Bson::Null);
        } else {
            active.remove("worker_instance");
        }
        collection
            .replace_one(doc! {"_id":&row.id}, raw)
            .await
            .unwrap();
        assert!(
            engine::heartbeat(&f.state.db, &engine::WorkerFence::capture(&row).unwrap())
                .await
                .unwrap()
        );
        let filter = engine::WorkerFence::matching(&row, doc! {"$expr":{"$eq":[1,2]}}).unwrap();
        assert!(
            collection.find_one(filter).await.unwrap().is_none(),
            "caller expression must also hold"
        );
    }
    f.cleanup().await;
}

#[path = "proposal_path_review_tests.rs"]
mod path_review;
