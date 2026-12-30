use super::*;

// Supply explicit reads after normal funded dispatch so the HTTP stack cannot
// join the two reports or split the invalid tail into a separate read.
async fn interrupted_stream(
    native: Native,
    reads: Vec<bytes::Bytes>,
) -> (mongodb::Database, String, Box<ModelChargeVector>) {
    let (state, mut plan, mut request) = fixture(native, true).await;
    request.streaming = true;
    request.body["stream"] = json!(true);
    let server = MockServer::start().await;
    token_mock(&server).await;
    Mock::given(method("POST"))
        .and(path_regex("^/v1/"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(events(native), "text/event-stream"))
        .expect(1)
        .mount(&server)
        .await;
    let config = fund_plan(&state, &mut plan, &server).await;
    let billing = BillingService::new(state.db.clone(), Arc::new(config));
    let runtime = Runtime::mocked(&server.uri());
    let mut ctx = context(&state, &runtime, &Allowed);
    ctx.billing = &billing;
    let mut accepted = dispatch(&ctx, &plan, &request).await.unwrap();
    let id = accepted
        .metered
        .route
        .as_ref()
        .unwrap()
        .billing_request_id
        .clone();
    let reads = reads.into_iter().map(Ok).chain([Err(std::io::Error::from(
        std::io::ErrorKind::ConnectionReset,
    ))]);
    accepted.response =
        http::Response::new(reqwest::Body::wrap_stream(tokio_stream::iter(reads))).into();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    assert!(consume(&ctx, &plan, accepted, Some(&tx)).await.is_err());
    drop(tx);
    while let Some(frame) = rx.recv().await {
        assert!(
            !std::str::from_utf8(&frame.unwrap())
                .unwrap()
                .contains("[DONE]")
        );
    }
    server.verify().await;
    let fixture: Value = serde_json::from_str(native.fixture()).unwrap();
    let evidence = adapters::evidence(native, &fixture["usage"]).unwrap();
    let expected = plan.tariff.usage(&evidence).unwrap().model_charges.unwrap();
    (state.db.clone(), id, expected)
}

#[tokio::test]
async fn gpt_oss_incomplete_report_withdraws_checkpoint_across_reads() {
    let frames = events(Native::GptOss);
    let first = frames.strip_suffix("data: [DONE]\n\n").unwrap();
    let later = "data: {\"choices\":[],\"usage\":{\"completion_tokens\":1}}\n\n";
    for separate in [false, true] {
        let reads = if separate {
            vec![
                bytes::Bytes::copy_from_slice(first.as_bytes()),
                bytes::Bytes::from_static(later.as_bytes()),
            ]
        } else {
            vec![bytes::Bytes::from(format!("{first}{later}"))]
        };
        let (db, id, expected) = interrupted_stream(Native::GptOss, reads).await;
        let meters = db.collection::<Document>("usage_meter");
        assert_eq!(
            db.collection::<Document>(ATTEMPTS)
                .count_documents(doc! {"_id":&id,"state":"pending_review"})
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            billing::usage_checkpoint::recover_request(&db, &id, None)
                .await
                .unwrap(),
            0
        );
        let pending = doc! {
            "billing_request_id":&id, "forwarded":true, "released":false,
            "funding":{"$type":"object"}, "quantity":null, "model_tariff.evidence":null,
            "usage_checkpoint.final_report":{"$ne":true},"usage_checkpoint.model_charges":null
        };
        assert_eq!(
            meters.count_documents(pending).await.unwrap(),
            expected.quantities.len() as u64
        );
        // A separate first read actually saved the checkpoint before withdrawal.
        assert_eq!(
            meters
                .count_documents(doc! {"usage_checkpoint.final_report":false})
                .await
                .unwrap(),
            u64::from(separate)
        );
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn terminal_usage_before_invalid_utf8_settles_once_across_reads() {
    for native in [Native::Responses, Native::GptOss] {
        let frames = bytes::Bytes::from(events(native));
        let tail = bytes::Bytes::from_static(b"data: \xff\n\n");
        for reads in [
            vec![bytes::Bytes::from([&frames[..], &tail[..]].concat())],
            vec![frames, tail],
        ] {
            let (db, id, expected) = interrupted_stream(native, reads).await;
            let meters = db.collection::<Document>("usage_meter");
            assert_eq!(
                db.collection::<Document>(ATTEMPTS)
                    .count_documents(doc! {"_id":&id,"state":"evidence_saved"})
                    .await
                    .unwrap(),
                1
            );
            let components = expected.quantities.len() as u64;
            tokio::time::timeout(Duration::from_secs(30), async {
                while meters
                    .count_documents(doc! {"funding.settled":true,"released":true})
                    .await
                    .unwrap()
                    != components
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(
                billing::usage_checkpoint::recover_request(&db, &id, None)
                    .await
                    .unwrap(),
                0
            );
            let rows: Vec<UsageMeterRow> = db
                .collection("usage_meter")
                .find(doc! {"billing_request_id":&id})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            assert_eq!(rows.len() as u64, components);
            for row in &rows {
                assert_eq!(
                    row.quantity.as_ref(),
                    expected.quantities.get(&row.lago_metric_code)
                );
            }
            let vectors: Vec<_> = rows
                .iter()
                .filter_map(|row| row.model_tariff.as_ref()?.evidence.as_deref())
                .collect();
            assert_eq!(vectors, [expected.as_ref()]);
            assert_eq!(
                db.collection::<Document>("billing_ledger")
                    .count_documents(doc! {"movement":"usage_settled"})
                    .await
                    .unwrap(),
                components
            );
            db.drop().await.unwrap();
        }
    }
}
