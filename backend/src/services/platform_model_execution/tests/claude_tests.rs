//! Synthetic Messages JSON and SSE from the documented content and usage schemas.
use super::*;
use crate::models::gemini_call_signature::COLLECTION_NAME as SIGNATURES;

fn usage() -> Value {
    json!({"input_tokens":8,"output_tokens":3,"cache_read_input_tokens":2,
        "cache_creation_input_tokens":0,"cache_creation":null,"output_tokens_details":null,
        "server_tool_use":null,"service_tier":null,"inference_geo":null,"speed":null})
}

fn message(reason: &str, content: Value) -> Value {
    json!({"type":"message","stop_reason":reason,"content":content,"usage":usage()})
}

fn stream_message(body: &Value) -> String {
    let mut frames = vec![json!({"type":"message_start","message":{"usage":body["usage"]}})];
    for (index, part) in body["content"].as_array().unwrap().iter().enumerate() {
        let mut block = part.clone();
        let mut deltas = Vec::new();
        match part["type"].as_str().unwrap() {
            "thinking" => {
                block["thinking"] = json!("");
                block["signature"] = json!("");
                for ch in part["thinking"].as_str().unwrap().chars() {
                    deltas.push(json!({"type":"thinking_delta","thinking":ch.to_string()}));
                }
                deltas.push(json!({"type":"signature_delta","signature":part["signature"]}));
            }
            "text" => {
                block["text"] = json!("");
                deltas.push(json!({"type":"text_delta","text":part["text"]}));
            }
            "tool_use" => {
                block["input"] = json!({});
                deltas.push(
                    json!({"type":"input_json_delta","partial_json":part["input"].to_string()}),
                );
            }
            _ => {}
        }
        frames.push(json!({"type":"content_block_start","index":index,"content_block":block}));
        for delta in deltas {
            frames.push(json!({"type":"content_block_delta","index":index,"delta":delta}));
        }
        frames.push(json!({"type":"content_block_stop","index":index}));
    }
    frames.push(
        json!({"type":"message_delta","delta":{"stop_reason":body["stop_reason"]},
        "usage":{"output_tokens":body["usage"]["output_tokens"],"cache_creation":null}}),
    );
    frames.push(json!({"type":"message_stop"}));
    frames.iter().map(|v| format!("data: {v}\n\n")).collect()
}

async fn setup(name: &str, vertex: bool) -> (crate::AppState, Plan, Request) {
    let (state, mut plan, mut request) = fixture(Native::Claude, vertex).await;
    contract_tests::upgrade(&mut plan, name);
    contract_tests::save(&state, &plan).await;
    request.body["model"] = json!(plan.model.public_id);
    (state, plan, request)
}

async fn serve(server: &MockServer, body: &Value, streaming: bool) {
    let template = if streaming {
        ResponseTemplate::new(200).set_body_raw(stream_message(body), "text/event-stream")
    } else {
        ResponseTemplate::new(200).set_body_json(body)
    };
    Mock::given(method("POST"))
        .and(path_regex("^/v1/"))
        .respond_with(template)
        .up_to_n_times(1)
        .expect(1)
        .mount(server)
        .await;
}

#[test]
fn sampling_and_forced_tools_follow_exact_ids_on_both_transports() {
    for vertex in [true, false] {
        for name in [
            "claude-opus-5-5",
            "claude-opus-5-6",
            "claude-sonnet-5-5",
            "claude-sonnet-5-6",
            "claude-fable-5-2",
            "claude-haiku-5-5",
            "claude-opus-5-6-preview",
        ] {
            let (mut plan, mut req) = configuration(Native::Claude, vertex);
            contract_tests::upgrade(&mut plan, name);
            req.body["model"] = json!(plan.model.public_id);
            req.body["tools"] = json!([{"type":"function","function":{"name":"check"}}]);
            req.body["temperature"] = json!(0.3);
            req.body["top_p"] = json!(0.7);
            for choice in [
                json!("auto"),
                json!("none"),
                json!("required"),
                json!({"type":"function","function":{"name":"check"}}),
            ] {
                req.body["tool_choice"] = choice.clone();
                let result =
                    adapters::prepare(&plan.model, &plan.routes[0], plan.tariff.tariff(), &req);
                let other = name == "claude-opus-5-6-preview";
                if !other
                    && name != "claude-haiku-5-5"
                    && (choice == "required" || choice.is_object())
                {
                    let error = result.err().unwrap();
                    assert_eq!(error.status_code(), http::StatusCode::BAD_REQUEST);
                    assert!(error.to_string().contains("forced tool calls"));
                } else {
                    let body = result.unwrap().body;
                    for key in ["temperature", "top_p"] {
                        assert_eq!(body.get(key).is_some(), other);
                    }
                    assert_eq!(
                        body["tool_choice"]["type"],
                        match choice.as_str() {
                            Some("required") => "any",
                            Some(s) => s,
                            None => "tool",
                        }
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn forced_tool_error_precedes_provider_and_reservations() {
    let (state, mut plan, mut request) = setup("claude-sonnet-5-6", true).await;
    request.body["tool_choice"] = json!("required");
    request.body["tools"] = json!([{"type":"function","function":{"name":"check"}}]);
    let server = MockServer::start().await;
    let runtime = Runtime::mocked(&server.uri());
    let ctx = context(&state, &runtime, &Allowed);
    let routing = RoutingRevision {
        id: uuid::Uuid::new_v4().to_string(),
        model_id: plan.model.id.clone(),
        model_revision: plan.model.revision,
        routes: plan.routes.clone(),
        created_at: Utc::now(),
    };
    plan.model.routing_revision_id = Some(routing.id.clone());
    state
        .db
        .collection::<RoutingRevision>(ROUTING_COLLECTION)
        .insert_one(routing)
        .await
        .unwrap();
    state
        .db
        .collection::<PlatformModel>(crate::models::platform_model::COLLECTION_NAME)
        .insert_one(&plan.model)
        .await
        .unwrap();
    state
        .db
        .collection::<crate::models::user::User>("users")
        .insert_one(test_utils::test_user(
            ctx.actor,
            crate::models::user::UserType::Person,
        ))
        .await
        .unwrap();
    state.db.collection::<Document>("feature_flag_overrides").insert_one(doc!{
        "_id":uuid::Uuid::new_v4().to_string(),"org_user_id":bson::Bson::Null,
        "flag_key":registry::FLAG,"target_kind":"global","target_key":bson::Bson::Null,
        "enabled":true,"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now(),"updated_by":ctx.actor
    }).await.unwrap();
    let error = Plan::load(
        &state.db,
        ctx.actor,
        &plan.model.public_id,
        None,
        900,
        &request,
    )
    .await
    .err()
    .unwrap();
    assert!(error.to_string().contains("forced tool calls"));
    let error = dispatch(&ctx, &plan, &request).await.err().unwrap();
    assert_eq!(error.status_code(), http::StatusCode::BAD_REQUEST);
    assert!(error.to_string().contains("tool_choice"));
    assert!(server.received_requests().await.unwrap().is_empty());
    for collection in [ATTEMPTS, "usage_meter"] {
        assert_eq!(
            state
                .db
                .collection::<Document>(collection)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
    state.db.drop().await.unwrap();
}

#[test]
fn nullable_metadata_and_zero_unpriced_ttls_keep_exact_usage() {
    let (mut plan, _) = configuration(Native::Claude, true);
    contract_tests::upgrade(&mut plan, "claude-fable-5-2");
    let mut c = plan.tariff.tariff().contract.clone();
    let mut u = usage();
    let evidence = contract_usage::evidence(Native::Claude, &u, &c).unwrap();
    assert_eq!(evidence.writes.len(), 2);
    assert_eq!(evidence.reasoning, None);
    for key in ["input_tokens", "output_tokens"] {
        let mut bad = u.clone();
        bad[key] = Value::Null;
        assert!(contract_usage::evidence(Native::Claude, &bad, &c).is_err());
    }
    let mut nullable = u.clone();
    for key in ["cache_read_input_tokens", "cache_creation_input_tokens"] {
        nullable[key] = Value::Null;
        let e = contract_usage::evidence(Native::Claude, &nullable, &c).unwrap();
        assert_eq!((e.cache_read, e.cache_write), (Some(0), Some(0)));
        assert!(billing::model_usage::normalize(&c, &e).is_ok());
        let mut missing = u.clone();
        missing.as_object_mut().unwrap().remove(key);
        assert!(contract_usage::evidence(Native::Claude, &missing, &c).is_err());
    }
    u["cache_creation"] = json!({"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":0});
    for ttls in [vec![], vec![CacheTtl::FiveMinutes]] {
        c.cache_write_ttls = ttls;
        let e = contract_usage::evidence(Native::Claude, &u, &c).unwrap();
        let counts = billing::model_usage::normalize(&c, &e).unwrap();
        assert_eq!(counts[&Selector::Input], 8);
        assert!(!counts.contains_key(&Selector::CacheWrite {
            ttl: CacheTtl::OneHour
        }));
        let mut bad = e.clone();
        bad.writes.insert(CacheTtl::OneHour, 1);
        assert!(billing::model_usage::normalize(&c, &bad).is_err());
        bad.cache_write = Some(1);
        assert!(billing::model_usage::normalize(&c, &bad).is_err());
        let mut unknown = e;
        unknown.writes.insert(CacheTtl::TwelveHours, 0);
        assert!(billing::model_usage::normalize(&c, &unknown).is_err());
    }
}

#[test]
fn null_message_delta_counters_preserve_the_start_snapshot() {
    let (mut plan, _) = configuration(Native::Claude, true);
    contract_tests::upgrade(&mut plan, "claude-sonnet-5-6");
    let mut start = usage();
    start["cache_creation_input_tokens"] = json!(5);
    start["cache_creation"] = json!({"ephemeral_5m_input_tokens":4,"ephemeral_1h_input_tokens":1});
    let update = json!({"input_tokens":null,"cache_read_input_tokens":null,
        "cache_creation_input_tokens":null,"cache_creation":null,"output_tokens":7});
    let decode = |initial: &Value, delta: &Value| {
        let mut decoder =
            stream::Decoder::new(Native::Claude).with_contract(&plan.tariff.tariff().contract);
        for event in [
            json!({"type":"message_start","message":{"usage":initial}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":delta}),
            json!({"type":"message_stop"}),
        ] {
            decoder.push(format!("data: {event}\n\n").as_bytes())?;
        }
        decoder.finish(true, "test").map(|(_, e)| e)
    };
    let e = decode(&start, &update).unwrap();
    assert_eq!((e.input, e.output), (Some(8), Some(7)));
    assert_eq!((e.cache_read, e.cache_write), (Some(2), Some(5)));
    assert_eq!(e.writes[&CacheTtl::FiveMinutes], 4);
    assert_eq!(e.writes[&CacheTtl::OneHour], 1);
    assert!(plan.tariff.usage(&e).is_ok());
    for key in [
        "input_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ] {
        let mut absent = start.clone();
        absent[key] = Value::Null;
        assert!(decode(&absent, &update).is_err());
        assert!(decode(&absent, &start).is_ok());
    }
    for (key, value) in [
        ("output_tokens", Value::Null),
        ("input_tokens", json!(-1)),
        ("cache_read_input_tokens", json!("2")),
        ("unknown", Value::Null),
    ] {
        let mut invalid = update.clone();
        invalid[key] = value;
        assert!(decode(&start, &invalid).is_err());
    }
}

#[test]
fn unknown_usage_logs_safe_names_only() {
    let (capture, _guard) = super::review::capture_warnings();
    for u in [
        json!({"future_cost":"private-value"}),
        json!({"cache_creation":{"extra_tokens":"private-value"}}),
        json!({"private name\nline":"private-value"}),
    ] {
        assert!(contract_usage::validate(Native::Claude, &u).is_err());
    }
    let log = std::fs::read_to_string(capture.path()).unwrap();
    assert!(log.contains("future_cost") && log.contains("extra_tokens"));
    assert!(!log.contains("private"));
}

#[tokio::test]
async fn claude_final_stops_settle_without_replaying_or_exposing_failed_tools() {
    let (state, plan, mut request) = setup("claude-opus-5-6", false).await;
    let server = MockServer::start().await;
    let runtime = Runtime::mocked(&server.uri());
    let mut settled = 0;
    for (reason, finish) in [
        ("refusal", "content_filter"),
        ("schema_enforcement_failed", "content_filter"),
        ("pause_turn", "length"),
        ("model_context_window_exceeded", "length"),
        ("max_tokens", "length"),
        ("end_turn", "stop"),
        ("stop_sequence", "stop"),
    ] {
        let mut body = message(reason, json!([{"type":"text","text":"visible"}]));
        if reason == "pause_turn" {
            body["content"].as_array_mut().unwrap().push(
                json!({"type":"server_tool_use","id":"private-id","name":"web_search","input":{}}),
            );
        } else if finish != "stop" {
            body["content"]
                .as_array_mut()
                .unwrap()
                .push(json!({"type":"tool_use","id":"private-id","name":"check","input":{}}));
        }
        for streaming in [false, true] {
            request.streaming = streaming;
            request.body["stream"] = json!(streaming);
            serve(&server, &body, streaming).await;
            let ctx = context(&state, &runtime, &Allowed);
            let mut accepted = dispatch(&ctx, &plan, &request).await.unwrap();
            assert!(!accepted.defer_text);
            // The Chat gateway currently rejects strict tools. Exercise the
            // native Messages delivery policy without widening admission.
            if reason == "schema_enforcement_failed" {
                accepted.defer_text = claude::enforces_schema(&json!({"tools":[{"strict":true}]}));
            }
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            let public = consume(&ctx, &plan, accepted, streaming.then_some(&tx))
                .await
                .unwrap();
            drop(tx);
            let mut wire = public.to_string();
            while let Some(chunk) = rx.recv().await {
                wire.push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
            }
            assert!(wire.contains(finish));
            assert_eq!(
                wire.contains("visible"),
                reason != "schema_enforcement_failed"
            );
            assert!(!wire.contains("tool_calls") && !wire.contains("private-id"));
            assert!(wire.contains("\"total_tokens\":13"));
            settled += 1;
            assert_eq!(
                state
                    .db
                    .collection::<Document>(ATTEMPTS)
                    .count_documents(doc! {"state":"evidence_saved"})
                    .await
                    .unwrap(),
                settled
            );
        }
    }
    assert!(
        contract_usage::final_response(Native::Claude, &message("future", json!([])), true)
            .is_err()
    );
    assert_eq!(
        server.received_requests().await.unwrap().len() as u64,
        settled
    );
    server.verify().await;
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn signed_parallel_calls_restore_only_matching_history_for_json_and_sse() {
    let parts = json!([
        {"type":"thinking","thinking":"","signature":"private-empty"},
        {"type":"redacted_thinking","data":"private-opaque"},
        {"type":"thinking","thinking":"private-summary","signature":"private-signature"},
        {"type":"text","text":"Checking "},
        {"type":"tool_use","id":"private-a","name":"check","input":{"city":"Oslo"}},
        {"type":"text","text":"both."},
        {"type":"tool_use","id":"private-b","name":"check","input":{"city":"Tokyo"}}
    ]);
    for streaming in [false, true] {
        let (state, plan, mut request) = setup("claude-sonnet-5-6", streaming).await;
        request.streaming = streaming;
        request.body["stream"] = json!(streaming);
        request.body["tools"] = json!([{"type":"function","function":{"name":"check"}}]);
        let server = MockServer::start().await;
        token_mock(&server).await;
        serve(&server, &message("tool_use", parts.clone()), streaming).await;
        let runtime = Runtime::mocked(&server.uri());
        let mut ctx = context(&state, &runtime, &Allowed);
        let accepted = dispatch(&ctx, &plan, &request).await.unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(10);
        let public = consume(&ctx, &plan, accepted, streaming.then_some(&tx))
            .await
            .unwrap();
        drop(tx);
        assert!(!public.to_string().contains("private"));
        let mut assistant = public["choices"][0]["message"].clone();
        if streaming {
            assistant = json!({"role":"assistant"});
            while let Some(chunk) = rx.recv().await {
                let chunk = chunk.unwrap();
                let wire = std::str::from_utf8(&chunk).unwrap();
                assert!(!wire.contains("private"));
                if let Some(data) = wire.lines().next().and_then(|l| l.strip_prefix("data: "))
                    && data != "[DONE]"
                {
                    let frame: Value = serde_json::from_str(data).unwrap();
                    let delta = &frame["choices"][0]["delta"];
                    if let Some(text) = delta["content"].as_str() {
                        let previous = assistant["content"].as_str().unwrap_or_default();
                        assistant["content"] = json!(format!("{previous}{text}"));
                    }
                    if let Some(calls) = delta["tool_calls"].as_array() {
                        let mut calls = calls.clone();
                        for call in &mut calls {
                            call.as_object_mut().unwrap().remove("index");
                        }
                        assistant["tool_calls"] = Value::Array(calls);
                    }
                }
            }
        }
        assert_eq!(assistant["content"], "Checking both.");
        let calls = &assistant["tool_calls"];
        let first = calls[0]["id"].as_str().unwrap();
        let rows = state.db.collection::<Document>(SIGNATURES);
        assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 1);
        let row = rows
            .find_one(doc! {"call_id":first})
            .await
            .unwrap()
            .unwrap();
        assert!(
            !row.get_binary_generic("signature_encrypted")
                .unwrap()
                .windows(7)
                .any(|w| w == b"private")
        );
        let mut next = request.body.clone();
        next["stream"] = json!(false);
        next["messages"].as_array_mut().unwrap().extend([
            assistant.clone(),
            json!({"role":"tool","tool_call_id":calls[0]["id"],"content":"one"}),
            json!({"role":"tool","tool_call_id":calls[1]["id"],"content":"two"}),
        ]);
        let follow = Request::parse(&http::Method::POST, "chat/completions", next.clone()).unwrap();
        let saved = signatures::load(&ctx, &plan, &follow).await.unwrap();
        let stored = saved.get(first).unwrap();
        for visible in ["Oslo", "Tokyo", "Checking", "Say hello"] {
            assert!(!stored.contains(visible));
        }
        let second_parts = json!([
            {"type":"thinking","thinking":"private-second","signature":"private-signature-2"},
            {"type":"text","text":""},
            {"type":"tool_use","id":"private-c","name":"check","input":{}}
        ]);
        serve(&server, &message("tool_use", second_parts.clone()), false).await;
        let next_ctx = context(&state, &runtime, &Allowed);
        let accepted = dispatch(&next_ctx, &plan, &follow).await.unwrap();
        let second = consume(&next_ctx, &plan, accepted, None).await.unwrap();
        let requests = server.received_requests().await.unwrap();
        let wire: Value = requests.last().unwrap().body_json().unwrap();
        assert!(wire["messages"][1]["content"] == parts);
        let results = &wire["messages"][2]["content"];
        assert!(
            results[0]["tool_use_id"] == "private-a" && results[1]["tool_use_id"] == "private-b"
        );
        let second_assistant = &second["choices"][0]["message"];
        let second_id = &second_assistant["tool_calls"][0]["id"];
        let mut last = next.clone();
        last["messages"].as_array_mut().unwrap().extend([
            second_assistant.clone(),
            json!({"role":"tool","tool_call_id":second_id,"content":"three"}),
        ]);
        let third = Request::parse(&http::Method::POST, "chat/completions", last).unwrap();
        let mut history = signatures::load(&ctx, &plan, &third).await.unwrap();
        let id = second_id.as_str().unwrap();
        let mut stored: Value = serde_json::from_str(history.get(id).unwrap()).unwrap();
        let blocks = stored[1]["blocks"].as_array_mut().unwrap();
        assert_eq!(blocks.len(), 2);
        // A record written before empty text was omitted must replay identically.
        blocks.insert(1, json!({"Text":0}));
        history.insert(id.to_owned(), stored.to_string());
        let legacy = adapters::prepare_with_signatures(
            &plan.model,
            &plan.routes[0],
            plan.tariff.tariff(),
            &third,
            &history,
        )
        .unwrap();
        let expected = json!([second_parts[0], second_parts[2]]);
        assert!(legacy.body["messages"][3]["content"] == expected);
        serve(
            &server,
            &message("end_turn", json!([{"type":"text","text":"done"}])),
            false,
        )
        .await;
        let third_ctx = context(&state, &runtime, &Allowed);
        let accepted = dispatch(&third_ctx, &plan, &third).await.unwrap();
        let result = consume(&third_ctx, &plan, accepted, None).await.unwrap();
        assert_eq!(result["choices"][0]["message"]["content"], "done");
        let requests = server.received_requests().await.unwrap();
        let final_wire: Value = requests.last().unwrap().body_json().unwrap();
        let messages = &final_wire["messages"];
        assert!(messages[1]["content"] == parts && messages[2]["content"] == *results);
        assert!(messages[3]["content"] == expected);
        assert!(messages[4]["content"][0]["tool_use_id"] == "private-c");
        for pointer in [
            "/messages/0/content",
            "/messages/1/content",
            "/messages/1/tool_calls/1/function/name",
            "/tools/0/function/name",
        ] {
            let mut changed = next.clone();
            *changed.pointer_mut(pointer).unwrap() = json!("changed");
            let edited = Request::parse(&http::Method::POST, "chat/completions", changed).unwrap();
            let prepared = adapters::prepare_with_signatures(
                &plan.model,
                &plan.routes[0],
                plan.tariff.tariff(),
                &edited,
                &saved,
            )
            .unwrap();
            assert!(!prepared.body.to_string().contains("private"));
        }
        ctx.actor = "different-actor";
        assert!(
            signatures::load(&ctx, &plan, &follow)
                .await
                .unwrap()
                .get(first)
                .is_none()
        );
        rows.update_one(doc! {}, doc! {"$set":{"expires_at":bson::DateTime::now()}})
            .await
            .unwrap();
        assert!(
            signatures::load(&next_ctx, &plan, &follow)
                .await
                .unwrap()
                .get(first)
                .is_none()
        );
        server.verify().await;
        state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn vertex_partner_not_found_releases_only_exact_pre_output_refusals() {
    for (native, vertex) in [
        (Native::Claude, true),
        (Native::Claude, false),
        (Native::Gemini, true),
        (Native::GptOss, true),
        (Native::Responses, false),
    ] {
        let (state, plan, request) = if native == Native::Claude {
            setup("claude-sonnet-5-6", vertex).await
        } else {
            fixture(native, vertex).await
        };
        let server = MockServer::start().await;
        token_mock(&server).await;
        for (status, raw, certified) in [
            (
                404,
                r#"{"error":{"code":404,"status":"NOT_FOUND","message":"private"}}"#,
                vertex && native == Native::Claude,
            ),
            (
                403,
                r#"{"error":{"code":403,"status":"PERMISSION_DENIED"}}"#,
                native != Native::Responses,
            ),
            (
                404,
                r#"{"error":{"code":404,"status":"NOT_FOUND"},"usage":{}}"#,
                false,
            ),
            (
                404,
                r#"{"error":{"code":404,"status":"NOT_FOUND","usage":{}}}"#,
                false,
            ),
            (404, r#"{"error":{"code":403,"status":"NOT_FOUND"}}"#, false),
            (
                404,
                r#"{"error":{"code":404,"status":"OTHER","status":"NOT_FOUND"}}"#,
                false,
            ),
            (404, r#"{"error":{"code":404,"status":"OTHER"}}"#, false),
            (404, "not found", false),
        ] {
            let mock = Mock::given(method("POST"))
                .and(path_regex("^/v1/"))
                .respond_with(ResponseTemplate::new(status).set_body_raw(raw, "application/json"))
                .expect(1)
                .mount_as_scoped(&server)
                .await;
            let runtime = Runtime::mocked(&server.uri());
            let ctx = context(&state, &runtime, &Allowed);
            let error = dispatch(&ctx, &plan, &request).await.err().unwrap();
            drop(mock);
            if certified {
                assert_eq!(error.status_code().as_u16(), status);
                if status == 404 {
                    assert!(error.to_string().contains("not available yet"));
                }
            } else {
                assert!(matches!(error, AppError::BillingProviderUnavailable(_)));
            }
            let row = state
                .db
                .collection::<Document>(ATTEMPTS)
                .find_one_and_delete(doc! {})
                .await
                .unwrap()
                .unwrap();
            assert!(
                !row.get_document("provider_refusal")
                    .unwrap()
                    .contains_key("message")
            );
            let expected = if certified {
                "zero_consumption"
            } else {
                "pending_review"
            };
            assert_eq!(row.get_str("state").unwrap(), expected);
            let meters = state.db.collection::<Document>("usage_meter");
            assert_eq!(
                meters
                    .count_documents(doc! {"billing_request_id":row.get_str("_id").unwrap(),
                    "released":certified,"forwarded":!certified})
                    .await
                    .unwrap() as usize,
                plan.tariff.tariff().components.len()
            );
        }
        state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn vertex_stream_accepts_only_a_single_json_not_found_and_omits_details() {
    let (capture, _guard) = super::review::capture_warnings();
    let (state, plan, mut request) = setup("claude-sonnet-5-6", true).await;
    let server = MockServer::start().await;
    token_mock(&server).await;
    let denial = json!({"error":{"code":404,"status":"NOT_FOUND","message":"private-message",
        "details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo",
            "reason":"PRIVATE_DETAIL","domain":"private.googleapis.com"}]}});
    let list = json!([denial]);
    let mut bad_details = denial.clone();
    bad_details["error"]["details"] = json!({});
    let mut extra = denial.clone();
    extra["error"]["usage"] = json!({});
    for (streaming, mime, body, valid) in [
        (false, "application/json", denial.clone(), true),
        (true, "application/json", denial.clone(), true),
        (true, "application/json; charset=utf-8", list.clone(), true),
        (false, "application/json", list.clone(), false),
        (true, "text/event-stream", list.clone(), false),
        (true, "application/json", json!([]), false),
        (true, "application/json", json!([denial, denial]), false),
        (true, "application/json", json!([list]), false),
        (true, "application/json", json!([bad_details]), false),
        (true, "application/json", json!([extra]), false),
    ] {
        request.streaming = streaming;
        request.body["stream"] = json!(streaming);
        let mock = Mock::given(method("POST"))
            .and(path_regex("^/v1/"))
            .respond_with(ResponseTemplate::new(404).set_body_raw(body.to_string(), mime))
            .expect(1)
            .mount_as_scoped(&server)
            .await;
        let runtime = Runtime::mocked(&server.uri());
        let ctx = context(&state, &runtime, &Allowed);
        let error = dispatch(&ctx, &plan, &request).await.err().unwrap();
        drop(mock);
        let row = state
            .db
            .collection::<Document>(ATTEMPTS)
            .find_one_and_delete(doc! {})
            .await
            .unwrap()
            .unwrap();
        if valid {
            assert!(matches!(error, AppError::NotFound(_)));
            assert_eq!(row.get_str("state").unwrap(), "zero_consumption");
            assert_eq!(
                row.get_document("provider_refusal").unwrap(),
                &doc! {"status":"NOT_FOUND"}
            );
        } else {
            assert!(matches!(error, AppError::BillingProviderUnavailable(_)));
            assert_eq!(row.get_str("state").unwrap(), "pending_review");
        }
        let log = std::fs::read_to_string(capture.path()).unwrap();
        assert!(log.contains(row.get_str("_id").unwrap()));
        for private in [
            "PRIVATE_DETAIL",
            "private.googleapis.com",
            "private-message",
        ] {
            assert!(!log.contains(private) && !row.to_string().contains(private));
        }
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn vertex_stream_not_found_uses_the_next_route_once() {
    let (state, mut plan, mut request) = setup("claude-opus-5-6", true).await;
    let mut backup = plan.routes[0].clone();
    backup.id = uuid::Uuid::new_v4().to_string();
    plan.routes.push(backup);
    request.streaming = true;
    request.body["stream"] = json!(true);
    let server = MockServer::start().await;
    token_mock(&server).await;
    Mock::given(method("POST"))
        .and(path_regex(":streamRawPredict$"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!([
            {"error":{"code":404,"status":"NOT_FOUND","details":[]}}
        ])))
        .up_to_n_times(1)
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    serve(
        &server,
        &message("end_turn", json!([{"type":"text","text":"done"}])),
        true,
    )
    .await;
    let runtime = Runtime::mocked(&server.uri());
    let ctx = context(&state, &runtime, &Allowed);
    let accepted = dispatch(&ctx, &plan, &request).await.unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    consume(&ctx, &plan, accepted, Some(&tx)).await.unwrap();
    assert!(
        std::str::from_utf8(&rx.recv().await.unwrap().unwrap())
            .unwrap()
            .contains("done")
    );
    let attempts = state.db.collection::<Document>(ATTEMPTS);
    assert_eq!(attempts.count_documents(doc! {}).await.unwrap(), 2);
    for (route, state) in plan
        .routes
        .iter()
        .zip(["zero_consumption", "evidence_saved"])
    {
        assert_eq!(
            attempts
                .count_documents(doc! {"state":state,"private_route.route_id":&route.id})
                .await
                .unwrap(),
            1
        );
    }
    server.verify().await;
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn claude_text_streams_before_refusal_and_only_message_stop_completes_a_broken_connection() {
    use tokio::sync::mpsc;
    use tokio_stream::wrappers::ReceiverStream;

    assert!(!claude::enforces_schema(
        &json!({"tools":[{"input_schema":{}},{"strict":false}]})
    ));
    for (reason, enforced, complete) in [
        ("refusal", false, true),
        ("end_turn", false, false),
        ("end_turn", true, true),
        ("end_turn", true, false),
    ] {
        let (state, plan, mut request) = setup("claude-sonnet-5-6", false).await;
        request.streaming = true;
        request.body["stream"] = json!(true);
        let server = MockServer::start().await;
        let body = message(reason, json!([{"type":"text","text":"first"}]));
        serve(&server, &body, true).await;
        let runtime = Runtime::mocked(&server.uri());
        let ctx = context(&state, &runtime, &Allowed);
        let mut accepted = dispatch(&ctx, &plan, &request).await.unwrap();
        assert!(!accepted.defer_text);
        if enforced {
            // Simulate the native JSON-output option at the delivery boundary.
            accepted.defer_text = claude::enforces_schema(&json!({
                "output_config":{"format":{"type":"json_schema","schema":{"type":"object"}}}
            }));
            assert!(accepted.defer_text);
        }
        let (upstream, chunks) = mpsc::channel::<std::io::Result<bytes::Bytes>>(3);
        accepted.response = reqwest::Response::from(http::Response::new(
            reqwest::Body::wrap_stream(ReceiverStream::new(chunks)),
        ));
        let (tx, mut rx) = mpsc::channel::<std::io::Result<bytes::Bytes>>(8);
        let frames = stream_message(&body);
        let (prefix, end) = frames.split_at(frames.rmatch_indices("data: ").nth(1).unwrap().0);
        let attempts = state.db.collection::<Document>(ATTEMPTS);
        let send = async {
            upstream
                .send(Ok(bytes::Bytes::copy_from_slice(prefix.as_bytes())))
                .await
                .unwrap();
            if !enforced {
                let first = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                assert!(std::str::from_utf8(&first).unwrap().contains("first"));
                assert_eq!(
                    attempts
                        .count_documents(doc! {"state":"dispatched","output_possible":true})
                        .await
                        .unwrap(),
                    1
                );
            }
            if complete {
                upstream
                    .send(Ok(bytes::Bytes::copy_from_slice(end.as_bytes())))
                    .await
                    .unwrap();
            }
            upstream
                .send(Err(std::io::ErrorKind::ConnectionReset.into()))
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(consume(&ctx, &plan, accepted, Some(&tx)), send);
        drop(tx);
        let mut rest = String::new();
        while let Some(frame) = rx.recv().await {
            rest.push_str(std::str::from_utf8(&frame.unwrap()).unwrap());
        }
        if complete {
            result.unwrap();
            assert_eq!(rest.matches("first").count(), usize::from(enforced));
            assert!(rest.contains(if reason == "refusal" {
                "content_filter"
            } else {
                "stop"
            }));
            assert_eq!(rest.matches("[DONE]").count(), 1);
            assert_eq!(rest.matches("\"total_tokens\":13").count(), 1);
            assert_eq!(
                attempts
                    .count_documents(doc! {"state":"evidence_saved"})
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(
                state
                    .db
                    .collection::<Document>("usage_meter")
                    .count_documents(doc! {"model_tariff.evidence_digest":{"$type":"string"}})
                    .await
                    .unwrap(),
                1
            );
        } else {
            assert!(result.is_err());
            assert!(rest.is_empty());
            assert_eq!(
                attempts
                    .count_documents(doc! {"state":"pending_review","output_possible":!enforced})
                    .await
                    .unwrap(),
                1
            );
        }
        server.verify().await;
        state.db.drop().await.unwrap();
    }
}
