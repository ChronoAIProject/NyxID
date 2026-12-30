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
    let mut initial = usage();
    initial["cache_read_input_tokens"] = Value::Null;
    initial["cache_creation_input_tokens"] = Value::Null;
    let zero = decode(&initial, &update).unwrap();
    assert_eq!((zero.cache_read, zero.cache_write), (Some(0), Some(0)));
    assert!(plan.tariff.usage(&zero).is_ok());
    let replaced = decode(&initial, &start).unwrap();
    assert_eq!(
        (replaced.cache_read, replaced.cache_write),
        (Some(2), Some(5))
    );
    let mut conflicting = start.clone();
    conflicting["cache_creation_input_tokens"] = Value::Null;
    assert!(
        plan.tariff
            .usage(&decode(&conflicting, &update).unwrap())
            .is_err()
    );
    initial["input_tokens"] = Value::Null;
    assert!(decode(&initial, &update).is_err());
    assert!(decode(&initial, &start).is_ok());
    for key in ["cache_read_input_tokens", "cache_creation_input_tokens"] {
        let mut absent = start.clone();
        absent.as_object_mut().unwrap().remove(key);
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
fn claude_checkpoint_requires_consistent_usage() {
    let (mut plan, _) = configuration(Native::Claude, false);
    contract_tests::upgrade(&mut plan, "claude-sonnet-5-6");
    let mut initial = usage();
    initial["cache_read_input_tokens"] = Value::Null;
    initial["cache_creation_input_tokens"] = Value::Null;
    for (start, end, thinking) in [(3, 3, 4), (3, 6, 4), (5, 3, 4)] {
        initial["output_tokens"] = json!(start);
        initial["output_tokens_details"] = json!({"thinking_tokens":thinking});
        let mut decoder =
            stream::Decoder::new(Native::Claude).with_contract(&plan.tariff.tariff().contract);
        for event in [
            json!({"type":"message_start","message":{"usage":initial}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":end}}),
            json!({"type":"message_stop"}),
        ] {
            if decoder
                .push(format!("data: {event}\n\n").as_bytes())
                .is_err()
            {
                break;
            }
        }
        assert!(decoder.checkpoint().is_none());
        assert!(decoder.finish(true, "test").is_err());
    }
}

#[tokio::test]
async fn claude_checkpoint_recovery_skips_contradictory_usage() {
    funded_claude_recovery(None).await;
}

#[tokio::test]
async fn claude_checkpoint_recovery_preserves_an_earlier_valid_report() {
    for same_chunk in [false, true] {
        funded_claude_recovery(Some(same_chunk)).await;
    }
}

async fn funded_claude_recovery(prior_in_same_chunk: Option<bool>) {
    let prior = prior_in_same_chunk.is_some();
    test_utils::init_test_audit_chain_hmac_key();
    let (state, mut plan, mut request) = setup("claude-sonnet-5-6", false).await;
    let db = &state.db;
    let server = MockServer::start().await;
    let config = fund_plan(&state, &mut plan, &server).await;
    let billing = BillingService::new(db.clone(), Arc::new(config));
    let runtime = Runtime::mocked(&server.uri());
    let mut ctx = context(&state, &runtime, &Allowed);
    ctx.billing = &billing;
    request.streaming = true;
    request.body["stream"] = json!(true);
    let mut body = message("end_turn", json!([{"type":"text","text":"answer"}]));
    body["usage"]["cache_read_input_tokens"] = Value::Null;
    body["usage"]["cache_creation_input_tokens"] = Value::Null;
    body["usage"]["output_tokens_details"] = json!({"thinking_tokens":if prior {2} else {4}});
    serve(&server, &body, true).await;
    let mut accepted = dispatch(&ctx, &plan, &request).await.unwrap();
    let id = accepted
        .metered
        .route
        .as_ref()
        .unwrap()
        .billing_request_id
        .clone();
    if let Some(same_chunk) = prior_in_same_chunk {
        let frames = stream_message(&body);
        let (start, stop) = frames.split_at(frames.rfind("data: ").unwrap());
        let bad = json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},
            "usage":{"output_tokens":3,"output_tokens_details":{"thinking_tokens":4}}});
        let tail = format!("data: {bad}\n\n{stop}");
        let frames = if same_chunk {
            vec![format!("{start}{tail}")]
        } else {
            vec![start.to_owned(), tail]
        };
        let chunks = frames
            .into_iter()
            .map(|s| Ok::<_, std::io::Error>(bytes::Bytes::from(s)));
        accepted.response =
            http::Response::new(reqwest::Body::wrap_stream(tokio_stream::iter(chunks))).into();
    }
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    assert!(consume(&ctx, &plan, accepted, Some(&tx)).await.is_err());
    let attempts = db.collection::<Document>(ATTEMPTS);
    let meters = db.collection::<Document>("usage_meter");
    assert_eq!(
        attempts
            .count_documents(doc! {"_id":&id,"state":"pending_review",
            "reason":"missing_or_invalid_final_evidence"})
            .await
            .unwrap(),
        1
    );
    let components = plan.tariff.tariff().components.len() as u64;
    assert_eq!(
        meters
            .count_documents(doc! {"billing_request_id":&id,
            "funding":{"$type":"object"},"forwarded":true,"released":false,"quantity":null})
            .await
            .unwrap(),
        components
    );
    let checkpoints = meters
        .count_documents(doc! {"usage_checkpoint.model_charges":{"$type":"object"}})
        .await
        .unwrap();
    // The normal resolution sweep attempts checkpoint recovery before reviewing the hold.
    billing::model_resolution::sweep(db).await.unwrap();
    let attempt = attempts
        .find_one(doc! {"_id":&id,"last_review_at":{"$exists":true}})
        .await
        .unwrap()
        .unwrap();
    if prior {
        assert_eq!(attempt.get_str("state"), Ok("evidence_saved"));
        let recovered = doc! {
            "usage_checkpoint.recovered":true,
            "model_tariff.evidence.native_usage.reasoning":2,
            "model_tariff.evidence.native_usage.output":3,
        };
        assert_eq!(meters.count_documents(recovered).await.unwrap(), 1);
    } else {
        // This fixture's hold is within the normal daily write-off budget.
        assert_eq!(attempt.get_str("state"), Ok("written_off"));
        assert_eq!(
            meters
                .count_documents(doc! {"quantity":null,"model_tariff.evidence":null,
                "pending_platform_usage":null,"usage_checkpoint.recovered":{"$ne":true}})
                .await
                .unwrap(),
            components
        );
        assert_eq!(
            db.collection::<Document>("billing_ledger")
                .count_documents(doc! {"movement":"usage_settled"})
                .await
                .unwrap(),
            0
        );
    }
    assert_eq!(checkpoints, u64::from(prior));
    assert_eq!(
        billing::usage_checkpoint::recover_request(db, &id, None)
            .await
            .unwrap(),
        0
    );
    state.db.drop().await.unwrap();
}

#[test]
fn claude_message_stop_is_independent_of_chunk_boundaries() {
    let (mut plan, _) = configuration(Native::Claude, true);
    contract_tests::upgrade(&mut plan, "claude-sonnet-5-6");
    let decoder =
        || stream::Decoder::new(Native::Claude).with_contract(&plan.tariff.tariff().contract);
    let body = message("end_turn", json!([{"type":"text","text":"café"}]));
    let frames = stream_message(&body);
    let mut incomplete = decoder();
    incomplete
        .push(&frames.as_bytes()[..frames.rfind("data: ").unwrap()])
        .unwrap();
    assert!(incomplete.finish(true, "test").is_err());
    for tail in [&b": partial"[..], b"data: {}\n\n", b"data: \xff\n\n"] {
        let wire = [frames.as_bytes(), tail].concat();
        for cut in 0..=wire.len() {
            let mut d = decoder();
            let mut text = d.push(&wire[..cut]).unwrap();
            text.extend(d.push(&wire[cut..]).unwrap());
            let (out, evidence) = d.finish(true, "test").unwrap();
            assert_eq!(text.concat(), "café");
            assert_eq!(out.unwrap().text, "café");
            assert_eq!(evidence.output, Some(3));
        }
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

#[test]
fn claude_tool_results_omit_blank_text_before_hashing() {
    for v2 in [false, true] {
        let (mut plan, mut request) = configuration(Native::Claude, true);
        if v2 {
            contract_tests::upgrade(&mut plan, "claude-sonnet-5-6");
        }
        request.body["model"] = json!(plan.model.public_id);
        request.body["messages"] = json!([
            {"role":"user","content":"check"},
            {"role":"assistant","content":null,"tool_calls":[
                {"id":"call_a","type":"function","function":{"name":"check","arguments":"{}"}},
                {"id":"call_b","type":"function","function":{"name":"check","arguments":"{}"}}
            ]},
            {"role":"tool","tool_call_id":"call_a","content":[
                {"type":"text","text":"\n\n"},{"type":"text","text":" one "},{"type":"text","text":""},
                {"type":"text","text":"two"}]},
            {"role":"tool","tool_call_id":"call_b","content":[
                {"type":"text","text":""},{"type":"text","text":" \t\n"}]}
        ]);
        let prepare = |req: &Request| {
            adapters::prepare(&plan.model, &plan.routes[0], plan.tariff.tariff(), req).unwrap()
        };
        let actual = prepare(&request);
        let kept = json!([{"type":"text","text":" one "},{"type":"text","text":"two"}]);
        assert_eq!(
            actual.body["messages"][2]["content"],
            json!([
                {"type":"tool_result","tool_use_id":"call_a","content":kept},
                {"type":"tool_result","tool_use_id":"call_b"}
            ])
        );
        request.body["messages"][2]["content"] = kept;
        request.body["messages"][3]["content"] = json!("\n\n");
        let cleaned = prepare(&request);
        assert_eq!(actual.body, cleaned.body);
        assert_eq!(actual.claude_prefix, cleaned.claude_prefix);
    }
}

#[test]
fn claude_earlier_unsigned_arguments_use_translated_numbers() {
    let (mut plan, mut req) = configuration(Native::Claude, true);
    contract_tests::upgrade(&mut plan, "claude-sonnet-5-6");
    req.body["model"] = json!(plan.model.public_id);
    let mut prepare = |args: &str| {
        req.body["messages"] = json!([
            {"role":"user","content":"check"},
            {"role":"assistant","content":null,"tool_calls":[
                {"id":"call_a","type":"function","function":{"name":"check","arguments":args}}
            ]},
            {"role":"tool","tool_call_id":"call_a","content":"ok"}
        ]);
        let prepared =
            adapters::prepare(&plan.model, &plan.routes[0], plan.tariff.tariff(), &req).unwrap();
        (
            serde_json::to_vec(&prepared.body).unwrap(),
            prepared.claude_prefix.unwrap(),
        )
    };
    let original = prepare(r#"{"a":1.0,"b":2}"#);
    assert_eq!(original, prepare(r#"{"a":1e0,"b":2}"#));
    let integer = prepare(r#"{"a":1,"b":2}"#);
    assert_ne!(original.0, integer.0);
    assert_ne!(original.1, integer.1);
    let reordered = prepare(r#"{"b":2,"a":1.0}"#);
    assert_ne!(original.0, reordered.0);
    assert_eq!(original.1, reordered.1);
}

#[test]
fn claude_replay_sorts_nested_keys_and_preserves_arrays_and_number_text() {
    let (mut plan, mut req) = configuration(Native::Claude, false);
    contract_tests::upgrade(&mut plan, "claude-sonnet-5-6");
    req.body["model"] = json!(plan.model.public_id);
    let tariff = plan.tariff.tariff();
    let route = &plan.routes[0];
    let first = adapters::prepare(&plan.model, route, tariff, &req).unwrap();
    let reply = message(
        "tool_use",
        json!([
            {"type":"thinking","thinking":"private","signature":"signed"},
            {"type":"tool_use","id":"native","name":"check","input":{"a":[{"x":1.0,"y":2},3],"b":true}}
        ]),
    );
    let mut out =
        adapters::output_contract(Native::Claude, &reply, "turn", &tariff.contract).unwrap();
    let mut saved = signatures::Signatures::default();
    out.claude_turn
        .take()
        .unwrap()
        .bind(first.claude_prefix.unwrap(), &mut saved)
        .unwrap();
    req.body["messages"].as_array_mut().unwrap().extend([
        json!({"role":"assistant","content":null,"tool_calls":out.calls}),
        json!({"role":"tool","tool_call_id":out.calls[0]["id"],"content":"ok"}),
    ]);
    let prepare = |req: &Request| {
        adapters::prepare_with_signatures(&plan.model, route, tariff, req, &saved).unwrap()
    };
    let original = prepare(&req);
    assert_eq!(original.body["messages"][1]["content"], reply["content"]);
    for (args, matches) in [
        (r#"{"b":true, "a":[{"y":2,"x":1.0},3]}"#, true),
        (r#"{"a":[3,{"x":1.0,"y":2}],"b":true}"#, false),
        (r#"{"a":[{"x":1,"y":2},3],"b":true}"#, false),
        (r#"{"a":[{"x":1.00,"y":2},3],"b":true}"#, false),
        (r#"{"a":[{"x":1e0,"y":2},3],"b":true}"#, false),
    ] {
        req.body["messages"][1]["tool_calls"][0]["function"]["arguments"] = json!(args);
        let prepared = prepare(&req);
        assert_eq!(
            prepared.body["messages"][1]["content"][0]["type"] == "thinking",
            matches,
            "{args}"
        );
        assert_eq!(
            prepared.body["messages"][2]["content"][0]["tool_use_id"] == "native",
            matches
        );
        assert_eq!(prepared.claude_prefix == original.claude_prefix, matches);
    }
}

#[test]
fn blank_text_beside_a_call_is_omitted_before_hashing_without_a_record() {
    for (vertex, v2) in [(true, true), (false, true), (true, false), (false, false)] {
        let (mut plan, mut request) = configuration(Native::Claude, vertex);
        if v2 {
            contract_tests::upgrade(&mut plan, "claude-haiku-5-5");
        }
        request.body["model"] = json!(plan.model.public_id);
        request.body["messages"] = json!([
            {"role":"user","content":""},
            {"role":"assistant","content":"","tool_calls":[
                {"id":"call_a","type":"function","function":{"name":"check","arguments":"{}"}}
            ]},
            {"role":"tool","tool_call_id":"call_a","content":"ok"}
        ]);
        let prepare = |body| {
            let request = Request::parse(&http::Method::POST, "chat/completions", body).unwrap();
            adapters::prepare(&plan.model, &plan.routes[0], plan.tariff.tariff(), &request).unwrap()
        };
        let empty = prepare(request.body.clone());
        let messages = &empty.body["messages"];
        assert_eq!(messages[0]["content"], json!([{"type":"text","text":""}]));
        assert_eq!(
            messages[1]["content"],
            json!([{"type":"tool_use","id":"call_a","name":"check","input":{}}])
        );
        assert_eq!(messages[2]["content"][0]["tool_use_id"], "call_a");
        request.body["messages"][1]["content"] = Value::Null;
        let omitted = prepare(request.body.clone());
        assert_eq!(empty.claude_prefix.is_some(), v2);
        assert!(empty.claude_prefix == omitted.claude_prefix);
        request.body["messages"][1]["content"] = json!("\n\n");
        let blank = prepare(request.body.clone());
        assert_eq!(blank.body["messages"], *messages);
        assert!(blank.claude_prefix == omitted.claude_prefix);
        request.body["messages"][0]["content"] = json!("\n\n");
        request.body["messages"][1]["content"] = json!([
            {"type":"text","text":""}, {"type":"text","text":" \n\t"}, {"type":"text","text":" ok \n"}
        ]);
        let mixed = prepare(request.body.clone());
        assert_eq!(
            mixed.body["messages"][0]["content"],
            json!([{"type":"text","text":"\n\n"}])
        );
        let parts = mixed.body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["text"], " ok \n");
        assert_eq!(parts[1]["type"], "tool_use");
        let only_blank = json!([{"type":"text","text":""},{"type":"text","text":" \n"}]);
        request.body["messages"][0]["content"] = only_blank.clone();
        assert_eq!(
            prepare(request.body).body["messages"][0]["content"],
            only_blank
        );
    }
}

#[test]
fn claude_unclosed_tool_block_is_incomplete_even_without_deltas() {
    for v2 in [false, true] {
        let (mut plan, _) = configuration(Native::Claude, false);
        if v2 {
            contract_tests::upgrade(&mut plan, "claude-sonnet-5-6");
        }
        for closed in [false, true] {
            let mut decoder =
                stream::Decoder::new(Native::Claude).with_contract(&plan.tariff.tariff().contract);
            let mut frames = vec![
                json!({"type":"message_start","message":{"usage":usage()}}),
                json!({"type":"content_block_start","index":0,
                       "content_block":{"type":"tool_use","id":"native","name":"check","input":{}}}),
            ];
            if closed {
                frames.push(json!({"type":"content_block_stop","index":0}));
            }
            frames.extend([
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":3}}),
                json!({"type":"message_stop"}),
            ]);
            for frame in frames {
                decoder
                    .push(format!("data: {frame}\n\n").as_bytes())
                    .unwrap();
            }
            let (output, evidence) = decoder.finish(true, "test").unwrap();
            assert_eq!(evidence.output, Some(3));
            if closed {
                assert_eq!(output.unwrap().calls[0]["function"]["arguments"], "{}");
            } else {
                assert!(output.is_err());
            }
        }
    }
}

#[tokio::test]
async fn claude_unclosed_tool_block_withholds_calls_and_retains_final_usage() {
    let (state, plan, mut request) = setup("claude-sonnet-5-6", false).await;
    request.streaming = true;
    request.body["stream"] = json!(true);
    request.body["tools"] = json!([{"type":"function","function":{"name":"check"}}]);
    let body = message(
        "tool_use",
        json!([
            {"type":"thinking","thinking":"private","signature":"signed"},
            {"type":"tool_use","name":"check","id":"native","input":{"city":"Oslo"}}
        ]),
    );
    let server = MockServer::start().await;
    let stop = json!({"type":"content_block_stop","index":1});
    let frames = stream_message(&body).replace(&format!("data: {stop}\n\n"), "");
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(frames, "text/event-stream"))
        .expect(1)
        .mount(&server)
        .await;
    let runtime = Runtime::mocked(&server.uri());
    let ctx = context(&state, &runtime, &Allowed);
    let accepted = dispatch(&ctx, &plan, &request).await.unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let result = consume(&ctx, &plan, accepted, Some(&tx)).await;
    drop(tx);
    assert!(
        matches!(result, Err(AppError::BillingProviderUnavailable(reason)) if reason == "model_response_unavailable")
    );
    assert!(rx.recv().await.is_none());
    assert_eq!(
        state
            .db
            .collection::<Document>(SIGNATURES)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        state
            .db
            .collection::<Document>(ATTEMPTS)
            .count_documents(doc! {"state":"evidence_saved"})
            .await
            .unwrap(),
        1
    );
    let evidence = doc! {
        "model_tariff.evidence.native_usage.input":8,
        "model_tariff.evidence.native_usage.output":3,
    };
    assert_eq!(
        state
            .db
            .collection::<Document>("usage_meter")
            .count_documents(evidence)
            .await
            .unwrap(),
        1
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
    for (streaming, blank) in [(false, false), (true, false), (false, true), (true, true)] {
        let (reply, expected, visible) = if blank {
            (
                json!([parts[2], {"type":"text","text":"\n\n"}, parts[4], parts[6]]),
                json!([parts[2], parts[4], parts[6]]),
                "\n\n",
            )
        } else {
            (parts.clone(), parts.clone(), "Checking both.")
        };
        let (state, plan, mut request) = setup("claude-sonnet-5-6", streaming).await;
        request.streaming = streaming;
        request.body["stream"] = json!(streaming);
        request.body["tools"] = json!([{"type":"function","function":{"name":"check"}}]);
        let server = MockServer::start().await;
        token_mock(&server).await;
        serve(&server, &message("tool_use", reply), streaming).await;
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
        assert_eq!(assistant["content"], visible);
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
        if blank {
            let turn: Value = serde_json::from_str(stored).unwrap();
            assert_eq!(turn[1]["blocks"][1], json!({"Text":2}));
        }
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
        assert!(wire["messages"][1]["content"] == expected);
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
        let second_expected = json!([second_parts[0], second_parts[2]]);
        assert!(legacy.body["messages"][3]["content"] == second_expected);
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
        assert!(messages[1]["content"] == expected && messages[2]["content"] == *results);
        assert!(messages[3]["content"] == second_expected);
        assert!(messages[4]["content"][0]["tool_use_id"] == "private-c");
        for pointer in [
            "/messages/0/content",
            "/messages/1/content",
            "/messages/1/tool_calls/1/function/name",
            "/tools/0/function/name",
        ] {
            let mut changed = next.clone();
            *changed.pointer_mut(pointer).unwrap() = if blank && pointer == "/messages/1/content" {
                json!("  ")
            } else {
                json!("changed")
            };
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
async fn vertex_claude_stream_accepts_only_a_single_json_refusal_and_omits_details() {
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
    let refusal = |code: u16, status: &str| {
        let mut body = list.clone();
        body[0]["error"]["code"] = json!(code);
        body[0]["error"]["status"] = json!(status);
        body
    };
    let json = "application/json";
    for (http_status, streaming, mime, body, valid) in [
        (404, false, json, denial.clone(), true),
        (404, true, json, denial.clone(), true),
        (
            404,
            true,
            "application/json; charset=utf-8",
            list.clone(),
            true,
        ),
        (401, true, json, refusal(401, "UNAUTHENTICATED"), true),
        (403, true, json, refusal(403, "PERMISSION_DENIED"), true),
        (429, true, json, refusal(429, "RESOURCE_EXHAUSTED"), true),
        (429, false, json, refusal(429, "RESOURCE_EXHAUSTED"), false),
        (429, true, json, refusal(429, "PERMISSION_DENIED"), false),
        (403, true, json, refusal(401, "PERMISSION_DENIED"), false),
        (500, true, json, refusal(500, "INTERNAL"), false),
        (404, false, json, list.clone(), false),
        (404, true, "text/event-stream", list.clone(), false),
        (404, true, json, json!([]), false),
        (404, true, json, json!([denial, denial]), false),
        (404, true, json, json!([list]), false),
        (404, true, json, json!([bad_details]), false),
        (404, true, json, json!([extra]), false),
    ] {
        request.streaming = streaming;
        request.body["stream"] = json!(streaming);
        let mock = Mock::given(method("POST"))
            .and(path_regex("^/v1/"))
            .respond_with(ResponseTemplate::new(http_status).set_body_raw(body.to_string(), mime))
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
            match http_status {
                404 => assert!(matches!(error, AppError::NotFound(_))),
                403 => assert!(matches!(error, AppError::Forbidden(_))),
                401 | 429 => assert!(matches!(error, AppError::ServicePoolCoolingDown)),
                _ => unreachable!(),
            }
            assert_eq!(row.get_str("state").unwrap(), "zero_consumption");
            let envelope = body.get(0).unwrap_or(&body);
            assert_eq!(
                row.get_document("provider_refusal").unwrap(),
                &doc! {"status":envelope["error"]["status"].as_str().unwrap()}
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
async fn refusal_lists_require_the_vertex_claude_transport_and_unique_keys() {
    for (native, vertex) in [
        (Native::Claude, true),
        (Native::Claude, false),
        (Native::Gemini, true),
        (Native::GptOss, true),
        (Native::Responses, false),
    ] {
        let (plan, _) = configuration(native, vertex);
        for (raw, valid) in [
            (
                r#"[{"error":{"code":429,"status":"RESOURCE_EXHAUSTED"}}]"#,
                true,
            ),
            (
                r#"[{"error":{"code":429,"code":429,"status":"RESOURCE_EXHAUSTED"}}]"#,
                false,
            ),
            (
                r#"[{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","details":{}}}]"#,
                false,
            ),
            (
                r#"[{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","other":1}}]"#,
                false,
            ),
        ] {
            let response = http::Response::builder()
                .status(429)
                .header("content-type", "application/json")
                .body(reqwest::Body::from(raw))
                .unwrap();
            let result = refusal::read(response.into(), &plan.routes[0], native, false, true).await;
            assert_eq!(
                result.zero_consumption,
                valid && vertex && native == Native::Claude
            );
        }
    }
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
async fn claude_stream_finishes_at_message_stop_and_rejects_unknown_stops_after_text() {
    use tokio::sync::mpsc;
    use tokio_stream::wrappers::ReceiverStream;

    assert!(!claude::enforces_schema(
        &json!({"tools":[{"input_schema":{}},{"strict":false}]})
    ));
    for (reason, enforced, reset) in [
        ("refusal", false, true),
        ("end_turn", false, false),
        ("end_turn", true, false),
        ("oversize", false, false),
        ("future_stop", false, false),
        ("interrupted", false, true),
        ("interrupted", true, true),
    ] {
        let (state, plan, mut request) = setup("claude-sonnet-5-6", false).await;
        request.streaming = true;
        request.body["stream"] = json!(true);
        let server = MockServer::start().await;
        let stop = if reason == "oversize" {
            "end_turn"
        } else {
            reason
        };
        let body = message(stop, json!([{"type":"text","text":"first"}]));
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
            if reason != "interrupted" {
                let mut chunk = end.as_bytes().to_vec();
                if !enforced && stop == "end_turn" {
                    let limit = plan.tariff.tariff().bounds.max_response_bytes as usize;
                    let comment = format!(": {}\n\n", " ".repeat(limit));
                    chunk = if reason == "oversize" {
                        format!("{comment}{end}").into_bytes()
                    } else {
                        format!("{end}{comment}").into_bytes()
                    };
                }
                upstream.send(Ok(bytes::Bytes::from(chunk))).await.unwrap();
            }
            if reset {
                upstream
                    .send(Err(std::io::ErrorKind::ConnectionReset.into()))
                    .await
                    .unwrap();
            }
        };
        // Keep the sender alive past message_stop to detect any extra read.
        let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(consume(&ctx, &plan, accepted, Some(&tx)), send)
        })
        .await
        .expect("Claude stream must finish without waiting for EOF");
        drop(upstream);
        drop(tx);
        let mut rest = String::new();
        while let Some(frame) = rx.recv().await {
            rest.push_str(std::str::from_utf8(&frame.unwrap()).unwrap());
        }
        if matches!(reason, "end_turn" | "refusal") {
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
            assert!(
                matches!(result, Err(AppError::BillingProviderUnavailable(reason)) if reason == "model_usage_pending")
            );
            assert!(rest.is_empty());
            assert_eq!(
                state
                    .db
                    .collection::<Document>("usage_meter")
                    .count_documents(doc! {"model_tariff.evidence_digest":{"$type":"string"}})
                    .await
                    .unwrap(),
                0
            );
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
