use super::*;

pub(super) fn capture_warnings() -> (tempfile::NamedTempFile, tracing::subscriber::DefaultGuard) {
    let capture = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(capture.reopen().unwrap())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();
    (capture, guard)
}

#[tokio::test]
async fn vertex_billing_denial_is_private_and_exact() {
    let (capture, _guard) = capture_warnings();
    let (state, mut plan, mut request) = fixture(Native::Gemini, true).await;
    contract_tests::upgrade(&mut plan, "gemini-4-carbon");
    contract_tests::save(&state, &plan).await;
    request.body["model"] = json!(plan.model.public_id);
    let server = MockServer::start().await;
    token_mock(&server).await;
    let message = "Access requires an eligible paid billing account in a supported region, subject to our terms and policies.";
    let exact = json!({"error":{"status":"PERMISSION_DENIED","message":message}});
    let mut with_code = exact.clone();
    with_code["error"]["code"] = json!(403);
    let mut near_match = with_code.clone();
    near_match["error"]["message"] = json!(format!("{message} "));
    let mut usage = exact.clone();
    usage["usageMetadata"] = json!({"promptTokenCount":1});
    let mut conflicting = exact.clone();
    conflicting["error"]["code"] = json!(429);
    let mut unknown = exact.clone();
    unknown["error"]["message"] = json!("private-other-message");
    for (body, known, certified) in [
        (exact, true, true),
        (with_code, true, true),
        (near_match, false, true),
        (usage, true, false),
        (conflicting, true, false),
        (unknown, false, false),
    ] {
        let runtime = Runtime::mocked(&server.uri());
        let ctx = context(&state, &runtime, &Allowed);
        let mock = Mock::given(method("POST"))
            .and(path_regex(".*:generateContent$"))
            .respond_with(ResponseTemplate::new(403).set_body_json(body))
            .expect(1)
            .mount_as_scoped(&server)
            .await;
        let error = dispatch(&ctx, &plan, &request).await.err().unwrap();
        let expected_state = if certified {
            assert!(matches!(error, AppError::Forbidden(_)));
            assert_eq!(error.error_code(), 1002);
            assert!(
                error
                    .to_string()
                    .contains("The model provider refused access to this model.")
            );
            assert!(!error.to_string().contains("billing"));
            "zero_consumption"
        } else {
            assert!(matches!(error, AppError::BillingProviderUnavailable(_)));
            "pending_review"
        };
        assert_eq!(runtime.cooldowns.lock().await.len(), usize::from(certified));
        drop(mock);
        let row = state
            .db
            .collection::<Document>(ATTEMPTS)
            .find_one_and_delete(doc! {"state":expected_state})
            .await
            .unwrap()
            .unwrap();
        let mut expected = doc! {"status":"PERMISSION_DENIED"};
        if known {
            expected.insert("reason", "billing_account_ineligible");
        }
        assert_eq!(row.get_document("provider_refusal").unwrap(), &expected);
        let log = std::fs::read_to_string(capture.path()).unwrap();
        let event = log
            .lines()
            .find(|line| line.contains(row.get_str("_id").unwrap()))
            .unwrap();
        assert_eq!(event.contains("billing_account_ineligible"), known);
        assert!(!log.contains("eligible paid billing account"));
        assert!(!row.to_string().contains("eligible paid billing account"));
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn vertex_permission_refusal_records_only_codes_and_exhausts_as_forbidden() {
    let (capture, _guard) = capture_warnings();
    let (state, plan, mut request) = fixture(Native::Gemini, true).await;
    request.streaming = true;
    let server = MockServer::start().await;
    token_mock(&server).await;
    Mock::given(method("POST"))
        .and(path_regex(".*:streamGenerateContent$"))
        .respond_with(ResponseTemplate::new(403).insert_header("retry-after", "60").set_body_json(json!({"error":{
            "code":403, "status":"PERMISSION_DENIED", "message":"private-message",
            "details":[
                {"@type":"type.googleapis.com/google.rpc.DebugInfo","reason":"IGNORE_ME"},
                {"@type":"type.googleapis.com/google.rpc.ErrorInfo",
                 "reason":"IAM_PERMISSION_DENIED","domain":"iam.googleapis.com",
                 "metadata":{"permission":"private-permission","resource":"private-project"}},
                {"@type":"type.googleapis.com/google.rpc.ErrorInfo",
                 "reason":"BAD\nLINE","domain":"https://example.test/?token=private-url"}
            ]
        }})))
        .expect(1)
        .mount(&server)
        .await;
    let runtime = Runtime::mocked(&server.uri());
    let ctx = context(&state, &runtime, &Allowed);
    let error = dispatch(&ctx, &plan, &request).await.err().unwrap();
    assert!(matches!(error, AppError::Forbidden(_)));
    assert_eq!(error.status_code(), http::StatusCode::FORBIDDEN);
    assert_eq!(error.error_code(), 1002);
    // A fresh request with only a cooling route has no new permission refusal.
    assert!(matches!(
        dispatch(&ctx, &plan, &request).await,
        Err(AppError::ServicePoolCoolingDown)
    ));
    let row = state
        .db
        .collection::<Document>(ATTEMPTS)
        .find_one(doc! {"state":"zero_consumption"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.get_i32("provider_status").unwrap(), 403);
    assert_eq!(
        row.get_document("provider_refusal").unwrap(),
        &doc! {
            "status":"PERMISSION_DENIED",
            "error_info":[{"reason":"IAM_PERMISSION_DENIED","domain":"iam.googleapis.com"}]
        }
    );
    let log = std::fs::read_to_string(capture.path()).unwrap();
    let id = row.get_str("_id").unwrap();
    let mut events = log.lines().filter(|line| line.contains(id));
    let event = events.next().unwrap();
    assert!(events.next().is_none());
    for field in [
        "WARN",
        "platform_model_provider_refusal",
        &plan.model.public_id,
        &plan.routes[0].id,
        "provider_status=403",
        "PERMISSION_DENIED",
        "IAM_PERMISSION_DENIED",
        "iam.googleapis.com",
    ] {
        assert!(event.contains(field));
    }
    for private in [
        "private-",
        "IGNORE_ME",
        "BAD",
        "test-google-token",
        "Say hello",
        &plan.routes[0].credential_service_id,
        "credential_version",
    ] {
        assert!(!log.contains(private));
    }
    for private in [
        "private-",
        "PERMISSION_DENIED",
        "googleapis.com",
        &plan.routes[0].id,
    ] {
        assert!(!error.to_string().contains(private));
    }
    server.verify().await;
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn ambiguous_anthropic_refusal_keeps_codes_private_and_holds_pending() {
    let (capture, _guard) = capture_warnings();
    let (state, plan, request) = fixture(Native::Claude, false).await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(529).set_body_json(json!({
            "type":"error","error":{"type":"overloaded_error","code":"sk-private-value",
                "message":"private-message","metadata":{"code":"private-field"}}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let runtime = Runtime::mocked(&server.uri());
    let ctx = context(&state, &runtime, &Allowed);
    assert!(matches!(
        dispatch(&ctx, &plan, &request).await,
        Err(AppError::BillingProviderUnavailable(_))
    ));
    let row = state
        .db
        .collection::<Document>(ATTEMPTS)
        .find_one(doc! {"state":"pending_review"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.get_str("reason").unwrap(), "provider_refusal_ambiguous");
    assert_eq!(
        row.get_document("provider_refusal").unwrap(),
        &doc! {"type":"overloaded_error"}
    );
    let log = std::fs::read_to_string(capture.path()).unwrap();
    let mut events = log
        .lines()
        .filter(|line| line.contains(row.get_str("_id").unwrap()));
    let event = events.next().unwrap();
    assert!(events.next().is_none());
    for field in [
        "platform_model_usage_pending",
        &plan.routes[0].id,
        "provider_status=529",
        "overloaded_error",
    ] {
        assert!(event.contains(field));
    }
    let page = serde_json::to_string(&list_pending(&state.db, 20, None).await.unwrap()).unwrap();
    assert!(!page.contains("overloaded_error") && !page.contains(&plan.routes[0].id));
    assert!(!log.contains("private-"));
    server.verify().await;
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn review_transitions_emit_one_private_safe_warning_each() {
    let (capture, _guard) = capture_warnings();

    for (reason, status) in [
        ("transport_ambiguous", None),
        ("uncertified_provider_refusal", Some(429)),
        ("provider_refusal_ambiguous", Some(503)),
        ("invalid_content_type", Some(200)),
        ("missing_or_invalid_final_evidence", Some(200)),
        ("invalid_usage_contract", Some(200)),
        ("executor_lost", Some(200)),
    ] {
        let (state, plan, mut request) = fixture(Native::Responses, false).await;
        let db = &state.db;
        let streaming = reason == "missing_or_invalid_final_evidence";
        request.streaming = streaming;
        let server = MockServer::start().await;
        let endpoint = if let Some(status) = status {
            let reply = ResponseTemplate::new(status);
            let reply = match reason {
                "invalid_content_type" => reply.set_body_string("private-error-marker"),
                "invalid_usage_contract" => {
                    let mut body: Value =
                        serde_json::from_str(Native::Responses.fixture()).unwrap();
                    body["usage"]["input_tokens"] = json!(2048);
                    reply.set_body_json(body)
                }
                _ if streaming => reply.set_body_raw("data: {}\n\n", "text/event-stream"),
                _ => reply.set_body_json(json!({"error":"private-error-marker"})),
            };
            Mock::given(method("POST"))
                .respond_with(reply)
                .mount(&server)
                .await;
            server.uri()
        } else {
            // Close only after a byte has arrived, so this is not a connect refusal.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                use tokio::io::AsyncReadExt;
                let (mut socket, _) = listener.accept().await.unwrap();
                socket.read_exact(&mut [0]).await.unwrap();
            });
            format!("http://{addr}")
        };
        let runtime = Runtime::mocked(&endpoint);
        let ctx = context(&state, &runtime, &Allowed);
        let result = dispatch(&ctx, &plan, &request).await;
        let attempts = db.collection::<Document>(ATTEMPTS);
        match reason {
            "executor_lost" => {
                drop(result.unwrap());
                attempts
                    .update_one(
                        doc! {},
                        doc! {"$set":{"lease_until":bson::DateTime::from_millis(0)}},
                    )
                    .await
                    .unwrap();
                assert_eq!(recover(db).await.unwrap(), 1);
            }
            "missing_or_invalid_final_evidence" | "invalid_usage_contract" => {
                let (tx, _rx) = tokio::sync::mpsc::channel(4);
                assert!(
                    consume(&ctx, &plan, result.unwrap(), streaming.then_some(&tx))
                        .await
                        .is_err()
                );
            }
            _ => assert!(result.is_err()),
        }
        assert_eq!(recover(db).await.unwrap(), 0);
        let row = attempts
            .find_one(doc! {"state":"pending_review"})
            .await
            .unwrap()
            .unwrap();
        let id = row.get_str("_id").unwrap();
        assert_eq!(row.get_str("reason").unwrap(), reason);
        assert_eq!(row.get_str("public_model").unwrap(), "nyxid/gpt-5");
        assert_eq!(row.get_str("target_kind").unwrap(), "direct_provider");
        assert_eq!(row.get_str("provider").unwrap(), "openai");
        assert_eq!(row.get_bool("streaming").unwrap(), streaming);
        assert_eq!(row.get_i32("provider_status").ok(), status.map(i32::from));
        let log = std::fs::read_to_string(capture.path()).unwrap();
        let mut events = log.lines().filter(|line| line.contains(id));
        let event = events.next().unwrap();
        assert!(events.next().is_none());
        for field in [
            "WARN",
            "platform_model_usage_pending",
            reason,
            "nyxid/gpt-5",
            "direct_provider",
            "openai",
            &format!("streaming={streaming}"),
        ] {
            assert!(event.contains(field));
        }
        if let Some(status) = status {
            assert!(event.contains(&format!("provider_status={status}")));
        }
        let details = diagnostics(db)
            .await
            .unwrap()
            .remove(0)
            .technical_details
            .unwrap();
        assert!(details.contains(id) && details.contains(reason));
        let private = row.get_document("private_route").unwrap();
        let refused = status.is_some_and(|s| !(200..300).contains(&s));
        assert_eq!(event.contains(&plan.routes[0].id), refused);
        assert!(!details.contains(&plan.routes[0].id));
        for secret in [
            "test-direct-secret",
            "private-error-marker",
            &plan.routes[0].credential_service_id,
            private.get_str("credential_version").unwrap(),
            &ctx.request_id,
        ] {
            assert!(!log.contains(secret) && !details.contains(secret));
        }
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn review_details_count_all_reasons_and_bound_the_oldest_sample() {
    let db = test_utils::connect_transaction_test_database("model_review").await;
    ensure_indexes(&db).await.unwrap();
    let attempts = db.collection::<Document>(ATTEMPTS);
    let ids: Vec<_> = (0..105).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    let start = bson::DateTime::from_millis(1_700_000_000_000);
    let mut docs = Vec::new();
    for (index, id) in ids.iter().enumerate().rev() {
        let mut row = doc! {
            "_id":id,"state":"pending_review","reason":"executor_lost",
            "created_at":bson::DateTime::from_millis(start.timestamp_millis()+index as i64*1000),
            "private_route":{"credential_version":"private-version-marker"},
        };
        if index == 1 {
            row.extend(doc!{"reason":"invalid_content_type","public_model":"nyxid/gpt-5","provider_status":200});
        }
        if index == 2 {
            row.extend(
                doc! {"reason":"private-reason-marker","public_model":"private-model-marker"},
            );
        }
        docs.push(row);
    }
    docs.push(doc! {"_id":"ignored","state":"evidence_saved","created_at":bson::DateTime::now()});
    attempts.insert_many(docs).await.unwrap();
    use crate::models::credits::Credits;
    db.collection::<Document>("billing_wallet")
        .insert_one(doc! {"_id":"w","owner_id":"o"})
        .await
        .unwrap();
    db.collection::<Document>("credit_grants")
        .insert_one(doc! {"_id":"g","recipient_user_id":"o"})
        .await
        .unwrap();
    db.collection::<Document>("usage_allowance_periods")
        .insert_one(doc! {"_id":"p","owner_user_id":"o"})
        .await
        .unwrap();
    let meters = [(true, false), (true, false), (true, true), (false, false)]
        .into_iter()
        .map(|(forwarded, released)| {
            doc! {
                "_id":uuid::Uuid::new_v4().to_string(),"billing_request_id":&ids[0],
                "billing_owner_id":"o","wallet_id":"w","forwarded":forwarded,"released":released,
                "metric":"tokens","created_at":start,"status":"forwarded",
                "reserved_credits":"0.000000000001".parse::<Credits>().unwrap(),
                "funding":{"grant_reservations":[{"grant_id":"g","amount":Credits::from_whole(1)}],
                "allowance_reservations":[{"allowance_id":"a","period_id":"p","quantity":3_i64}]}
            }
        });
    db.collection::<Document>("usage_meter")
        .insert_many(meters)
        .await
        .unwrap();
    let diag = diagnostics(&db).await.unwrap().remove(0);
    assert!(diag.detail.contains("105"));
    let details = diag.technical_details.unwrap();
    assert!(details.contains("executor_lost=103"));
    assert!(details.contains("invalid_content_type=1"));
    assert!(details.contains("unknown=1"));
    assert!(details.contains("oldest_created_at=2023-11-14T22:13:20"));
    assert!(details.contains("newest_created_at=2023-11-14T22:15:04"));
    let sample: Vec<_> = details
        .lines()
        .filter(|s| s.starts_with("attempt_id="))
        .collect();
    assert_eq!(sample.len(), 20);
    for (line, id) in sample.iter().zip(&ids) {
        assert!(line.contains(id) && line.contains("age_seconds="));
    }
    assert!(sample[0].contains("public_model=unknown provider_status=unknown"));
    assert!(
        sample[0].contains("held_credits=2.000000000002 held_tokens=6"),
        "unexpected holds in first sample line: {}\nfull technical details:\n{details}",
        sample[0]
    );
    assert!(sample[1].contains("public_model=nyxid/gpt-5 provider_status=200"));
    assert!(!details.contains("private-"));
    db.drop().await.unwrap();
}
