//! Assigned action-card continuations cross the real approval, runner and team-report boundaries.
use super::*;
use crate::models::assistant_agent::AgentGrants;
use crate::services::{assistant_acknowledgement_service as acks, assistant_team_service as team};

async fn legacy_sheet_write(f: &Fixture, acknowledgement: Option<&str>) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method("PUT")
        .uri(format!(
            "/proxy/s/execution-fixture{RANGE}?valueInputOption=RAW"
        ))
        .header("x-api-key", &f.raw)
        .header("content-type", "application/json");
    if let Some(id) = acknowledgement {
        request = request.header(crate::services::assistant_service_execution::ACK_HEADER, id);
    }
    let response = f
        .router()
        .oneshot(request.body(Body::from(values().to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

async fn idle(f: &Fixture, id: &str) -> AssistantConversation {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let row = engine::get(&f.state.db, &f.owner, id).await.unwrap();
            if row.active_turn.is_none() && row.pending_events.is_empty() {
                return row;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("team turn settles")
}

async fn assigned_journey(typed: bool, superseded: bool) {
    let (mut f, parent) = assistant("assigned_action_sheets_report").await;
    let slug = "api-google-sheets";
    if typed {
        typed_sheets::configure(
            &mut f,
            slug,
            crate::services::google_workspace::GoogleProduct::Sheets,
        )
        .await;
    } else {
        f.enroll(false).await;
    }
    // Independent reads are allowed from the outset. Changing this policy
    // after a proposal is authored correctly invalidates its authority digest.
    // Granular read rules keep an explicit RequireApproval fallback for writes.
    f.state.db.collection::<Document>("service_approval_configs").update_many(
        doc! {}, doc! {"$set":{"default_effect":"require_approval","rules":[{"methods":["GET"],"resource_pattern":"*","effect":"auto_allow"}]}},
    ).await.unwrap();
    let cells = Arc::new(Mutex::new(
        json!({"range":"Acceptance!A1:B1","values":[["before","manual"]]}),
    ));
    let echo = crate::services::destination_routing::tests::Echo::start_with_shared_sheets_values(
        cells.clone(),
    )
    .await;
    let legacy_cells = sheet(&f, 200).await;
    let (_, specialist) = team::create_specialist(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        team::CreateRequest {
            machines: None,
            logins: None,
            name: "accountant".into(),
            description: "Edit and independently read the sheet".into(),
            display_name: None,
            persona: None,
            voice_instructions: None,
            targets: Default::default(),
            account_read: false,
            specialty: None,
            created_by: "user",
        },
    )
    .await
    .unwrap()
    .unwrap();
    team::set_grants(
        &f.state.db,
        &f.owner,
        specialist.agent_id.as_ref().unwrap(),
        team::GrantChange::Add(AgentGrants {
            service_ids: vec![f.connection.clone()],
            platform_service_ids: vec![],
            account_read: false,
        }),
    )
    .await
    .unwrap();
    let request = engine::TurnRequest {
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: vec![],
        agent_id: None,
        conversation_id: Some(specialist.id.clone()),
        text: TASK.into(),
        model: None,
        access_mode: None,
    };
    let mut start = engine::TurnStart::from(&request);
    start.origin = TurnOrigin::Orchestrator;
    start.report_to = Some(parent.id.clone());
    if typed {
        let parent_chat = acks::for_key(&f.state.db, &f.owner, Some(&parent.credential_api_key_id))
            .await
            .unwrap()
            .unwrap();
        start.execution_parent =
            crate::services::execution_permission_dispatch::tasks::parent(&parent_chat);
        assert!(start.execution_parent.is_some());
    }
    let assigned = engine::begin_turn(&f.state.db, &f.owner, start, &f.state.encryption_keys)
        .await
        .unwrap();
    finish(&f, &parent, "I delegated the cell edit").await;
    f.key = assigned.credential_api_key_id.clone();
    f.raw = credentials::load_for_conversation(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        &specialist.id,
    )
    .await
    .unwrap()
    .unwrap()
    .raw_key
    .to_string();
    let chat = acks::for_key(&f.state.db, &f.owner, Some(&f.key))
        .await
        .unwrap()
        .unwrap();
    let need = acks::ConfirmationNeed {
        org_instruction: acks::OrgInstructionRequirement::None,
        class: acks::OwnerActionClass::Change,
        mode: Some(AccessMode::AskEveryTime),
        webhook: false,
        policy: false,
        delegation: false,
    };
    let arguments =
        json!({"spreadsheetId":"book","range":"Acceptance!A1:B1","values":values()["values"]});
    let card = if typed {
        acks::confirm_action(
            &f.state.db,
            &chat,
            "sheets_update_values",
            &arguments,
            &need,
            TASK,
        )
        .await
        .unwrap()
        .unwrap()
    } else {
        let (status, text) = legacy_sheet_write(&f, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{text}");
        let card: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(card["error"], "acknowledgement_required", "{card}");
        assert!(legacy_cells.lock().unwrap().is_none());
        card
    };
    let card_id = card["acknowledgement_id"]
        .as_str()
        .or_else(|| card["id"].as_str())
        .expect("real action card");
    let saved = f
        .state
        .db
        .collection::<crate::models::assistant_acknowledgement::AssistantAcknowledgement>(
            "assistant_acknowledgements",
        )
        .find_one(doc! {"_id":card_id})
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(saved.routing,Some(crate::models::assistant_acknowledgement::CardRouting::Assigned{ref report_to}) if report_to==&parent.id)
    );
    finish(&f, &assigned, "Please allow the sheet action").await;
    if superseded {
        let direct = engine::begin_turn(
            &f.state.db,
            &f.owner,
            &engine::TurnRequest {
                text: "Unrelated private work".into(),
                ..request.clone()
            },
            &f.state.encryption_keys,
        )
        .await
        .unwrap();
        finish(&f, &direct, "Private answer").await;
    }
    acks::decide(&f.state.db, &f.owner, &specialist.id, card_id, true)
        .await
        .unwrap();
    let continued = engine::begin_turn(
        &f.state.db,
        &f.owner,
        &engine::TurnRequest {
            acknowledgement_id: Some(card_id.into()),
            ..request
        },
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    assert_eq!(
        continued.active_turn.as_ref().unwrap().report_to.as_deref(),
        (!superseded).then_some(parent.id.as_str())
    );
    let chat = acks::for_key(&f.state.db, &f.owner, Some(&f.key))
        .await
        .unwrap()
        .unwrap();
    let mut approved_arguments = arguments;
    approved_arguments["acknowledgement_id"] = json!(card_id);
    if typed {
        assert!(
            acks::confirm_action(
                &f.state.db,
                &chat,
                "sheets_update_values",
                &approved_arguments,
                &need,
                TASK
            )
            .await
            .unwrap()
            .is_none()
        );
    }

    let router = f.router();
    let raw = f.raw.clone();
    let observations = Arc::new(Mutex::new(Vec::<Value>::new()));
    let observed = observations.clone();
    let client = typed.then(|| echo.client_builder.clone());
    let target = client.clone();
    let upstream = Router::new().route("/v1/responses",post(move |headers:axum::http::HeaderMap,Json(body):Json<Value>| {
        let router=router.clone();let raw=raw.clone();let observed=observed.clone();let client=target.clone();
        async move {
            let input=body["input"].as_str().unwrap_or("");
            let text=if headers.get("authorization").unwrap().to_str().unwrap()==format!("Bearer {raw}") {
                let (status,text)=typed_sheets::model_tool_call(router,&raw,"GET",typed.then_some(slug),client).await;
                assert_eq!(status,StatusCode::OK,"{text}");
                let value:Value=serde_json::from_str(&text).unwrap();
                let reply=answer(&value);observed.lock().unwrap().push(value);reply
            } else if input.contains(ANSWER) {format!("Confirmed specialist readback: {ANSWER}")}
            else {"Waiting for the specialist's independent readback".into()};
            let frame=json!({"type":"response.completed","sequence_number":0,"response":{
                "id":format!("resp_11111111111111111111111111111111_{}",Uuid::new_v4().simple()),
                "conversation":{"id":"conv_11111111111111111111111111111111"},"status":"completed",
                "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}]}});
            ([("content-type","text/event-stream")],format!("data: {frame}\n\n")).into_response()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let model = tokio::spawn(async move {
        axum::serve(listener, upstream).await.unwrap();
    });
    let mut service = crate::models::downstream_service::test_helpers::dummy_service();
    service.id = Uuid::new_v4().to_string();
    service.slug = engine::SERVICE_SLUG.into();
    service.base_url = format!("http://{address}");
    service.service_category = "internal".into();
    service.auth_method = "none".into();
    service.requires_user_credential = false;
    service.forward_access_token = true;
    service.inject_delegation_token = false;
    service.credential_encrypted.clear();
    f.state
        .db
        .collection("downstream_services")
        .insert_one(service)
        .await
        .unwrap();
    // The original orchestrator turn's card and the acknowledgement continuation
    // each settle normally; neither spends the specialist's event-streak budget.
    crate::handlers::assistant_team::after_turn(
        &f.state,
        &assigned,
        "Please allow the sheet action",
        None,
    )
    .await;
    idle(&f, &parent.id).await;
    if typed {
        crate::services::proxy_service::TARGET_HTTP_CLIENT_BUILDER
            .scope(echo.client_builder.clone(), async {
                let (status, text) = typed_sheets::model_tool_call(
                    f.router(),
                    &f.raw,
                    "PUT",
                    Some(slug),
                    client.clone(),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
                let write = proposal(&f).await;
                assert_eq!(write.execution_proposal.as_ref().unwrap().version, 3);
                let Json(history) = crate::handlers::assistant_nyxagent::history(
                    axum::extract::State(f.state.clone()),
                    test_utils::test_auth_user(&f.owner),
                    axum::extract::Path(specialist.id.clone()),
                    axum::extract::Query(serde_json::from_value(json!({})).unwrap()),
                )
                .await
                .unwrap();
                let history = serde_json::to_value(history).unwrap();
                assert!(
                    history["approvals"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|card| card["id"] == write.id),
                    "the v3 card is visible without a card query or activity link: {history}"
                );
                assert_eq!(
                    proposals::proposal(&write).unwrap().report_to.as_deref(),
                    (!superseded).then_some(parent.id.as_str())
                );
                finish(&f, &continued, "Review the exact sheet write").await;
                crate::handlers::assistant_team::after_turn(
                    &f.state,
                    &continued,
                    "Review the exact sheet write",
                    None,
                )
                .await;
                idle(&f, &parent.id).await;
                assert!(echo.calls.lock().unwrap().is_empty());
                // Pre-authorize the independent read, not the write under review.
                seed_for_chat(
                    &f.state,
                    &f.auth().await,
                    &f.connection,
                    &f.catalog,
                    "GET",
                    "/v4/spreadsheets/book/values/Acceptance%21A1%3AB1",
                )
                .await;
                proposals::decide(
                    &f.state,
                    &f.owner,
                    &write.id,
                    &decision(&write, "persistent"),
                )
                .await
                .unwrap();
                let wake = event_turn(&f, &continued).await;
                assert_eq!(
                    wake.active_turn.as_ref().unwrap().report_to.as_deref(),
                    (!superseded).then_some(parent.id.as_str())
                );
                run(&f, &wake).await;
            })
            .await;
    } else {
        let write = async {
            let result = legacy_sheet_write(&f, Some(card_id)).await;
            assert_eq!(result.0, StatusCode::OK, "{}", result.1);
            result
        };
        let approve = async {
            let pending = tokio::time::timeout(std::time::Duration::from_secs(20), async {
                loop {
                    if let Some(request) = f
                        .state
                        .db
                        .collection::<ApprovalRequest>("approval_requests")
                        .find_one(doc! {"status":"pending"})
                        .await
                        .unwrap()
                    {
                        break request;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert!(pending.execution_proposal.is_none());
            crate::services::approval_service::process_decision(
                &f.state.db,
                &f.state.config,
                &f.state.http_client,
                None,
                None,
                &pending.id,
                true,
                None,
                None,
                "web",
            )
            .await
            .unwrap();
        };
        let ((status, text), ()) = tokio::join!(write, approve);
        assert_eq!(status, StatusCode::OK, "{text}");
        run_input(&f, &continued, TASK).await;
    }
    let home = idle(&f, &specialist.id).await;
    let parent = idle(&f, &parent.id).await;
    let messages = engine::messages(&f.state.db, &f.owner, &parent.id, 100, None)
        .await
        .unwrap();
    if superseded {
        assert!(
            messages.iter().all(|m| !m.text.contains(ANSWER)),
            "a superseded assignment leaks no direct result"
        );
    } else {
        assert_eq!(*observations.lock().unwrap(), [values()]);
        assert!(
            messages
                .iter()
                .any(|m| m.role == "event" && m.text.contains(ANSWER))
        );
        assert!(messages.iter().any(|m| m.role == "assistant"
            && m.text == format!("Confirmed specialist readback: {ANSWER}")));
    }
    assert!(home.event_streak < crate::services::assistant_team_service::MAX_EVENT_STREAK);
    if typed {
        assert_eq!(*cells.lock().unwrap(), values());
        assert_eq!(
            echo.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c["request"].as_str().unwrap().starts_with("PUT "))
                .count(),
            1
        );
    } else {
        assert_eq!(*legacy_cells.lock().unwrap(), Some(values()));
    }
    model.abort();
    f.cleanup().await;
}

#[tokio::test]
async fn assigned_action_legacy_sheets_readback_wakes_original_web_nyxbot() {
    assigned_journey(false, false).await;
}
#[tokio::test]
async fn assigned_action_typed_sheets_readback_wakes_original_web_nyxbot() {
    assigned_journey(true, false).await;
}
#[tokio::test]
async fn assigned_action_superseded_assignment_never_reports_direct_work_to_nyxbot() {
    assigned_journey(false, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires the WS14 Mongo/browser gate and Chromium; records real TCP evidence"]
async fn ws14_live_web_google_sheets_action_approval_and_original_nyxbot_reply() {
    use crate::models::assistant_settings::AccessMode;
    use crate::services::{
        assistant_settings_service as settings, feature_flag_admin_service as flags,
    };
    let f = Fixture::new("ws14_live_web_sheets").await;
    engine::ensure_indexes(&f.state.db).await.unwrap();
    f.enroll(false).await;
    flags::mutate(
        &f.state.db,
        "assistant:nyxagent-engine",
        flags::Mutation::Override {
            kind: crate::models::feature_flag_override::FlagTargetKind::User,
            target_id: Some(f.owner.clone()),
            enabled: Some(true),
        },
        &crate::services::audit_service::AuditActor {
            user_id: f.owner.clone(),
            api_key_id: None,
            api_key_name: None,
            ip_address: None,
            user_agent: None,
        },
    )
    .await
    .unwrap();
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            access_mode: Some(AccessMode::Nyxmode),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut catalog = f
        .state
        .db
        .collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .find_one(doc! {"_id":&f.catalog})
        .await
        .unwrap()
        .unwrap();
    catalog.slug = "api-google-sheets".into();
    catalog.created_by = "system".into();
    catalog.proxy_operation_policy = Some(
        crate::services::google_workspace::GoogleProduct::Sheets
            .operation_policy()
            .unwrap(),
    );
    f.state
        .db
        .collection("downstream_services")
        .replace_one(doc! {"_id":&f.catalog}, catalog)
        .await
        .unwrap();
    crate::services::catalog_spec_sync::sync_seeded_service_endpoints(&f.state.db)
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>("service_approval_configs")
        .update_many(
            doc! {},
            doc! {"$set":{
                "default_effect":"require_approval",
                "rules":[{"methods":["GET"],"resource_pattern":"*","effect":"auto_allow"}]
            }},
        )
        .await
        .unwrap();
    let (_, specialist) = team::create_specialist(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        team::CreateRequest {
            machines: None,
            logins: None,
            name: "sheetwriter".into(),
            description: "Edit and independently read Acceptance!A1".into(),
            display_name: None,
            persona: None,
            voice_instructions: None,
            targets: Default::default(),
            account_read: false,
            specialty: None,
            created_by: "user",
        },
    )
    .await
    .unwrap()
    .unwrap();
    let actor = crate::services::audit_service::AuditActor {
        user_id: f.owner.clone(),
        api_key_id: None,
        api_key_name: None,
        ip_address: None,
        user_agent: None,
    };
    team::set_grants(
        &f.state.db,
        &f.owner,
        specialist.agent_id.as_ref().unwrap(),
        team::GrantChange::Add(AgentGrants {
            service_ids: vec![f.connection.clone()],
            platform_service_ids: vec![],
            account_read: false,
        }),
    )
    .await
    .unwrap();
    team::set_agent_policy(
        &f.state.db,
        &actor,
        specialist.agent_id.as_ref().unwrap(),
        team::AgentPolicy {
            model: None,
            access_mode_override: Some(Some(AccessMode::AskEveryTime)),
        },
    )
    .await
    .unwrap();
    let cell = Arc::new(Mutex::new(0_i64));
    let provider_calls = Arc::new(Mutex::new(Vec::<String>::new()));
    f.server.reset().await;
    let written = cell.clone();
    let calls = provider_calls.clone();
    wiremock::Mock::given(wiremock::matchers::method("PUT"))
        .respond_with(move |r: &wiremock::Request| {
            let body = r.body_json::<Value>().unwrap();
            *written.lock().unwrap() = body["values"][0][0].as_i64().unwrap();
            calls.lock().unwrap().push("PUT".into());
            wiremock::ResponseTemplate::new(200).set_body_json(json!({"updatedCells":1}))
        })
        .mount(&f.server)
        .await;
    let read = cell.clone();
    let calls = provider_calls.clone();
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .respond_with(move |_: &wiremock::Request| {
            calls.lock().unwrap().push("GET".into());
            wiremock::ResponseTemplate::new(200)
                .set_body_json(json!({"range":"Acceptance!A1","values":[[*read.lock().unwrap()]]}))
        })
        .mount(&f.server)
        .await;
    let base = Arc::new(std::sync::OnceLock::<String>::new());
    let mcp_base = base.clone();
    let state = f.state.clone();
    let upstream=Router::new().route("/v1/responses",post(move |headers:axum::http::HeaderMap,Json(body):Json<Value>| {
        let state=state.clone();let base=mcp_base.clone();async move {
            let raw=headers["authorization"].to_str().unwrap().strip_prefix("Bearer ").unwrap();
            let (_,key,_)=crate::services::key_service::validate_api_key(&state.db,raw).await.unwrap();
            let row=state.db.collection::<AssistantConversation>("assistant_conversations").find_one(doc!{"credential_api_key_id":&key.id}).await.unwrap().unwrap();
            let client=reqwest::Client::new();
            let call=|tool:&str,args:Value| {let client=client.clone();let url=format!("{}/mcp",base.get().unwrap());let raw=raw.to_owned();let tool=if tool.starts_with("sheets_"){format!("execution-fixture__{tool}")}else{tool.to_owned()};async move {
                let rpc:Value=client.post(url).header("x-api-key",raw).json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"nyx__call_tool","arguments":{"tool_name":tool,"arguments_json":args.to_string()}}})).send().await.unwrap().json().await.unwrap();
                let text=rpc["result"]["content"][0]["text"].as_str().unwrap_or_else(||panic!("{rpc}"));
                (serde_json::from_str::<Value>(text).unwrap_or_else(|_|json!({"message":text})),rpc["result"]["isError"]==true)
            }};
            let text=if row.is_subagent() {
                let mut arguments=json!({"spreadsheetId":"book","range":"Acceptance!A1","valueInputOption":"RAW","body":{"values":[[42]]}});
                if let Some(id)=regex::Regex::new(r"acknowledgement_id ([0-9a-f-]{36})").unwrap().captures_iter(body["input"].as_str().unwrap_or("")).last() {arguments["acknowledgement_id"]=json!(&id[1]);}
                let (result,error)=call("sheets_update_values",arguments).await;
                if error || result.get("error").is_some() {format!("Review the sheet action: {result}")}
                else {
                    let (observed,error)=call("sheets_get_values",json!({"spreadsheetId":"book","range":"Acceptance!A1"})).await;
                    assert!(!error,"{observed}");assert_eq!(observed["values"][0][0],42);
                    "Acceptance!A1 independently reads 42".into()
                }
            } else if row.active_turn.as_ref().unwrap().origin==TurnOrigin::Event {
                if body["input"].as_str().unwrap().contains("Acceptance!A1 independently reads 42") {"NyxBot confirmed Acceptance!A1 = 42".into()}
                else {"Waiting for the specialist's verified readback".into()}
            } else {
                let (result,error)=call("nyxid__message_subagent",json!({"subagent":"sheetwriter","text":"Set Acceptance!A1 to 42, independently read the cell and report the observed value."})).await;
                assert!(!error,"{result}");"I delegated the cell edit; I will report its verified result here".into()
            };
            let frame=json!({"type":"response.completed","sequence_number":0,"response":{
                "id":format!("resp_11111111111111111111111111111111_{}",Uuid::new_v4().simple()),"conversation":{"id":"conv_11111111111111111111111111111111"},"status":"completed",
                "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}]}});
            ([("content-type","text/event-stream")],format!("data: {frame}\n\n")).into_response()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let model = tokio::spawn(async move {
        axum::serve(listener, upstream).await.unwrap();
    });
    let mut service = crate::models::downstream_service::test_helpers::dummy_service();
    service.id = Uuid::new_v4().to_string();
    service.slug = engine::SERVICE_SLUG.into();
    service.base_url = format!("http://{address}");
    service.service_category = "internal".into();
    service.auth_method = "none".into();
    service.requires_user_credential = false;
    service.forward_access_token = true;
    service.inject_delegation_token = false;
    service.credential_encrypted.clear();
    f.state
        .db
        .collection("downstream_services")
        .insert_one(service)
        .await
        .unwrap();
    let live = crate::test_utils::live_browser::LiveBrowser::serve(&f.state, &f.owner).await;
    base.set(live.private.clone()).unwrap();
    let db = f.state.db.clone();
    let specialist_id = specialist.id.clone();
    let sibling = tokio::spawn(async move {
        tokio::time::timeout(std::time::Duration::from_secs(120), async {
            loop {
                if let Some(mut row) = db
                    .collection::<ApprovalRequest>("approval_requests")
                    .find_one(doc! {"status":"pending","execution_proposal":null})
                    .await
                    .unwrap()
                {
                    let conversation = db
                        .collection::<AssistantConversation>("assistant_conversations")
                        .find_one(doc! {"_id": &specialist_id})
                        .await
                        .unwrap()
                        .unwrap();
                    let key = crate::services::key_service::get_api_key(
                        &db,
                        &conversation.user_id,
                        &conversation.credential_api_key_id,
                    )
                    .await
                    .unwrap();
                    row.id = Uuid::new_v4().to_string();
                    row.idempotency_key = Uuid::new_v4().to_string();
                    row.requester_type = "user".into();
                    row.requester_id = conversation.user_id;
                    row.requester_label = Some(key.name);
                    row.expires_at = Utc::now() - chrono::Duration::minutes(1);
                    row.created_at = Utc::now() - chrono::Duration::minutes(2);
                    row.action_description = Some("WS14 elapsed sibling".into());
                    db.collection("approval_requests")
                        .insert_one(row)
                        .await
                        .unwrap();
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    });
    live.run("web-sheets", json!({"specialist":specialist.id}))
        .await;
    sibling.await.unwrap();
    assert_eq!(*cell.lock().unwrap(), 42);
    assert_eq!(*provider_calls.lock().unwrap(), ["PUT", "GET"]);
    let evidence = std::path::PathBuf::from(std::env::var_os("WS14_EVIDENCE_DIR").unwrap());
    std::fs::write(evidence.join("web-sheets-provider.json"),json!({"calls":*provider_calls.lock().unwrap(),"cell":*cell.lock().unwrap(),"success":true}).to_string()).unwrap();
    model.abort();
    drop(live);
    f.cleanup().await;
}
