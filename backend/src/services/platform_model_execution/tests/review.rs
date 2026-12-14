use super::*;

#[tokio::test]
async fn review_transitions_emit_one_private_safe_warning_each() {
    let capture = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(capture.reopen().unwrap())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();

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
        for secret in [
            "test-direct-secret",
            "private-error-marker",
            &plan.routes[0].id,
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
