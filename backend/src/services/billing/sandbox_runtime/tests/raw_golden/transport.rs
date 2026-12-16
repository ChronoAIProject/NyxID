use super::*;

pub(super) async fn request(
    router: &Router,
    credential: Option<&str>,
    method: &str,
    uri: &str,
    bytes: Vec<u8>,
) -> (StatusCode, HeaderMap, Value) {
    let response = send(router, credential, method, uri, Body::from(bytes)).await;
    decode(response).await
}

async fn send(
    router: &Router,
    credential: Option<&str>,
    method: &str,
    uri: &str,
    body: Body,
) -> axum::response::Response {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(credential) = credential {
        request = request.header(header::AUTHORIZATION, format!("Bearer {credential}"));
    }
    if method == "POST" {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    router
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap()
}

async fn decode(result: axum::response::Response) -> (StatusCode, HeaderMap, Value) {
    let (parts, body) = result.into_parts();
    let body = to_bytes(body, sandbox_usage::contract::MAX_BODY)
        .await
        .unwrap();
    (
        parts.status,
        parts.headers,
        serde_json::from_slice(&body).expect("closed JSON response"),
    )
}

fn fields(value: &Value, keys: &[&str]) {
    assert_eq!(value.as_object().unwrap().len(), keys.len(), "{keys:?}");
    for key in keys {
        assert!(value.get(key).is_some(), "missing field {key}");
    }
}

fn assert_shape(schema: &str, value: &Value) {
    match schema {
        "Capabilities" => fields(
            value,
            &["schema_versions", "receipt_version", "completeness_version"],
        ),
        "ReceiptResponse" => {
            fields(value, &["receipt", "processing"]);
            fields(
                &value["receipt"],
                &[
                    "receipt_id",
                    "event_id",
                    "stream_id",
                    "sequence",
                    "payload_digest",
                    "custody",
                    "accepted_at_ms",
                ],
            );
            fields(
                &value["processing"],
                &[
                    "validation_status",
                    "validation_reason",
                    "owner_status",
                    "financial_status",
                ],
            );
        }
        "CompletenessResponse" => {
            fields(value, &["receipt", "validation"]);
            fields(
                &value["receipt"],
                &[
                    "receipt_id",
                    "statement_id",
                    "statement_digest",
                    "custody",
                    "accepted_at_ms",
                ],
            );
            fields(&value["validation"], &["status"]);
        }
        "Cursor" => fields(
            value,
            &[
                "stream_id",
                "contiguous_custody_sequence",
                "custody_chain_head",
                "contiguous_validated_sequence",
                "validated_chain_head",
                "highest_received_sequence",
                "missing_ranges",
                "next_page",
            ],
        ),
        other => panic!("unsupported response schema {other}"),
    }
}

fn compare_response(step: &Value, value: &Value, bytes: &[u8], observations: &mut Observations) {
    if let Some(schema) = step["response_schema"].as_str() {
        assert_shape(schema, value);
    }
    if let Some(name) = step["response_body_file"].as_str() {
        let mut expected: Value = serde_json::from_slice(&file(name)).unwrap();
        if let Some(label) = expected["receipt"]["receipt_id"].as_str()
            && !sandbox_usage::contract::uuid(label)
        {
            let observed = value["receipt"]["receipt_id"].as_str().unwrap();
            assert!(sandbox_usage::contract::uuid(observed));
            expected["receipt"]["receipt_id"] = json!(observed);
        }
        assert_eq!(*value, expected, "{name}");
    }
    if let Some(name) = step["same_immutable_receipt"].as_str() {
        assert_eq!(value["receipt"], observations.responses[name]["receipt"]);
    }
    if let Some(status) = step["validation_status"].as_str() {
        assert_eq!(value["validation"]["status"], status);
    }
    if let Some(expected) = step["processing"].as_object() {
        for (field, expected) in expected {
            assert_eq!(&value["processing"][field], expected);
        }
    }
    if let Some(compare) = step["compare"].as_object() {
        for (kind, expected) in compare {
            assert_eq!(expected, &json!(true));
            match kind.as_str() {
                "accepted_digest_from_request" => {
                    assert_eq!(value["receipt"]["payload_digest"], digest(bytes))
                }
                "validated_and_custody_are_not_finance" => {
                    assert!(
                        integer(&value["contiguous_validated_sequence"])
                            <= integer(&value["contiguous_custody_sequence"])
                    );
                    assert!(value.get("charged_watermark").is_none());
                }
                other => panic!("unsupported response comparison {other}"),
            }
        }
    }
    if let Some(name) = step["capture"].as_str() {
        assert!(
            observations
                .responses
                .insert(name.into(), value.clone())
                .is_none()
        );
    }
    if let Some(ranges) = value["missing_ranges"].as_array() {
        observations.ranges.extend(ranges.iter().cloned());
    }
}

pub(super) async fn http(
    router: &Router,
    credential: Option<&str>,
    expired: &str,
    step: &Value,
    observations: &mut Observations,
    transport: &Transport<'_>,
) {
    let mut uri = step["path"].as_str().unwrap().to_owned();
    let method = step["method"].as_str().unwrap();
    let bytes = step["request_body_file"]
        .as_str()
        .map_or_else(Vec::new, file);
    if let Some(previous) = step["same_request_bytes_as_step"].as_u64() {
        assert_eq!(bytes, observations.request_bytes[(previous - 1) as usize]);
    }
    match &step["encoded_query"] {
        Value::Null => {}
        Value::String(query) => {
            uri.push('?');
            uri.push_str(query);
        }
        query => {
            let name = query["page_from"].as_str().expect("supported query");
            let page = observations.responses[name]["next_page"]
                .as_str()
                .expect("captured continuation");
            uri.push_str(&format!(
                "?page={}",
                url::form_urlencoded::byte_serialize(page.as_bytes()).collect::<String>()
            ));
        }
    }
    let auth = match step["credential"].as_str() {
        Some("expired") => Some(expired),
        None => credential,
        other => panic!("unsupported step credential {other:?}"),
    };
    let changed = AtomicBool::new(false);
    let body = match transport.authority {
        "revoked_after_auth" | "rotated_after_auth" => {
            let db = transport.f.db.clone();
            let actor = transport.actor.to_owned();
            let rotated = transport.authority == "rotated_after_auth";
            let changed = Arc::new(changed);
            let polled = changed.clone();
            let request_bytes = bytes.clone();
            let stream = futures::stream::once(async move {
                // Raw intake reads the body after the live authorization check.
                mutate_authority(&db, &actor, rotated).await;
                polled.store(true, Ordering::Release);
                Ok::<_, std::convert::Infallible>(axum::body::Bytes::from(request_bytes))
            });
            let response = send(router, auth, method, &uri, Body::from_stream(stream)).await;
            assert!(
                changed.load(Ordering::Acquire),
                "body polled after producer authorization"
            );
            response
        }
        _ => send(router, auth, method, &uri, Body::from(bytes.clone())).await,
    };
    let status = body.status();
    let headers = body.headers();
    assert_eq!(
        status.as_u16() as u64,
        step["expected_status"].as_u64().unwrap(),
        "{method} {uri}"
    );
    for (key, expected) in step["required_headers"].as_object().unwrap() {
        let actual = headers[key].to_str().unwrap();
        if let Some(expected) = expected.as_str() {
            assert_eq!(actual, expected);
        } else {
            let actual = actual.parse::<u64>().unwrap();
            let min = expected["integer_min"].as_u64().unwrap();
            let max = expected["integer_max"].as_u64().unwrap();
            assert!((min..=max).contains(&actual));
        }
    }
    for key in step["forbidden_headers"].as_array().unwrap() {
        assert!(!headers.contains_key(key.as_str().unwrap()));
    }
    if step["discard_response_after_commit"] == true {
        drop(body);
        let event = sandbox_usage::contract::parse_event(&bytes).unwrap().event;
        let row = transport
            .f
            .db
            .collection::<crate::models::sandbox_usage::EventRecord>(EVENTS)
            .find_one(doc! {"event_id":event.event_id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.payload.bytes, bytes);
        assert_eq!(row.payload_digest, digest(&bytes));
        let expected =
            serde_json::to_value(sandbox_usage::custody::ReceiptResponse::try_from(row).unwrap())
                .unwrap();
        let name = step["capture"].as_str().unwrap();
        assert!(
            observations
                .responses
                .insert(name.into(), expected)
                .is_none()
        );
    } else {
        let (_, _, result) = decode(body).await;
        compare_response(step, &result, &bytes, observations);
    }
    observations.request_bytes.push(bytes);
}

pub(super) struct Transport<'a> {
    pub(super) f: &'a Fixture,
    pub(super) actor: &'a str,
    pub(super) authority: &'a str,
}

async fn mutate_authority(db: &Database, actor: &str, rotate: bool) {
    if rotate {
        let change = db
            .collection::<Document>(crate::models::service_account::COLLECTION_NAME)
            .update_one(
                doc! {"_id":actor},
                doc! {"$inc":{"credential_generation":1_i64}},
            )
            .await
            .unwrap();
        assert_eq!(change.modified_count, 1);
    } else {
        let change = db
            .collection::<Document>(crate::models::service_account_token::COLLECTION_NAME)
            .update_many(
                doc! {"service_account_id":actor,"revoked":false},
                doc! {"$set":{"revoked":true}},
            )
            .await
            .unwrap();
        assert!(change.modified_count > 0);
    }
}
