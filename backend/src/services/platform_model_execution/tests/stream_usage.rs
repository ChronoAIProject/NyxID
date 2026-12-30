use super::*;
use crate::{
    billing_integration_tests::usage_checkpoints::{Phase, lose_lease_at},
    models::usage_checkpoint::UsageCheckpointProtocol,
};
use bytes::Bytes;

enum Reply {
    Stream(Vec<Bytes>),
    Json(Value),
}

// Supply explicit reads after normal funded dispatch so the HTTP stack cannot
// join the two reports or split the invalid tail into a separate read.
async fn consume_reply(
    native: Native,
    reply: Reply,
    lose_lease: Option<Phase>,
) -> (mongodb::Database, String, Box<ModelChargeVector>) {
    let (state, mut plan, mut request) = fixture(native, true).await;
    if native == Native::GptOss {
        let mut tariff = plan.tariff.tariff().clone();
        tariff.bounds.max_candidates = 2;
        plan.tariff = billing::model_tariffs::select(
            &plan.offering,
            &plan.model.id,
            CredentialClass::NyxidManagedMaster,
            &BTreeMap::new(),
            &[tariff],
            &HashMap::new(),
            Utc::now(),
            900,
        )
        .unwrap();
    }
    let response = match &reply {
        Reply::Json(body) => ResponseTemplate::new(200).set_body_json(body),
        Reply::Stream(_) => {
            request.streaming = true;
            request.body["stream"] = json!(true);
            ResponseTemplate::new(200).set_body_raw(events(native), "text/event-stream")
        }
    };
    let server = MockServer::start().await;
    token_mock(&server).await;
    Mock::given(method("POST"))
        .and(path_regex("^/v1/"))
        .respond_with(response)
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
    if let Reply::Stream(reads) = reply {
        let reads = reads.into_iter().map(Ok).chain([Err(std::io::Error::from(
            std::io::ErrorKind::ConnectionReset,
        ))]);
        accepted.response =
            http::Response::new(reqwest::Body::wrap_stream(tokio_stream::iter(reads))).into();
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let lease = accepted.lease_lost.clone();
    let run = consume(&ctx, &plan, accepted, request.streaming.then_some(&tx));
    let result = if let Some(phase) = lose_lease {
        lose_lease_at(phase, lease, run).await
    } else {
        run.await
    };
    assert!(result.is_err());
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
        let (db, id, expected) = consume_reply(Native::GptOss, Reply::Stream(reads), None).await;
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
        // Both layouts leave the same non-final checkpoint.
        assert_eq!(
            meters
                .count_documents(doc! {"usage_checkpoint.final_report":false})
                .await
                .unwrap(),
            1
        );
        db.drop().await.unwrap();
    }
}

// Try every grouping of consecutive SSE events, including one read for the
// whole stream and a separate read for each event. Also fragment every byte.
fn read_layouts(events: &[&str]) -> Vec<Vec<Bytes>> {
    let wire = Bytes::from(events.concat());
    let mut layouts = Vec::new();
    for cuts in 0..1 << (events.len() - 1) {
        let mut reads = Vec::new();
        let (mut start, mut end) = (0, 0);
        for (i, event) in events.iter().enumerate() {
            end += event.len();
            if cuts & (1 << i) != 0 || end == wire.len() {
                reads.push(wire.slice(start..end));
                start = end;
            }
        }
        layouts.push(reads);
    }
    layouts.push((0..wire.len()).map(|i| wire.slice(i..i + 1)).collect());
    layouts
}

#[tokio::test]
async fn gpt_oss_checkpoint_and_settled_units_follow_events_across_reads() {
    let finish = "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    let report = |output: i64| {
        let usage =
            json!({"prompt_tokens":100,"completion_tokens":output,"total_tokens":100+output});
        format!("data: {}\n\n", json!({"choices":[],"usage":usage}))
    };
    let first = report(20);
    let correction = report(21);
    let incomplete = "data: {\"choices\":[],\"usage\":{\"completion_tokens\":1}}\n\n";
    let (plan, _) = configuration(Native::GptOss, true);
    let limit = plan.tariff.tariff().bounds.max_response_bytes as usize;
    // Place the replacement's final newline exactly at the byte limit.
    let padding = limit - finish.len() - first.len() - incomplete.len() - 2;
    let at_limit = format!(":{}\n{incomplete}", " ".repeat(padding));
    let lower = report(10);
    let text = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"more\"}}]}\n\n";
    let done = "data: [DONE]\n\n";
    let overflow = format!(": {}\n\n", " ".repeat(limit));
    let over = report(129);
    let below = report(127);
    let at = report(128);
    let malformed = [
        json!(false),
        json!(true),
        json!(0),
        json!(1.5),
        json!(""),
        json!({}),
        json!([]),
    ];
    let invalid_finishes = malformed.each_ref().map(|reason| {
        let event = json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]});
        format!("data: {event}\n\n")
    });
    #[derive(Clone, Copy)]
    enum Outcome<'a> {
        Withdrawn,
        Interim,
        Recovered,
        Final,
        LeaseLost(Phase),
        InvalidFinish(&'a Value),
        Corrected(i64),
    }
    use Outcome::*;
    let mut failures = Vec::new();
    let mut cases = vec![
        (
            "repeated finish",
            vec![finish, &first, incomplete, finish],
            Withdrawn,
        ),
        (
            "overflow",
            vec![finish, &first, &at_limit, ": extra\n\n"],
            Withdrawn,
        ),
        (
            "correction",
            vec![finish, &first, incomplete, &correction],
            Recovered,
        ),
        (
            "lower correction",
            vec![finish, &first, &lower, done],
            Final,
        ),
        (
            "lease loss",
            vec![finish, &first, &lower, done],
            LeaseLost(Phase::AfterCheckpoint),
        ),
        (
            "lease before correction write",
            vec![finish, &first, &lower, done],
            LeaseLost(Phase::BeforeCheckpoint(2)),
        ),
        ("interim", vec![&first, text, finish, done], Interim),
        (
            "interim overflow",
            vec![&first, text, finish, done, &overflow],
            Interim,
        ),
        (
            "valid overflow",
            vec![finish, &first, &lower, done, &overflow],
            Final,
        ),
        ("over limit", vec![finish, &over, done], Interim),
        ("over limit disconnect", vec![finish, &over], Interim),
        (
            "over limit replacement",
            vec![finish, &first, &over],
            Withdrawn,
        ),
        (
            "below limit",
            vec![finish, &over, &below, done],
            Corrected(127),
        ),
        (
            "below limit disconnect",
            vec![finish, &over, &below],
            Corrected(127),
        ),
        ("at limit", vec![finish, &over, &at, done], Corrected(128)),
        (
            "at limit disconnect",
            vec![finish, &over, &at],
            Corrected(128),
        ),
    ];
    for (reason, frame) in malformed.iter().zip(&invalid_finishes) {
        cases.push((
            "invalid finish",
            vec![frame, &first, done],
            InvalidFinish(reason),
        ));
    }
    for (case, events, outcome) in cases {
        let mut replies: Vec<_> = read_layouts(&events)
            .into_iter()
            .map(Reply::Stream)
            .collect();
        if let InvalidFinish(reason) = outcome {
            let mut body: Value = serde_json::from_str(Native::GptOss.fixture()).unwrap();
            body["choices"][0]["finish_reason"] = reason.clone();
            replies.push(Reply::Json(body));
        }
        for (layout, reply) in replies.into_iter().enumerate() {
            let transport = if matches!(reply, Reply::Json(_)) {
                "JSON"
            } else {
                "SSE"
            };
            let (sequence, output, recover, lose_lease) = match outcome {
                Withdrawn => (2, None, false, None),
                Interim | InvalidFinish(_) => (0, None, false, None),
                Corrected(n) => (1, Some(n), events.last() != Some(&done), None),
                Recovered => (3, Some(21), true, None),
                Final => (2, Some(10), false, None),
                LeaseLost(phase) => {
                    // Lease loss stops at the end of the read that triggered
                    // the gate. No later bytes can supply a correction or DONE.
                    let first_end = finish.len() + first.len();
                    let lower_end = first_end + lower.len();
                    let gate_at = if phase == Phase::AfterCheckpoint {
                        first_end
                    } else {
                        lower_end
                    };
                    let mut received = 0;
                    let Reply::Stream(reads) = &reply else {
                        unreachable!()
                    };
                    for read in reads {
                        received += read.len();
                        if received >= gate_at {
                            break;
                        }
                    }
                    if received < lower_end {
                        (1, Some(20), true, Some(phase))
                    } else {
                        (2, Some(10), received < lower_end + done.len(), Some(phase))
                    }
                }
            };
            let (db, id, mut expected) = consume_reply(Native::GptOss, reply, lose_lease).await;
            let meters = db.collection::<UsageMeterRow>("usage_meter");
            let checkpoint = meters
                .find_one(doc! {"billing_request_id":&id,"usage_checkpoint":{"$type":"object"}})
                .await
                .unwrap()
                .and_then(|row| row.usage_checkpoint);
            let promoted = billing::usage_checkpoint::recover_request(&db, &id, None).await;
            let attempt = db
                .collection::<Document>(ATTEMPTS)
                .find_one(doc! {"_id":&id})
                .await
                .unwrap()
                .unwrap();
            let state = attempt.get_str("state").unwrap();
            if state == "evidence_saved" {
                wait_for_settlement(&db, 3).await;
            }
            let rows: Vec<_> = meters
                .find(doc! {"billing_request_id":&id})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            assert_eq!(rows.len(), 3);
            let mut units = [None; 3];
            for row in &rows {
                let index = match row.metric {
                    BillingMetric::InputTokens => 0,
                    BillingMetric::OutputTokens => {
                        assert_eq!(row.model_tariff.as_ref().unwrap().max_quantity, 128);
                        1
                    }
                    BillingMetric::Requests => 2,
                    _ => unreachable!(),
                };
                if index == 1
                    && let Some(n) = output
                {
                    expected.quantities.insert(row.lago_metric_code.clone(), n);
                    expected.native_usage.output = Some(n);
                    expected.native_usage.total = Some(100 + n);
                }
                units[index] = row.quantity;
            }
            let billable = output.is_some();
            let matches = match checkpoint.as_deref() {
                None => sequence == 0,
                Some(c) => {
                    c.protocol == UsageCheckpointProtocol::ChatCompletions
                        && c.sequence == sequence
                        && !c.recovered
                        && c.final_report == billable
                        && c.evidence == expected.native_usage
                        && c.model_charges.as_ref() == billable.then_some(&expected)
                }
            };
            let funding_matches = rows.iter().all(|r| {
                r.funding.as_ref().unwrap().settled == billable
                    && (billable
                        || (r.forwarded && !r.released && r.pending_platform_usage.is_none()))
            });
            let expected_state = if billable && !recover {
                "evidence_saved"
            } else {
                "pending_review"
            };
            let wanted = if billable {
                [Some(100), output, Some(1)]
            } else {
                [None; 3]
            };
            if !matches
                || !funding_matches
                || promoted.as_ref().ok().copied() != Some(u64::from(recover) * 3)
                || units != wanted
                || state != expected_state
            {
                let saved = checkpoint.map(|c| (c.sequence, c.final_report, c.evidence.output));
                let reason = if let InvalidFinish(reason) = outcome {
                    reason.to_string()
                } else {
                    String::new()
                };
                failures.push(format!(
                    "{case} {reason} {transport}, layout {layout}: checkpoint {saved:?}, units {units:?}, promoted {promoted:?}, attempt {state}, funding matches {funding_matches}"
                ));
            }
            db.drop().await.unwrap();
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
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
            let (db, id, expected) = consume_reply(native, Reply::Stream(reads), None).await;
            assert_eq!(
                db.collection::<Document>(ATTEMPTS)
                    .count_documents(doc! {"_id":&id,"state":"evidence_saved"})
                    .await
                    .unwrap(),
                1
            );
            let components = expected.quantities.len() as u64;
            wait_for_settlement(&db, components).await;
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

async fn wait_for_settlement(db: &mongodb::Database, components: u64) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while db
            .collection::<Document>("usage_meter")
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
}
