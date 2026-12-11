use super::*;
use crate::models::gemini_call_signature::COLLECTION_NAME;

fn reply() -> Value {
    serde_json::from_str(include_str!("../fixtures/gemini-signed-calls.json")).unwrap()
}

fn stream_reply() -> String {
    let mut final_frame = reply();
    let parts = final_frame["candidates"][0]["content"]["parts"]
        .as_array_mut()
        .unwrap();
    let first_frame =
        json!({"candidates":[{"content":{"parts":parts.drain(..2).collect::<Vec<_>>()}}]});
    format!("data: {first_frame}\n\ndata: {final_frame}\n\n")
}

#[test]
fn gemini_signed_calls_decode_privately_in_json_and_split_stream_frames() {
    let (mut plan, _) = configuration(Native::Gemini, true);
    let body = reply();
    let legacy = &plan.tariff.tariff().contract;
    assert!(adapters::output_contract(Native::Gemini, &body, "req", legacy).is_err());
    let mut legacy_call = body.clone();
    legacy_call["candidates"][0]["content"]["parts"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    let output = adapters::output_contract(Native::Gemini, &legacy_call, "req", legacy).unwrap();
    assert!(output.signatures.get("call_req_0") == Some("opaque-call-fixture"));
    contract_tests::upgrade(&mut plan, "gemini-4-carbon");
    let contract = &plan.tariff.tariff().contract;
    let out = adapters::output_contract(Native::Gemini, &body, "req", contract).unwrap();
    let mut decoder = stream::Decoder::new(Native::Gemini).with_contract(contract);
    let mut texts = Vec::new();
    for chunk in stream_reply().as_bytes().chunks(13) {
        texts.extend(decoder.push(chunk).unwrap());
    }
    assert_eq!(texts, ["Checking."]);
    let (streamed, usage) = decoder.finish(true, "req").unwrap();
    assert_eq!(usage.total, Some(12));
    for output in [out, streamed.unwrap()] {
        assert_eq!(output.finish, "tool_calls");
        assert_eq!(output.calls.len(), 2);
        assert_eq!(output.calls[0]["id"], "call_req_0");
        assert_eq!(output.calls[1]["id"], "call_req_1");
        assert!(output.signatures.get("call_req_0") == Some("opaque-call-fixture"));
        assert!(output.signatures.get("call_req_1").is_none());
        let public = adapters::public_json(output, &plan.model.public_id, "req", Value::Null);
        assert!(!public.to_string().contains("fixture"));
        assert!(!public.to_string().contains("Signature"));
    }
}

fn follow_up(model: &str, calls: &Value) -> Value {
    json!({"model":model, "max_tokens":128,"messages":[
        {"role":"user","content":"Check the weather."},
        {"role":"assistant","content":"Checking.","tool_calls":calls},
        {"role":"tool","tool_call_id":calls[0]["id"],"content":"Clear"},
        {"role":"tool","tool_call_id":calls[1]["id"],"content":"Rain"}
    ]})
}

#[test]
fn client_supplied_gemini_signatures_are_refused() {
    let call = json!({"id":"one","type":"function","function":{"name":"weather","arguments":"{}"}});
    let mut other = call.clone();
    other["id"] = json!("two");
    let request = follow_up("nyxid/gemini-4-carbon", &json!([call, other]));
    for field in ["thoughtSignature", "thought_signature", "extra_content"] {
        for path in [
            "/messages/1",
            "/messages/1/tool_calls/0",
            "/messages/1/tool_calls/0/function",
        ] {
            let mut body = request.clone();
            body.pointer_mut(path).unwrap()[field] = json!("client-value");
            let err = Request::parse(&http::Method::POST, "chat/completions", body)
                .err()
                .unwrap();
            assert!(!err.to_string().contains("client-value"));
        }
    }
}

async fn mount_reply(server: &MockServer, streaming: bool) {
    let template = if streaming {
        ResponseTemplate::new(200).set_body_raw(stream_reply(), "text/event-stream")
    } else {
        ResponseTemplate::new(200).set_body_json(reply())
    };
    Mock::given(method("POST"))
        .and(path_regex("^/v1/.*"))
        .respond_with(template)
        .mount(server)
        .await;
}

#[tokio::test]
async fn gemini_signed_calls_round_trip_through_dispatch_on_both_transports() {
    for streaming in [false, true] {
        let (state, mut plan, mut request) = fixture(Native::Gemini, true).await;
        contract_tests::upgrade(&mut plan, "gemini-4-carbon");
        contract_tests::save(&state, &plan).await;
        request.body["model"] = json!(plan.model.public_id);
        request.streaming = streaming;
        request.body["stream"] = json!(streaming);
        let server = MockServer::start().await;
        token_mock(&server).await;
        mount_reply(&server, streaming).await;
        let runtime = Runtime::mocked(&server.uri());
        let ctx = context(&state, &runtime, &Allowed);
        let accepted = dispatch(&ctx, &plan, &request).await.unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let public = consume(&ctx, &plan, accepted, streaming.then_some(&tx))
            .await
            .unwrap();
        drop(tx);
        let calls = if streaming {
            let mut calls = Value::Null;
            while let Some(frame) = rx.recv().await {
                let frame = frame.unwrap();
                let text = std::str::from_utf8(&frame).unwrap();
                assert!(!text.contains("fixture") && !text.contains("Signature"));
                for line in text.lines().filter_map(|l| l.strip_prefix("data: ")) {
                    if line == "[DONE]" {
                        continue;
                    }
                    let chunk: Value = serde_json::from_str(line).unwrap();
                    if let Some(delta) = chunk.pointer("/choices/0/delta/tool_calls") {
                        calls = delta.clone();
                        for call in calls.as_array_mut().unwrap() {
                            call.as_object_mut().unwrap().remove("index");
                        }
                    }
                }
            }
            calls
        } else {
            assert!(!public.to_string().contains("fixture"));
            public["choices"][0]["message"]["tool_calls"].clone()
        };

        let rows = state.db.collection::<Document>(COLLECTION_NAME);
        let row = rows.find_one(doc! {}).await.unwrap().unwrap();
        assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 1);
        assert_eq!(
            row.get_str("call_id").unwrap(),
            calls[0]["id"].as_str().unwrap()
        );
        assert!(
            !row.get_binary_generic("signature_encrypted")
                .unwrap()
                .windows(19)
                .any(|s| s == b"opaque-call-fixture")
        );
        let remaining = row.get_datetime("expires_at").unwrap().to_chrono() - Utc::now();
        assert!((chrono::Duration::minutes(59)..=chrono::Duration::hours(1)).contains(&remaining));
        let indexes: Vec<_> = rows
            .list_indexes()
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert!(indexes.iter().any(
            |i| i.keys == doc! {"user_id":1,"public_model":1,"call_id":1}
                && i.options.as_ref().unwrap().unique == Some(true)
        ));
        assert!(indexes.iter().any(|i| i.keys == doc! {"expires_at":1}
            && i.options.as_ref().unwrap().expire_after == Some(Duration::ZERO)));

        let next = Request::parse(
            &http::Method::POST,
            "chat/completions",
            follow_up(&plan.model.public_id, &calls),
        )
        .unwrap();
        server.reset().await;
        token_mock(&server).await;
        let mut second_step = reply();
        second_step["candidates"][0]["content"]["parts"] = json!([{
            "functionCall":{"name":"summary","args":{}},"thoughtSignature":"second-step-fixture"
        }]);
        Mock::given(method("POST"))
            .and(path_regex("^/v1/.*"))
            .respond_with(ResponseTemplate::new(200).set_body_json(second_step))
            .mount(&server)
            .await;
        let mut next_ctx = context(&state, &runtime, &Allowed);
        let accepted = dispatch(&next_ctx, &plan, &next).await.unwrap();
        let second = consume(&next_ctx, &plan, accepted, None).await.unwrap();
        let requests = server.received_requests().await.unwrap();
        let wire: Value = requests
            .iter()
            .find(|r| r.url.path().starts_with("/v1/"))
            .unwrap()
            .body_json()
            .unwrap();
        let parts = &wire["contents"][1]["parts"];
        assert!(parts[0].get("thoughtSignature").is_none());
        assert_eq!(parts[1]["functionCall"]["args"]["city"], "Oslo");
        assert_eq!(parts[1]["thoughtSignature"], "opaque-call-fixture");
        assert!(parts[2].get("thoughtSignature").is_none());
        assert_eq!(wire["contents"][2]["parts"].as_array().unwrap().len(), 2);
        let message = &second["choices"][0]["message"];
        let mut history = next.body.clone();
        history["messages"].as_array_mut().unwrap().extend([
            message.clone(),
            json!({"role":"tool","tool_call_id":message["tool_calls"][0]["id"],"content":"done"}),
        ]);
        let third = Request::parse(&http::Method::POST, "chat/completions", history).unwrap();
        let third_ctx = context(&state, &runtime, &Allowed);
        let accepted = dispatch(&third_ctx, &plan, &third).await.unwrap();
        consume(&third_ctx, &plan, accepted, None).await.unwrap();
        let requests = server.received_requests().await.unwrap();
        let wire: Value = requests.last().unwrap().body_json().unwrap();
        assert_eq!(
            wire["contents"][1]["parts"][1]["thoughtSignature"],
            "opaque-call-fixture"
        );
        assert_eq!(
            wire["contents"][3]["parts"][0]["thoughtSignature"],
            "second-step-fixture"
        );
        let id = calls[0]["id"].as_str().unwrap();
        next_ctx.actor = "another-person";
        assert!(
            signatures::load(&next_ctx, &plan, &next)
                .await
                .unwrap()
                .get(id)
                .is_none()
        );
        next_ctx.actor = ctx.actor;
        contract_tests::upgrade(&mut plan, "gemini-4-neon");
        assert!(
            signatures::load(&next_ctx, &plan, &next)
                .await
                .unwrap()
                .get(id)
                .is_none()
        );
        contract_tests::upgrade(&mut plan, "gemini-4-carbon");
        rows.update_one(
            doc! {"call_id":id},
            doc! {"$set":{"expires_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
        assert!(
            signatures::load(&next_ctx, &plan, &next)
                .await
                .unwrap()
                .get(id)
                .is_none()
        );
        state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn signature_write_failure_withholds_calls_and_settles_final_evidence() {
    for streaming in [false, true] {
        let (state, mut plan, mut request) = fixture(Native::Gemini, true).await;
        contract_tests::upgrade(&mut plan, "gemini-4-carbon");
        contract_tests::save(&state, &plan).await;
        request.streaming = streaming;
        request.body["model"] = json!(plan.model.public_id);
        request.body["stream"] = json!(streaming);
        let server = MockServer::start().await;
        token_mock(&server).await;
        mount_reply(&server, streaming).await;
        let runtime = Runtime::mocked(&server.uri());
        let ctx = context(&state, &runtime, &Allowed);
        let accepted = dispatch(&ctx, &plan, &request).await.unwrap();
        state
            .db
            .run_command(
                doc! {"collMod":COLLECTION_NAME,"validator":{"reject_signature_write":true}},
            )
            .await
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let err = consume(&ctx, &plan, accepted, streaming.then_some(&tx))
            .await
            .unwrap_err();
        assert!(
            matches!(err, AppError::BillingProviderUnavailable(ref s) if s == "model_response_unavailable")
        );
        drop(tx);
        while let Some(frame) = rx.recv().await {
            let frame = frame.unwrap();
            let text = std::str::from_utf8(&frame).unwrap();
            assert!(!text.contains("tool_calls") && !text.contains("fixture"));
        }
        assert_eq!(
            state
                .db
                .collection::<Document>(COLLECTION_NAME)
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
        for component in &plan.tariff.tariff().components {
            let row = state
                .db
                .collection::<UsageMeterRow>("usage_meter")
                .find_one(doc! {"lago_metric_code": &component.lago_metric_code})
                .await
                .unwrap()
                .unwrap();
            assert!(row.quantity.is_some());
        }
        state.db.drop().await.unwrap();
    }
}
