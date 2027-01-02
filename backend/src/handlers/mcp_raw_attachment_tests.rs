//! The real direct and universal chat dispatch paths, including binary corruption.
use super::*;
use crate::services::{assistant_nyxagent as engine, assistant_tool_files as files};

async fn setup_raw(name: &'static str) -> UploadFixture {
    let mut u = setup(name).await;
    u.catalog.slug = "manager-files".into();
    u.catalog.created_by = "manager".into();
    u.catalog.catalog_manager_created = true;
    u.catalog.default_request_headers = Some(vec![
        crate::models::default_request_header::DefaultRequestHeader {
            name: "content-type".into(),
            value: "application/json".to_string().into(),
            overridable: false,
            sensitive: false,
        }
        .into(),
    ]);
    u.f.state
        .db
        .collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .replace_one(doc! {"_id":&u.catalog.id}, &u.catalog)
        .await
        .unwrap();
    u.endpoint.name = "upload_file".into();
    u.endpoint.path = "/raw".into();
    u.endpoint.request_content_type = Some("application/octet-stream".into());
    u.endpoint.request_body_schema = Some(json!({"type":"string","format":"binary"}));
    u.endpoint.parameters =
        Some(json!([{"name":"fileName","in":"query","required":true,"schema":{"type":"string"}}]));
    u.f.state
        .db
        .collection::<ServiceEndpoint>(service_endpoint::COLLECTION_NAME)
        .replace_one(doc! {"_id":&u.endpoint.id}, &u.endpoint)
        .await
        .unwrap();
    let mut download = u.endpoint.clone();
    download.id = Uuid::new_v4().to_string();
    download.name = "download_file".into();
    download.method = "GET".into();
    download.path = "/download".into();
    download.parameters = None;
    download.request_content_type = None;
    download.request_body_schema = None;
    download.request_body_required = false;
    u.f.state
        .db
        .collection::<ServiceEndpoint>(service_endpoint::COLLECTION_NAME)
        .insert_one(download)
        .await
        .unwrap();
    Mock::given(method("POST"))
        .and(path("/open-apis/raw"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"uploaded":true})))
        .mount(&u.server)
        .await;
    u
}

async fn raw_call(
    u: &UploadFixture,
    auth: &McpAuthContext,
    meta: bool,
    operation: &str,
    args: Value,
) -> Value {
    let name = format!("receipts__{operation}");
    let params = if meta {
        json!({"name":"nyx__call_tool","arguments":{"tool_name":name,"arguments_json":args.to_string()}})
    } else {
        json!({"name":name,"arguments":args})
    };
    rpc(&u.f, auth, "tools/call", Some(params)).await
}
// Compare the legacy decoded text through the current transport projection.
// Text beyond main's retention cap has the same explicit unavailable result.
async fn assert_legacy_chat_projection(
    u: &UploadFixture,
    auth: &McpAuthContext,
    meta: bool,
    result: &Value,
    expected: &str,
) {
    use crate::services::assistant_tool_result_service as retained;
    assert_eq!(result["result"]["isError"], false, "{result}");
    assert!(result["result"].to_string().len() <= retained::BUDGET);
    if retained::envelope(expected).to_string().len() <= retained::BUDGET {
        assert_eq!(text(result), expected);
        return;
    }
    let first: Value = serde_json::from_str(text(result)).unwrap();
    if expected.len() > retained::MAX_BYTES {
        assert_eq!(first, retained::unavailable());
        return;
    }
    assert_eq!(first["total_bytes"], expected.len());
    let mut assembled = first["content"].as_str().unwrap().to_owned();
    for part in 1..first["parts"].as_u64().unwrap() {
        let args = json!({"ref":first["ref"],"part":part});
        let params = if meta {
            json!({"name":"nyx__call_tool","arguments":{"tool_name":retained::TOOL_NAME,"arguments_json":args.to_string()}})
        } else {
            json!({"name":retained::TOOL_NAME,"arguments":args})
        };
        let result = rpc(&u.f, auth, "tools/call", Some(params)).await;
        assert_eq!(result["result"]["isError"], false, "{result}");
        let page: Value = serde_json::from_str(text(&result)).unwrap();
        assembled.push_str(page["content"].as_str().unwrap());
    }
    assert_eq!(assembled, expected);
}

fn raw_args(id: &str) -> Value {
    json!({"attachment_id":id,"fileName":"report.pdf"})
}
async fn mode(u: &UploadFixture, mode: crate::models::assistant_settings::AccessMode) {
    crate::services::assistant_settings_service::update(
        &u.f.state.db,
        &u.f.owner,
        crate::services::assistant_settings_service::Update {
            access_mode: Some(mode),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}
fn pdf() -> Vec<u8> {
    use lopdf::{
        Document, Object, Stream,
        content::{Content, Operation},
        dictionary,
    };
    let mut doc = Document::with_version("1.5");
    let pages = doc.new_object_id();
    let font =
        doc.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"});
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new("Td", vec![20.into(), 20.into()]),
            Operation::new("Tj", vec![Object::string_literal("Round trip document")]),
            Operation::new("ET", vec![]),
        ],
    };
    let stream = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
    let page=doc.add_object(dictionary!{"Type"=>"Page","Parent"=>pages,"MediaBox"=>vec![0.into(),0.into(),200.into(),200.into()],"Contents"=>stream,"Resources"=>dictionary!{"Font"=>dictionary!{"F1"=>font}}});
    doc.objects.insert(
        pages,
        Object::Dictionary(dictionary! {"Type"=>"Pages","Kids"=>vec![page.into()],"Count"=>1}),
    );
    let catalog = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    assert!(std::str::from_utf8(&bytes).is_err());
    bytes
}

fn ascii_pdf() -> Vec<u8> {
    let content = "BT /F1 12 Tf 72 720 Td (Quarterly revenue) Tj ET\n";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_owned(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
    ];
    // A valid PDF need not contain a non-UTF-8 binary marker. Compute all byte
    // offsets so the text-only fixture remains a complete, extractable PDF.
    let mut pdf = "%PDF-1.4\n".to_owned();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", index + 1));
    }
    let xref = pdf.len();
    pdf.push_str("xref\n0 6\n0000000000 65535 f \n");
    for offset in offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    ));
    pdf.into_bytes()
}

#[tokio::test]
async fn raw_attachment_pdf_download_read_upload_round_trips_exact_bytes_and_full_receipt() {
    assert_pdf_roundtrip(
        "raw_pdf_roundtrip",
        pdf(),
        "application/pdf",
        Some("attachment; filename*=UTF-8''%E6%96%87%E4%BB%B6.pdf"),
        "文件.pdf",
        Some("Round trip document"),
    )
    .await;
}

#[tokio::test]
async fn raw_attachment_ascii_pdf_download_read_upload_preserves_document_semantics() {
    let bytes = ascii_pdf();
    assert!(bytes.is_ascii());
    assert!(std::str::from_utf8(&bytes).is_ok());
    for (mime, disposition, name) in [
        (
            "application/pdf",
            Some("attachment; filename*=UTF-8''%E6%96%87%E4%BB%B6.pdf"),
            "文件.pdf",
        ),
        ("application/pdf", None, "download_file"),
        (
            "application/octet-stream",
            Some("attachment; filename=report.data"),
            "report.data",
        ),
    ] {
        assert_pdf_roundtrip(
            "raw_ascii_pdf_roundtrip",
            bytes.clone(),
            mime,
            disposition,
            name,
            Some("Quarterly revenue"),
        )
        .await;
    }
}

#[tokio::test]
async fn raw_attachment_malformed_ascii_pdf_is_not_reported_as_readable_text() {
    assert_pdf_roundtrip(
        "raw_malformed_ascii_pdf",
        b"%PDF-1.7 corrupt".to_vec(),
        "application/pdf",
        Some("attachment; filename=broken.pdf"),
        "broken.pdf",
        None,
    )
    .await;
}

async fn assert_pdf_roundtrip(
    name: &'static str,
    bytes: Vec<u8>,
    mime: &str,
    disposition: Option<&str>,
    expected_name: &str,
    expected_text: Option<&str>,
) {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let u = setup_raw(name).await;
    mode(&u, crate::models::assistant_settings::AccessMode::Autopilot).await;
    let mut response = ResponseTemplate::new(200)
        .insert_header("content-type", mime)
        .set_body_bytes(bytes.clone());
    if let Some(disposition) = disposition {
        response = response.insert_header("content-disposition", disposition);
    }
    Mock::given(method("GET"))
        .and(path("/open-apis/download"))
        .respond_with(response)
        .mount(&u.server)
        .await;
    let auth = authenticate(&u.f).await;
    for meta in [false, true] {
        writes(&u.f, false).await;
        let downloaded = raw_call(&u, &auth, meta, "download_file", json!({})).await;
        assert_eq!(downloaded["result"]["isError"], false, "{downloaded}");
        let metadata: Value =
            serde_json::from_str(text(&downloaded).lines().next().unwrap()).unwrap();
        assert_eq!(metadata["name"], expected_name);
        assert_eq!(metadata["type"], mime);
        assert!(!text(&downloaded).contains("%PDF"));
        let id = metadata["attachment_id"].as_str().unwrap();
        let read = uploads::read(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            auth.chat.as_ref().unwrap(),
            &json!({"attachment_id":id}),
        )
        .await
        .unwrap();
        if let Some(expected_text) = expected_text {
            assert!(
                read["text"].as_str().unwrap().contains(expected_text),
                "{read}"
            );
            assert!(!read["text"].as_str().unwrap().contains("%PDF"));
            assert_eq!(read["section"]["label"], "Page 1");
            assert_eq!(read["section"]["offset"], 0);
        } else {
            assert_eq!(read["error"], "attachment_has_no_extracted_text");
            assert!(read.get("text").is_none());
        }
        let result = raw_call(&u, &auth, meta, "upload_file", raw_args(id)).await;
        assert_eq!(result["result"]["isError"], false, "{result}");
        let image = engine::get(&u.f.state.db, &u.f.owner, &u.f.row.id)
            .await
            .unwrap()
            .active_turn
            .unwrap()
            .attachments
            .into_iter()
            .find(|a| a.id == id)
            .unwrap();
        assert_eq!(image.origin, "tool");
        assert_eq!(image.chat_delivery, Some(false));
        assert!(!engine::chat_tool_image(&image));
        assert!(
            uploads::chat_bytes(
                &u.f.state.db,
                &u.f.state.encryption_keys,
                auth.chat.as_ref().unwrap(),
                id,
                true
            )
            .await
            .is_err()
        );
    }
    let sent = u.server.received_requests().await.unwrap();
    for request in sent.iter().filter(|r| r.method.as_str() == "POST") {
        assert_eq!(request.body, bytes);
        assert_eq!(request.headers["content-type"], "application/octet-stream");
        assert_eq!(
            request
                .url
                .query_pairs()
                .find(|(k, _)| k == "fileName")
                .unwrap()
                .1,
            "report.pdf"
        );
    }
    let receipts = acks::history(&u.f.state.db, &u.f.owner, &u.f.row.id)
        .await
        .unwrap();
    assert!(receipts.iter().any(
        |r| r.decided_by.as_deref() == Some("access_mode") && r.summary.contains(expected_name)
    ));
    let missing = uploads::read(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        auth.chat.as_ref().unwrap(),
        &json!({"attachment_id": Uuid::new_v4().to_string()}),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        missing,
        crate::errors::AppError::NotFound(message)
            if message == "Attachment not found"
    ));
    engine::delete(&u.f.state.db, &u.f.owner, &u.f.row.id)
        .await
        .unwrap();
    assert_eq!(
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_upload::COLLECTION_NAME)
            .count_documents(doc! {"user_id":&u.f.owner})
            .await
            .unwrap(),
        0
    );
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_file_metering_preserves_legacy_bytes_and_token_quantity() {
    use crate::models::{
        service_billing::{BillingMetric, LanePricing, ServiceBilling},
        usage_meter::{COLLECTION_NAME as METERS, CredentialClass, UsageMeterRow},
    };
    use futures::TryStreamExt;
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let mut u = setup_raw("raw_file_metering").await;
    // Billing-disabled fixtures intentionally open no meter rows. Enable the
    // metering lane, while leaving paid-wallet rollout disabled.
    u.f.state.config.billing_enabled = true;
    flag(
        &u.f,
        crate::services::feature_flag_service::BILLING_FLAG_KEY,
        false,
    )
    .await;
    u.f.state.billing = std::sync::Arc::new(crate::services::billing::BillingService::new(
        u.f.state.db.clone(),
        std::sync::Arc::new(u.f.state.config.clone()),
    ));
    // The shared fixture is no-auth, whose request meter intentionally ignores
    // pricing lanes. Use an authenticated connection to exercise byte/token use.
    let credential = crate::services::user_api_key_service::create_api_key(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        &u.f.owner,
        crate::services::user_api_key_service::CreateApiKeyParams {
            label: "File metering",
            credential_type: "bearer",
            credential: "fixture-file-metering",
            access_token: None,
            refresh_token: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: None,
            connection_id: None,
            oauth_client_id: None,
            oauth_client_secret: None,
            status: "active",
            source: None,
            source_id: None,
        },
    )
    .await
    .unwrap();
    u.f.state
        .db
        .collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &u.instance},
            doc! {"$set": {
                "auth_method": "bearer", "auth_key_name": "Authorization",
                "api_key_id": &credential.id, "credential_binding": "user",
            }},
        )
        .await
        .unwrap();
    u.f.state
        .db
        .collection::<bson::Document>(downstream_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &u.catalog.id},
            doc! {"$set": {
                "auth_method": "bearer", "auth_key_name": "Authorization",
                "requires_user_credential": true,
            }},
        )
        .await
        .unwrap();
    let auth = authenticate(&u.f).await;
    let mut ordinary = auth.clone();
    ordinary.chat = None;
    // ASCII is both a real file (disposition) and byte-identical legacy text.
    let bytes = vec![b'x'; 10 * 1024 * 1024];
    Mock::given(method("GET"))
        .and(path("/open-apis/download"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(bytes.clone())
                .insert_header("content-type", "application/octet-stream")
                .insert_header("content-disposition", "attachment; filename=large.log"),
        )
        .mount(&u.server)
        .await;
    for metric in [BillingMetric::Bytes, BillingMetric::Tokens] {
        // MCP deliberately retains request metering without a synced lane.
        // Configure the byte/token lane whose final usage this test exercises.
        let lane: LanePricing = serde_json::from_value(json!({
            "metric": metric,
            "credits_per_unit": "1",
            "lago_metric_code": format!("file_{}", metric.as_str()),
            "sync_status": "synced",
        }))
        .unwrap();
        let billing = ServiceBilling {
            platform_billable: true,
            platform_charge_nyxid_credentials_only: false,
            platform_metric: Some(metric),
            byok_pricing: Some(lane.clone()),
            platform_key_pricing: Some(lane),
            ..Default::default()
        };
        u.f.state
            .db
            .collection::<bson::Document>(downstream_service::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &u.catalog.id},
                doc! {"$set": {"billing": bson::to_bson(&billing).unwrap()}},
            )
            .await
            .unwrap();
        let meters = u.f.state.db.collection::<UsageMeterRow>(METERS);
        meters.delete_many(doc! {}).await.unwrap();
        let legacy = raw_call(&u, &ordinary, false, "download_file", json!({})).await;
        assert_eq!(text(&legacy).as_bytes(), bytes);
        let retained = raw_call(&u, &auth, false, "download_file", json!({})).await;
        assert_eq!(retained["result"]["isError"], false, "{retained}");
        assert!(text(&retained).contains("attachment_id"));
        assert!(text(&retained).len() < 500);
        let rows: Vec<_> = meters
            .find(doc! {})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(rows.len(), 2, "both provider calls must be metered");
        let expected = if metric == BillingMetric::Bytes {
            bytes.len() as i64
        } else {
            crate::services::llm_usage_service::estimate_tokens_from_bytes(bytes.len() as i64)
        };
        for row in rows {
            assert_eq!(row.credential_class, CredentialClass::UserOwned);
            assert_eq!(row.metric, metric);
            assert_eq!(row.quantity, Some(expected));
        }
    }
    for request in u.server.received_requests().await.unwrap() {
        assert_eq!(
            request.headers["authorization"],
            "Bearer fixture-file-metering"
        );
    }
    u.f.state.db.drop().await.unwrap();
}

async fn assembled_tool_text(
    u: &UploadFixture,
    auth: &McpAuthContext,
    meta: bool,
    result: &Value,
) -> String {
    use crate::services::assistant_tool_result_service as retained;
    assert_eq!(result["result"]["isError"], false, "{result}");
    let Ok(first) = serde_json::from_str::<Value>(text(result)) else {
        return text(result).into();
    };
    if first.get("ref").is_none() {
        return text(result).into();
    }
    let mut assembled = first["content"].as_str().unwrap().to_owned();
    for part in 1..first["parts"].as_u64().unwrap() {
        let args = json!({"ref": first["ref"], "part": part});
        let params = if meta {
            json!({"name": "nyx__call_tool", "arguments": {"tool_name": retained::TOOL_NAME, "arguments_json": args.to_string()}})
        } else {
            json!({"name": retained::TOOL_NAME, "arguments": args})
        };
        let page = rpc(&u.f, auth, "tools/call", Some(params)).await;
        assert_eq!(page["result"]["isError"], false, "{page}");
        let page: Value = serde_json::from_str(text(&page)).unwrap();
        assembled.push_str(page["content"].as_str().unwrap());
    }
    assert_eq!(
        assembled.len(),
        first["total_bytes"].as_u64().unwrap() as usize
    );
    assembled
}

#[tokio::test]
async fn raw_attachment_utf8_files_keep_exact_legacy_text_and_large_result_paging() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = setup_raw("raw_utf8_file_projection").await;
    let auth = authenticate(&u.f).await;
    let mut ordinary = auth.clone();
    ordinary.chat = None;
    // BOM removal and charset decoding must match the old reqwest reader,
    // while multibyte text under 8,000 chars still uses main's byte paging once.
    for (mime, bytes) in [
        (
            "application/octet-stream",
            b"  name: NyxID\nkind: note\n".to_vec(),
        ),
        (
            "application/octet-stream",
            b"\xef\xbb\xbfname: NyxID\n".to_vec(),
        ),
        (
            "application/octet-stream; charset=windows-1252",
            "caf\u{e9}".as_bytes().to_vec(),
        ),
        ("application/octet-stream", "😀".repeat(7_999).into_bytes()),
    ] {
        u.server.reset().await;
        Mock::given(method("GET"))
            .and(path("/open-apis/download"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(bytes.clone())
                    .insert_header("content-type", mime)
                    .insert_header("content-disposition", "attachment; filename=notes.yaml"),
            )
            .mount(&u.server)
            .await;
        let legacy = raw_call(&u, &ordinary, false, "download_file", json!({})).await;
        for meta in [false, true] {
            let downloaded = raw_call(&u, &auth, meta, "download_file", json!({})).await;
            let full_text = assembled_tool_text(&u, &auth, meta, &downloaded).await;
            let suffix = full_text
                .strip_prefix(text(&legacy))
                .expect("exact legacy text prefix");
            let handle = suffix.strip_prefix('\n').unwrap();
            let (metadata, hint) = handle.split_once(" Use attachment_id").unwrap();
            let metadata: Value = serde_json::from_str(metadata).unwrap();
            assert_eq!(metadata["name"], "notes.yaml");
            assert!(hint.contains("nyx__attachment_read"));
            let id = metadata["attachment_id"].as_str().unwrap();
            // Any extension is readable, including YAML, XML, LOG, ICS and HTML.
            let read = uploads::read(
                &u.f.state.db,
                &u.f.state.encryption_keys,
                auth.chat.as_ref().unwrap(),
                &json!({"attachment_id": id, "limit": 6000}),
            )
            .await
            .unwrap();
            let page_text = read["text"].as_str().unwrap();
            assert!(!page_text.is_empty());
            assert!(std::str::from_utf8(&bytes).unwrap().starts_with(page_text));
        }
    }
    assert_eq!(
        u.server.received_requests().await.unwrap().len(),
        3,
        "reading a large result must not repeat the provider operation"
    );
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_large_utf8_files_are_paged_by_attachment_read_for_any_extension() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = setup_raw("raw_large_utf8_file_read").await;
    let auth = authenticate(&u.f).await;
    let large = "x".repeat(8_001);
    Mock::given(method("GET"))
        .and(path("/open-apis/download"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(large.as_bytes())
                .insert_header("content-type", "application/octet-stream")
                .insert_header("content-disposition", "attachment; filename=large.log"),
        )
        .mount(&u.server)
        .await;
    let downloaded = raw_call(&u, &auth, false, "download_file", json!({})).await;
    assert!(!text(&downloaded).contains(&large));
    let metadata: Value = serde_json::from_str(text(&downloaded).lines().next().unwrap()).unwrap();
    let id = metadata["attachment_id"].as_str().unwrap();
    for extension in ["yaml", "xml", "log", "ics", "html"] {
        u.f.state.db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .update_one(doc! {"_id": &u.f.row.id}, doc! {"$set": {"active_turn.attachments.$[file].label": format!("file.{extension}")}})
            .array_filters(vec![doc! {"file.id": id}]).await.unwrap();
        let first = uploads::read(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            auth.chat.as_ref().unwrap(),
            &json!({"attachment_id": id, "limit": 6000}),
        )
        .await
        .unwrap();
        assert_eq!(first["text"].as_str(), Some(&large[..6000]));
        assert_eq!(first["next_offset"], 6000);
        let second = uploads::read(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            auth.chat.as_ref().unwrap(),
            &json!({"attachment_id": id, "offset": 6000}),
        )
        .await
        .unwrap();
        assert_eq!(second["text"].as_str(), Some(&large[6000..]));
        assert!(second["next_offset"].is_null());
    }
    // Saturation is a bounded, retryable result; cancellation leaves no waiter.
    let full = uploads::byte_budget::reserve(uploads::byte_budget::CAPACITY / 2)
        .await
        .unwrap();
    let busy = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        rpc(
            &u.f,
            &auth,
            "tools/call",
            Some(json!({"name": "nyx__attachment_read", "arguments": {"attachment_id": id}})),
        ),
    )
    .await
    .expect("bounded budget wait");
    assert_error(&busy);
    assert_eq!(payload(&busy)["error"], "attachment_busy");
    assert_eq!(payload(&busy)["retryable"], true);
    drop(full);
    assert_eq!(
        uploads::byte_budget::available_for_tests(),
        uploads::byte_budget::CAPACITY
    );
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_read_misses_preserve_original_error_and_add_only_one_indexed_lookup() {
    let u = setup_raw("raw_file_read_miss").await;
    let auth = authenticate(&u.f).await;
    let chat = auth.chat.as_ref().unwrap();
    let id = Uuid::new_v4().to_string();
    u.f.state.db.run_command(doc! {"profile": 2}).await.unwrap();
    let original = uploads::for_chat(&u.f.state.db, chat, &id)
        .await
        .unwrap_err();
    u.f.state.db.run_command(doc! {"profile": 0}).await.unwrap();
    let profile = u.f.state.db.collection::<bson::Document>("system.profile");
    let conversations = profile
        .count_documents(
            doc! {"command.find": crate::models::assistant_conversation::COLLECTION_NAME},
        )
        .await
        .unwrap();
    u.f.state.db.run_command(doc! {"profile": 2}).await.unwrap();
    let actual = uploads::read(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        chat,
        &json!({"attachment_id": id}),
    )
    .await
    .unwrap_err();
    u.f.state.db.run_command(doc! {"profile": 0}).await.unwrap();
    assert_eq!(actual.to_string(), original.to_string());
    assert_eq!(
        profile
            .count_documents(
                doc! {"command.find": crate::models::assistant_conversation::COLLECTION_NAME}
            )
            .await
            .unwrap(),
        2 * conversations,
        "a missing tool row must not load the thread again"
    );
    let lookup = profile
        .find_one(
            doc! {"command.find": crate::models::assistant_attachment::COLLECTION_NAME,
            "command.filter.origin": "tool"},
        )
        .await
        .unwrap()
        .unwrap();
    let examined = lookup
        .get_i64("docsExamined")
        .unwrap_or_else(|_| i64::from(lookup.get_i32("docsExamined").unwrap()));
    assert_eq!(examined, 0);
    let command = lookup.get_document("command").unwrap();
    assert_eq!(
        command
            .get_document("filter")
            .unwrap()
            .get_str("_id")
            .unwrap(),
        id
    );
    assert_eq!(
        command.get_document("projection").unwrap(),
        &doc! {"_id": 1}
    );
    assert_eq!(
        profile
            .count_documents(
                doc! {"command.find": crate::models::assistant_attachment::COLLECTION_NAME,
                "command.filter.origin": "tool"}
            )
            .await
            .unwrap(),
        1
    );
    // A missing conversation has a distinct original error; preserve that too.
    let mut absent = chat.clone();
    absent.conversation_id = format!("nyxa-{}", Uuid::new_v4().simple());
    let original = uploads::for_chat(&u.f.state.db, &absent, &id)
        .await
        .unwrap_err();
    let actual = uploads::read(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        &absent,
        &json!({"attachment_id": id}),
    )
    .await
    .unwrap_err();
    assert_eq!(actual.to_string(), original.to_string());
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_auto_and_ask_cards_bind_bytes_attachment_and_parameters() {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    use crate::models::assistant_settings::AccessMode;
    let u = setup_raw("raw_cards").await;
    let auth = authenticate(&u.f).await;
    let other = bind_upload(&u.f, b"receipt bytes").await;
    for mode_value in [AccessMode::Nyxmode, AccessMode::AskEveryTime] {
        mode(&u, mode_value).await;
        for meta in [false, true] {
            let response =
                raw_call(&u, &auth, meta, "upload_file", raw_args(&u.attachment_id)).await;
            assert_error(&response);
            let card = payload(&response);
            assert_eq!(card["error"], "acknowledgement_required", "{card}");
            let id = card["acknowledgement_id"].as_str().unwrap();
            let history = acks::history(&u.f.state.db, &u.f.owner, &u.f.row.id)
                .await
                .unwrap();
            let summary = &history.iter().find(|c| c.id == id).unwrap().summary;
            for expected in ["receipt.txt", "13", "GitHub", "upload_file", "report.pdf"] {
                assert!(summary.contains(expected), "{summary}");
            }
            acks::decide(&u.f.state.db, &u.f.owner, &u.f.row.id, id, true)
                .await
                .unwrap();
            let mut confirmed = raw_args(&u.attachment_id);
            confirmed["acknowledgement_id"] = json!(id);
            for changed in [
                json!({"attachment_id":other,"fileName":"report.pdf","acknowledgement_id":id}),
                json!({"attachment_id":u.attachment_id,"fileName":"other.pdf","acknowledgement_id":id}),
            ] {
                let result = raw_call(&u, &auth, meta, "upload_file", changed).await;
                assert_error(&result);
                assert_eq!(payload(&result)["error"], "acknowledgement_invalid");
            }
            replace_upload_bytes(&u, b"changed bytes").await;
            let result = raw_call(&u, &auth, meta, "upload_file", confirmed.clone()).await;
            assert_error(&result);
            assert_eq!(payload(&result)["error"], "acknowledgement_invalid");
            replace_upload_bytes(&u, b"receipt bytes").await;
            let sent = raw_call(&u, &auth, meta, "upload_file", confirmed).await;
            assert_eq!(sent["result"]["isError"], false, "{sent}");
        }
    }
    assert_eq!(u.server.received_requests().await.unwrap().len(), 4);
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_schema_is_always_on_preserves_config_contract_and_denies_non_chat() {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let u = setup_raw("raw_discovery").await;
    let auth = authenticate(&u.f).await;
    let service = loaded(&u, &auth).await;
    let endpoint = service
        .endpoints
        .iter()
        .find(|e| e.name == "upload_file")
        .unwrap();
    let digest = mcp_service::endpoint_contract_digest(endpoint);
    for enabled in [false, true] {
        writes(&u.f, enabled).await;
        let list = rpc(&u.f, &auth, "tools/list", None).await;
        let tool = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "receipts__upload_file")
            .unwrap();
        assert!(
            tool["inputSchema"]["properties"]["attachment_id"].is_object(),
            "{tool}"
        );
        assert!(tool["inputSchema"]["properties"]["body"].is_object());
        assert_eq!(
            tool["inputSchema"]["oneOf"],
            json!([{"required":["body"]},{"required":["attachment_id"]}])
        );
        let config =
            crate::handlers::mcp::get_mcp_config(State(u.f.state.clone()), u.f.auth.clone())
                .await
                .unwrap()
                .0;
        let configured = config
            .services
            .iter()
            .find(|s| s.service_id == u.instance)
            .unwrap();
        assert!(
            configured
                .endpoints
                .iter()
                .any(|ep| ep.name == "upload_file")
        );
        assert_eq!(mcp_service::endpoint_contract_digest(endpoint), digest);
        assert!(mcp_service::build_input_schema(endpoint)["properties"]["body"].is_object());
        let prepared = mcp_service::prepare_chat_proxy_tool_call(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            auth.chat.as_ref(),
            &auth.assistant_operation_scopes,
            &service,
            endpoint,
            &raw_args(&u.attachment_id),
        )
        .await
        .unwrap();
        assert!(prepared.attachment_policy_floor());
    }
    for chat in [None, {
        let mut guest = auth.chat.clone().unwrap();
        guest.guest = true;
        Some(guest)
    }] {
        assert!(
            mcp_service::prepare_chat_proxy_tool_call(
                &u.f.state.db,
                &u.f.state.encryption_keys,
                chat.as_ref(),
                &auth.assistant_operation_scopes,
                &service,
                endpoint,
                &raw_args(&u.attachment_id)
            )
            .await
            .is_err()
        );
        let schemas = crate::services::raw_attachment_tool::discovery_schemas(
            &u.f.state.db,
            chat.as_ref(),
            std::slice::from_ref(&service),
        )
        .await
        .unwrap();
        assert!(schemas.is_empty());
    }
    // Relay tokens can carry the same conversation lineage. They still do
    // not acquire the direct chat key's file capability.
    for method in [
        AuthMethod::Relay,
        AuthMethod::Delegated,
        AuthMethod::ServiceAccount,
        AuthMethod::AccessToken,
    ] {
        let mut caller = auth.clone();
        caller.is_api_key = false;
        caller.auth_method = method;
        let list = rpc(&u.f, &caller, "tools/list", None).await;
        let tool = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "receipts__upload_file")
            .unwrap();
        assert!(
            tool["inputSchema"]["properties"]
                .get("attachment_id")
                .is_none()
        );
        assert!(tool["inputSchema"]["properties"]["body"].is_object());
        for meta in [false, true] {
            assert_error(
                &raw_call(&u, &caller, meta, "upload_file", raw_args(&u.attachment_id)).await,
            );
        }
    }
    assert!(
        mcp_service::prepare_proxy_tool_call(&service, endpoint, &raw_args(&u.attachment_id))
            .is_err()
    );
    assert!(
        mcp_service::prepare_exact_proxy_tool_call(
            &service,
            endpoint,
            &raw_args(&u.attachment_id),
            Some("exact")
        )
        .is_err()
    );
    let mut generic = loaded(&u, &auth).await;
    generic.is_generic_proxy = true;
    assert!(
        mcp_service::prepare_chat_proxy_tool_call(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            auth.chat.as_ref(),
            &auth.assistant_operation_scopes,
            &generic,
            endpoint,
            &raw_args(&u.attachment_id)
        )
        .await
        .is_err()
    );
    assert_no_requests(&u).await;
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_chat_accepts_model_authored_body_and_handle_without_flag_and_refuses_both()
{
    let _budget_guard = uploads::byte_budget::test_guard().await;
    use base64::Engine;
    let u = setup_raw("raw_dual_input").await;
    mode(&u, crate::models::assistant_settings::AccessMode::Autopilot).await;
    writes(&u.f, false).await;
    let auth = authenticate(&u.f).await;
    let service = loaded(&u, &auth).await;
    let endpoint = service
        .endpoints
        .iter()
        .find(|e| e.name == "upload_file")
        .unwrap();
    let note = b"A note written by NyxBot.\n";
    let body = base64::engine::general_purpose::STANDARD.encode(note);
    let body_args = json!({"body":body,"fileName":"notes.txt"});
    let mut both = body_args.clone();
    both["attachment_id"] = json!(u.attachment_id);
    // Neither a body-only call nor the mutually-exclusive-input refusal needs
    // contract, attachment, or flag lookups during preparation.
    u.f.state.db.run_command(doc! {"profile":2}).await.unwrap();
    let legacy = mcp_service::prepare_proxy_tool_call(&service, endpoint, &body_args).unwrap();
    let prepared = mcp_service::prepare_chat_proxy_tool_call(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        auth.chat.as_ref(),
        &auth.assistant_operation_scopes,
        &service,
        endpoint,
        &body_args,
    )
    .await
    .unwrap();
    assert_eq!(
        prepared.operation_descriptor(),
        legacy.operation_descriptor()
    );
    assert!(!prepared.attachment_policy_floor());
    let refusal = mcp_service::prepare_chat_proxy_tool_call(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        auth.chat.as_ref(),
        &auth.assistant_operation_scopes,
        &service,
        endpoint,
        &both,
    )
    .await
    .err()
    .unwrap();
    assert!(refusal.to_string().contains("exactly one"));
    u.f.state.db.run_command(doc! {"profile":0}).await.unwrap();
    assert_eq!(
        u.f.state
            .db
            .collection::<bson::Document>("system.profile")
            .count_documents(doc! {"command.find":{"$exists":true}})
            .await
            .unwrap(),
        0
    );
    drop(prepared);
    for meta in [false, true] {
        let response = raw_call(&u, &auth, meta, "upload_file", both.clone()).await;
        assert_error(&response);
        assert!(response.to_string().contains("exactly one"), "{response}");
        let response = raw_call(&u, &auth, meta, "upload_file", body_args.clone()).await;
        assert_eq!(response["result"]["isError"], false, "{response}");
        let response = raw_call(&u, &auth, meta, "upload_file", raw_args(&u.attachment_id)).await;
        assert_eq!(response["result"]["isError"], false, "{response}");
    }
    let requests = u.server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4);
    for pair in requests.as_chunks::<2>().0 {
        assert_eq!(pair[0].body, note);
        assert_eq!(pair[1].body, b"receipt bytes");
    }
    // Main's separate live-turn RPC gate resolves all personal flags. Prove
    // generic preparation/egress ignores a malformed Lark flag at its own
    // boundary, without changing that existing gate or Lark's flag semantics.
    u.f.state.db.collection::<bson::Document>("feature_flag_overrides")
        .update_one(doc! {"flag_key":crate::services::feature_flag_service::ASSISTANT_ATTACHMENT_WRITES_FLAG_KEY},
            doc! {"$set":{"enabled":"invalid"}}).await.unwrap();
    let args = raw_args(&u.attachment_id);
    let validated = crate::services::raw_attachment_tool::uses_handle(
        &u.f.state.db,
        auth.chat.as_ref(),
        &service,
        endpoint,
        &args,
    )
    .await
    .unwrap()
    .unwrap();
    let materialized = crate::services::raw_attachment_tool::materialize(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        validated,
    )
    .await
    .unwrap();
    assert_eq!(materialized.body.as_ref(), b"receipt bytes");
    let guard = crate::services::assistant_service_execution::HttpEgressGuard::with_attachment(
        None,
        &u.f.state.db,
        &service,
        endpoint,
        Some(&materialized.binding),
    )
    .unwrap();
    guard.revalidate().await.unwrap();
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_specialist_without_service_grant_cannot_discover_file_handles_or_upload() {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    use crate::services::assistant_team_service as team;
    let u = setup_raw("raw_specialist_grants").await;
    let (_, home) = team::create_specialist(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        &u.f.owner,
        team::CreateRequest {
            machines: None,
            logins: None,
            name: "file-worker".into(),
            description: "Move files".into(),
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
    let row = engine::begin_turn(
        &u.f.state.db,
        &u.f.owner,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: Vec::new(),
            agent_id: None,
            conversation_id: Some(home.id),
            text: "Upload the report".into(),
            model: None,
            access_mode: None,
        },
        &u.f.state.encryption_keys,
    )
    .await
    .unwrap();
    let credential = crate::services::assistant_agent_credential_service::load_for_conversation(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        &u.f.owner,
        &row.id,
    )
    .await
    .unwrap()
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("x-api-key", credential.raw_key.parse().unwrap());
    let auth = authenticate_mcp(&u.f.state, &headers, false).await.unwrap();
    let list = rpc(&u.f, &auth, "tools/list", None).await;
    let tool = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "receipts__upload_file")
        .unwrap();
    assert!(
        tool["inputSchema"]["properties"]
            .get("attachment_id")
            .is_none()
    );
    assert!(tool["inputSchema"]["properties"]["body"].is_object());
    for meta in [false, true] {
        assert_error(&raw_call(&u, &auth, meta, "upload_file", raw_args(&u.attachment_id)).await);
    }
    assert_no_requests(&u).await;
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_tool_file_limits_live_turn_fences_and_chunked_roundtrip() {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let u = setup_raw("raw_file_limits").await;
    let auth = authenticate(&u.f).await;
    let chat = auth.chat.as_ref().unwrap();
    let large = vec![0xff; crate::services::attachment_extraction::MAX_BYTES];
    let _reservation = uploads::byte_budget::reserve(large.len()).await.unwrap();
    let note = files::retain(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        chat,
        "large.bin",
        "application/octet-stream",
        &large,
    )
    .await
    .unwrap();
    let meta: Value = serde_json::from_str(note.lines().next().unwrap()).unwrap();
    let id = meta["attachment_id"].as_str().unwrap();
    let mut records =
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_upload::COLLECTION_NAME)
            .find(doc! {"$or":[{"_id":id},{"parent_attachment_id":id}]})
            .await
            .unwrap();
    let mut verified = 0;
    while let Some(row) = futures::TryStreamExt::try_next(&mut records).await.unwrap() {
        crate::services::assistant_record_service::verify_current_attachment(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            &row,
        )
        .await
        .unwrap();
        verified += 1;
    }
    let legacy_root =
        u.f.state
            .db
            .collection::<crate::models::assistant_attachment::AssistantAttachment>(
                crate::models::assistant_attachment::COLLECTION_NAME,
            )
            .find_one(doc! {"_id":id})
            .await
            .unwrap()
            .unwrap();
    let legacy_bytes = crate::services::assistant_record_service::decrypt_image(
        &u.f.state.encryption_keys,
        &legacy_root,
    )
    .await
    .unwrap();
    assert!(legacy_bytes.is_empty());
    assert_ne!(legacy_bytes.len() as i64, legacy_root.size); // Old retirement verifier's expected size.
    assert_eq!(
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_attachment::COLLECTION_NAME)
            .count_documents(doc! {"_id":id,"origin":"user_upload"})
            .await
            .unwrap(),
        0
    ); // Old child verifier's root query.
    assert_eq!(verified, 6); // Root and five 4 MiB encrypted chunks.
    let item = uploads::for_file_egress(&u.f.state.db, chat, id)
        .await
        .unwrap();
    assert_eq!(
        uploads::file_egress_bytes(&u.f.state.db, &u.f.state.encryption_keys, chat, &item)
            .await
            .unwrap()
            .as_slice(),
        large
    );
    assert_eq!(
        engine::read_attachment(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            &chat.user_id,
            &chat.conversation_id,
            id
        )
        .await
        .unwrap()
        .1
        .as_slice(),
        large
    );
    assert!(
        files::retain(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            chat,
            "too-big",
            "application/pdf",
            &vec![0; large.len() + 1]
        )
        .await
        .unwrap()
        .contains("file_exceeds_20_mib")
    );
    for _ in 1..engine::MAX_TURN_FILES {
        files::retain(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            chat,
            "file.bin",
            "application/octet-stream",
            b"bytes",
        )
        .await
        .unwrap();
    }
    let note = files::retain(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        chat,
        "omitted.bin",
        "application/octet-stream",
        b"bytes",
    )
    .await
    .unwrap();
    assert!(note.contains("turn_attachment_limit"));
    assert_eq!(
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_upload::COLLECTION_NAME)
            .count_documents(doc! {"origin":"tool"})
            .await
            .unwrap(),
        8
    );
    // File rows have their own eight-entry budget; all eight image slots remain.
    for index in 0..=engine::MAX_TURN_ATTACHMENTS {
        let image = engine::attach_routed_image(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            &chat.user_id,
            &chat.conversation_id,
            &format!("later-{index}.png"),
            "image/png",
            b"png",
            true,
        )
        .await
        .unwrap();
        assert_eq!(image.is_some(), index < engine::MAX_TURN_ATTACHMENTS);
    }
    let active = engine::get(&u.f.state.db, &u.f.owner, &u.f.row.id)
        .await
        .unwrap()
        .active_turn
        .unwrap();
    assert_eq!(
        active.attachments.len(),
        engine::MAX_TURN_FILES + engine::MAX_TURN_ATTACHMENTS
    );
    assert_eq!(
        active
            .attachments
            .iter()
            .filter(|a| engine::chat_tool_image(a))
            .count(),
        8
    );
    let mut other = chat.clone();
    other.turn_id = Some("other-turn".into());
    assert!(
        uploads::for_file_egress(&u.f.state.db, &other, id)
            .await
            .is_err()
    );
    let mut guest = chat.clone();
    guest.guest = true;
    assert!(
        uploads::read(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            &guest,
            &json!({"attachment_id":id})
        )
        .await
        .is_err()
    );
    u.f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&u.f.row.id},
            doc! {"$set":{"active_turn.stop_requested":true}},
        )
        .await
        .unwrap();
    assert!(
        uploads::for_file_egress(&u.f.state.db, chat, id)
            .await
            .is_err()
    );
    assert!(
        files::retain(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            chat,
            "stopped",
            "application/pdf",
            b"bytes"
        )
        .await
        .is_err()
    );
    u.f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &u.f.row.id},
            doc! {"$set": {"active_turn.stop_requested": false}},
        )
        .await
        .unwrap();
    let row = engine::get(&u.f.state.db, &u.f.owner, &u.f.row.id)
        .await
        .unwrap();
    let reply_id = Uuid::new_v4().to_string();
    engine::finish_turn(
        &u.f.state.db,
        &row,
        &chat.api_key_id,
        &reply_id,
        &engine::TurnResult {
            text: "Files and images are ready.".into(),
            session_id: None,
            response_id: None,
            error: None,
        },
    )
    .await
    .unwrap();
    let reply = engine::messages(&u.f.state.db, &u.f.owner, &u.f.row.id, 10, None)
        .await
        .unwrap()
        .into_iter()
        .find(|message| message.id == reply_id)
        .unwrap();
    assert_eq!(
        reply.attachments.len(),
        16,
        "settlement preserves both bounded sets"
    );
    assert_eq!(
        engine::settled_tool_attachments(
            &u.f.state.db,
            &u.f.owner,
            &u.f.row.id,
            chat.turn_id.as_deref().unwrap()
        )
        .await
        .len(),
        8,
        "image readers filter before their cap"
    );
    let plan = crate::handlers::nyxbot::images::ImageSendPlan::settled(
        &u.f.state.db,
        &u.f.owner,
        &u.f.row.id,
        chat.turn_id.as_deref().unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(plan.attachments.len(), 8);
    assert!(plan.attachments.iter().all(engine::chat_tool_image));
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_final_egress_and_unsupported_paths_refuse_before_provider() {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let u = setup_raw("raw_egress").await;
    let auth = authenticate(&u.f).await;
    let service = loaded(&u, &auth).await;
    let endpoint = service
        .endpoints
        .iter()
        .find(|e| e.name == "upload_file")
        .unwrap();
    let args = raw_args(&u.attachment_id);
    let validated = crate::services::raw_attachment_tool::uses_handle(
        &u.f.state.db,
        auth.chat.as_ref(),
        &service,
        endpoint,
        &args,
    )
    .await
    .unwrap()
    .unwrap();
    let materialized = crate::services::raw_attachment_tool::materialize(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        validated,
    )
    .await
    .unwrap();
    let guard = crate::services::assistant_service_execution::HttpEgressGuard::with_attachment(
        None,
        &u.f.state.db,
        &service,
        endpoint,
        Some(&materialized.binding),
    )
    .unwrap();
    guard.revalidate().await.unwrap();
    let before =
        crate::services::raw_attachment_tool::metadata_identity(&u.f.state.db, &u.attachment_id)
            .await
            .unwrap();
    // Re-encryption changes ciphertext, not authority or the approved buffer.
    replace_upload_bytes(&u, b"receipt bytes").await;
    guard.revalidate().await.unwrap();
    assert_eq!(
        before,
        crate::services::raw_attachment_tool::metadata_identity(&u.f.state.db, &u.attachment_id)
            .await
            .unwrap()
    );
    // Even replacement ciphertext cannot change the immutable materialized body.
    // A subsequent call materializes anew and its card-bound SHA-256 differs.
    replace_upload_bytes(&u, b"changed bytes").await;
    guard.revalidate().await.unwrap();
    assert_eq!(materialized.body.as_ref(), b"receipt bytes");
    let rows =
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_upload::COLLECTION_NAME);
    rows.update_one(doc! {"_id":&u.attachment_id}, doc! {"$inc":{"size":1_i64}})
        .await
        .unwrap();
    assert!(guard.revalidate().await.is_err());
    rows.update_one(doc! {"_id":&u.attachment_id}, doc! {"$inc":{"size":-1_i64}})
        .await
        .unwrap();
    guard.revalidate().await.unwrap();
    let chunk = rows
        .find_one(doc! {"parent_attachment_id":&u.attachment_id})
        .await
        .unwrap()
        .unwrap();
    let old_id = chunk.get_str("_id").unwrap();
    let mut replacement = chunk.clone();
    replacement.insert("_id", Uuid::new_v4().to_string());
    rows.delete_one(doc! {"_id":old_id}).await.unwrap();
    rows.insert_one(replacement).await.unwrap();
    assert!(guard.revalidate().await.is_err());
    drop(guard);
    drop(materialized);
    for execution in ["job_start", "job_poll"] {
        u.f.state
            .db
            .collection::<bson::Document>(service_endpoint::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&endpoint.endpoint_id},
                doc! {"$set":{"execution":execution}},
            )
            .await
            .unwrap();
        assert!(
            mcp_service::prepare_chat_proxy_tool_call(
                &u.f.state.db,
                &u.f.state.encryption_keys,
                auth.chat.as_ref(),
                &auth.assistant_operation_scopes,
                &service,
                endpoint,
                &args
            )
            .await
            .is_err()
        );
    }
    u.f.state
        .db
        .collection::<bson::Document>(service_endpoint::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&endpoint.endpoint_id},
            doc! {"$set":{"execution":"http_operation"}},
        )
        .await
        .unwrap();
    let mut unsupported = endpoint.clone();
    unsupported.async_operation=Some(serde_json::from_value(json!({"status_operation":"status","result_operation":"result","cancel_operation":"cancel","id_field":"id","id_parameter":"id","status_field":"status","success_states":["done"],"failure_states":["error"],"error_field":null})).unwrap());
    assert!(
        mcp_service::prepare_chat_proxy_tool_call(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            auth.chat.as_ref(),
            &auth.assistant_operation_scopes,
            &service,
            &unsupported,
            &args
        )
        .await
        .is_err()
    );
    for content_type in ["text/plain", "multipart/form-data"] {
        unsupported.async_operation = None;
        unsupported.request_body_schema = Some(json!({"type":"string"}));
        unsupported.request_content_type = Some(content_type.into());
        assert!(
            mcp_service::prepare_chat_proxy_tool_call(
                &u.f.state.db,
                &u.f.state.encryption_keys,
                auth.chat.as_ref(),
                &auth.assistant_operation_scopes,
                &service,
                &unsupported,
                &args
            )
            .await
            .is_err()
        );
    }
    let instance =
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME)
            .find_one(doc! {"_id":&u.instance})
            .await
            .unwrap()
            .unwrap();
    u.f.state
        .db
        .collection::<bson::Document>(crate::models::user_endpoint::COLLECTION_NAME)
        .update_one(
            doc! {"_id":instance.get_str("endpoint_id").unwrap()},
            doc! {"$set":{"openapi_spec_url":"https://example.invalid/instance.json"}},
        )
        .await
        .unwrap();
    assert!(
        mcp_service::prepare_chat_proxy_tool_call(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            auth.chat.as_ref(),
            &auth.assistant_operation_scopes,
            &service,
            endpoint,
            &args
        )
        .await
        .is_err()
    );
    assert!(
        crate::services::raw_attachment_tool::discovery_schemas(
            &u.f.state.db,
            auth.chat.as_ref(),
            std::slice::from_ref(&service)
        )
        .await
        .unwrap()
        .is_empty()
    );
    assert_no_requests(&u).await;
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_binary_response_limits_preserve_the_original_reader() {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let mut u = setup_raw("raw_response_limits").await;
    // Both readers compare the same loopback response, including its complete body.
    u.f.state.http_client = reqwest::Client::builder().no_proxy().build().unwrap();
    let auth = authenticate(&u.f).await;
    let mut ordinary = auth.clone();
    ordinary.chat = None;
    for (bytes, budget_full) in [
        (
            vec![b'x'; crate::services::attachment_extraction::MAX_BYTES + 1],
            false,
        ),
        (
            [
                b"{\"text\":\"".to_vec(),
                vec![b'x'; crate::services::attachment_extraction::MAX_BYTES],
                b"\"}".to_vec(),
            ]
            .concat(),
            false,
        ),
        (vec![0xff; 100], true),
        (b"{\"text\":\"mislabeled JSON\"}".to_vec(), true),
    ] {
        u.server.reset().await;
        Mock::given(method("GET"))
            .and(path("/open-apis/download"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header(
                        "content-type",
                        "application/octet-stream; charset=windows-1252",
                    )
                    .set_body_bytes(bytes),
            )
            .mount(&u.server)
            .await;
        let all = if budget_full {
            Some(
                uploads::byte_budget::reserve(uploads::byte_budget::CAPACITY / 2)
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        let expected = raw_call(&u, &ordinary, false, "download_file", json!({})).await;
        assert_eq!(
            expected["result"]["isError"],
            false,
            "ordinary body read failed: {}",
            text(&expected)
        );
        for meta in [false, true] {
            let result = raw_call(&u, &auth, meta, "download_file", json!({})).await;
            assert_legacy_chat_projection(&u, &auth, meta, &result, text(&expected)).await;
        }
        drop(all);
    }
    assert_eq!(
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_upload::COLLECTION_NAME)
            .count_documents(doc! {"origin":"tool"})
            .await
            .unwrap(),
        0
    );
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_legacy_arguments_and_exact_descriptors_keep_original_parser() {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let u = setup_raw("raw_legacy_arguments").await;
    let auth = authenticate(&u.f).await;
    let service = loaded(&u, &auth).await;
    let endpoint = service
        .endpoints
        .iter()
        .find(|e| e.name == "upload_file")
        .unwrap();
    let mut json_endpoint = endpoint.clone();
    json_endpoint.request_content_type = Some("application/json".into());
    json_endpoint.request_body_schema =
        Some(json!({"type":"object","properties":{"attachment_id":{"type":"string"}}}));
    let args = json!({"attachment_id":"provider-owned-id","fileName":"report.pdf"});
    for chat in [None, auth.chat.as_ref()] {
        let before = mcp_service::prepare_proxy_tool_call(&service, &json_endpoint, &args).unwrap();
        let after = mcp_service::prepare_chat_proxy_tool_call(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            chat,
            &auth.assistant_operation_scopes,
            &service,
            &json_endpoint,
            &args,
        )
        .await
        .unwrap();
        assert_eq!(before.operation_descriptor(), after.operation_descriptor());
        let exact =
            mcp_service::prepare_exact_proxy_tool_call(&service, &json_endpoint, &args, None)
                .unwrap();
        assert_eq!(before.operation_descriptor(), exact.operation_descriptor());
    }
    // Ineligible callers keep the original parser even with an undeclared
    // attachment_id alongside a real base64 body. Eligible chat calls refuse both.
    let args = json!({"attachment_id":"ordinary-provider-value","body":"JVBERi3/","fileName":"report.pdf"});
    let before = mcp_service::prepare_proxy_tool_call(&service, endpoint, &args);
    let mut guest = auth.chat.clone().unwrap();
    guest.guest = true;
    for chat in [None, Some(&guest)] {
        let after = mcp_service::prepare_chat_proxy_tool_call(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            chat,
            &auth.assistant_operation_scopes,
            &service,
            endpoint,
            &args,
        )
        .await;
        match (&before, after) {
            (Ok(before), Ok(after)) => {
                assert_eq!(before.operation_descriptor(), after.operation_descriptor());
            }
            (Err(before), Err(after)) => assert_eq!(before.to_string(), after.to_string()),
            _ => panic!("legacy parser result changed"),
        }
    }
    for enabled in [false, true] {
        writes(&u.f, enabled).await;
        assert!(
            crate::services::raw_attachment_tool::uses_handle(
                &u.f.state.db,
                None,
                &service,
                endpoint,
                &raw_args(&u.attachment_id)
            )
            .await
            .unwrap()
            .is_none()
        );
        assert!(
            crate::services::raw_attachment_tool::uses_handle(
                &u.f.state.db,
                auth.chat.as_ref(),
                &service,
                &json_endpoint,
                &args
            )
            .await
            .unwrap()
            .is_none()
        );
    }
    mode(&u, crate::models::assistant_settings::AccessMode::Autopilot).await;
    u.f.state.db.collection::<bson::Document>(service_endpoint::COLLECTION_NAME)
        .update_one(doc! {"_id":&endpoint.endpoint_id},doc! {"$set":{"request_content_type":"application/json","request_body_schema":{"type":"object","properties":{"attachment_id":{"type":"string"}}}}}).await.unwrap();
    for method in [
        AuthMethod::ApiKey,
        AuthMethod::AccessToken,
        AuthMethod::Delegated,
    ] {
        let mut caller = auth.clone();
        caller.auth_method = method;
        caller.chat = None;
        let response = raw_call(
            &u,
            &caller,
            false,
            "upload_file",
            json!({"attachment_id":"provider-owned-id","fileName":"report.pdf"}),
        )
        .await;
        assert_eq!(response["result"]["isError"], false, "{response}");
    }
    for request in u.server.received_requests().await.unwrap() {
        assert_eq!(
            serde_json::from_slice::<Value>(&request.body).unwrap(),
            json!({"attachment_id":"provider-owned-id"})
        );
    }
    u.f.state.db.drop().await.unwrap();
}

type ObservedFinds = std::sync::Arc<std::sync::Mutex<Vec<(String, Option<bson::Document>)>>>;

/// A second handle to `db` that records every `find` it sends (collection and
/// projection). Counting through command monitoring is exact, unlike
/// `system.profile`, which MongoDB may drop records from under load (#2676).
async fn monitored_finds(db: &mongodb::Database) -> (mongodb::Database, ObservedFinds) {
    use mongodb::event::{EventHandler, command::CommandEvent};
    let finds = ObservedFinds::default();
    let observed = finds.clone();
    let mut options =
        mongodb::options::ClientOptions::parse(crate::test_utils::selected_test_database_uri())
            .await
            .unwrap();
    options.command_event_handler = Some(EventHandler::callback(move |event| {
        if let CommandEvent::Started(event) = event
            && let Ok(collection) = event.command.get_str("find")
        {
            let projection = event.command.get_document("projection").ok().cloned();
            observed
                .lock()
                .unwrap()
                .push((collection.to_owned(), projection));
        }
    }));
    let db = mongodb::Client::with_options(options)
        .unwrap()
        .database(db.name());
    (db, finds)
}

#[tokio::test]
async fn raw_attachment_discovery_batches_reads_ignores_flags_and_lookup_failure_keeps_schemas() {
    let u = setup_raw("raw_discovery_compatibility").await;
    let auth = authenticate(&u.f).await;
    let mut row = u.endpoint.clone();
    row.id = Uuid::new_v4().to_string();
    row.name = "upload_second_file".into();
    u.f.state
        .db
        .collection::<ServiceEndpoint>(service_endpoint::COLLECTION_NAME)
        .insert_one(row)
        .await
        .unwrap();
    let service = loaded(&u, &auth).await;
    let (db, finds) = monitored_finds(&u.f.state.db).await;
    let count = |name: &str| {
        finds
            .lock()
            .unwrap()
            .iter()
            .filter(|(collection, _)| collection == name)
            .count()
    };
    for (chat, services) in [
        (None, std::slice::from_ref(&service)),
        (auth.chat.as_ref(), &[][..]),
    ] {
        assert!(
            crate::services::raw_attachment_tool::discovery_schemas(&db, chat, services)
                .await
                .unwrap()
                .is_empty()
        );
    }
    assert!(finds.lock().unwrap().is_empty());
    let schemas = crate::services::raw_attachment_tool::discovery_schemas(
        &db,
        auth.chat.as_ref(),
        std::slice::from_ref(&service),
    )
    .await
    .unwrap();
    assert_eq!(schemas.len(), 2);
    assert_eq!(count("feature_flag_overrides"), 0);
    assert_eq!(count(service_endpoint::COLLECTION_NAME), 1);
    // Generic discovery never reads the Lark-only attachment-write flag.
    u.f.state.db.collection::<bson::Document>("feature_flag_overrides")
        .update_one(doc!{"flag_key":crate::services::feature_flag_service::ASSISTANT_ATTACHMENT_WRITES_FLAG_KEY},doc!{"$set":{"enabled":"invalid"}}).await.unwrap();
    for response in [
        rpc(&u.f, &auth, "tools/list", None).await,
        rpc(
            &u.f,
            &auth,
            "tools/call",
            Some(json!({"name":"nyx__search_tools","arguments":{"query":"upload"}})),
        )
        .await,
    ] {
        assert!(response.get("error").is_none(), "{response}");
        assert_ne!(response["result"]["isError"], true, "{response}");
        assert!(
            !response.to_string().contains("Failed to load tools"),
            "{response}"
        );
        assert!(
            response
                .to_string()
                .contains("File attachment ID from this owner conversation")
        );
    }
    // Fail the optional batch's endpoint deserialization after the ordinary
    // catalog has loaded. The shared discovery boundary used by list/search
    // must return no overrides, so both render the original base64 schema.
    u.f.state
        .db
        .collection::<bson::Document>(service_endpoint::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&u.endpoint.id},
            doc! {"$set":{"request_body_required":"invalid"}},
        )
        .await
        .unwrap();
    assert!(
        crate::services::raw_attachment_tool::discovery_schemas(
            &u.f.state.db,
            auth.chat.as_ref(),
            std::slice::from_ref(&service),
        )
        .await
        .unwrap()
        .is_empty()
    );
    for endpoint in &service.endpoints {
        assert_eq!(
            mcp_service::build_input_schema(endpoint)["properties"].get("attachment_id"),
            None
        );
    }
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_missing_text_and_image_mimes_ignore_file_budget_and_nonchat_pdf_is_unchanged()
 {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let u = setup_raw("raw_response_compatibility").await;
    let auth = authenticate(&u.f).await;
    let large = vec![b'x'; crate::services::attachment_extraction::MAX_BYTES + 1];
    let budget = uploads::byte_budget::reserve(uploads::byte_budget::CAPACITY / 2)
        .await
        .unwrap();
    for mime in [
        None,
        Some("text/plain"),
        Some("application/json"),
        Some("image/svg+xml"),
        Some("image/png"),
        Some("image/jpeg"),
        Some("image/gif"),
        Some("image/webp"),
    ] {
        u.server.reset().await;
        let mut response = ResponseTemplate::new(200).set_body_bytes(large.clone());
        if let Some(mime) = mime {
            response = response.insert_header("content-type", mime);
        }
        Mock::given(method("GET"))
            .and(path("/open-apis/download"))
            .respond_with(response)
            .mount(&u.server)
            .await;
        let result = raw_call(&u, &auth, false, "download_file", json!({})).await;
        assert_legacy_chat_projection(&u, &auth, false, &result, &String::from_utf8_lossy(&large))
            .await;
    }
    drop(budget);
    u.server.reset().await;
    let bytes = b"%PDF-\xff\x00".to_vec();
    Mock::given(method("GET"))
        .and(path("/open-apis/download"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/pdf")
                .set_body_bytes(bytes.clone()),
        )
        .mount(&u.server)
        .await;
    for method in [
        AuthMethod::ApiKey,
        AuthMethod::AccessToken,
        AuthMethod::Delegated,
        AuthMethod::ServiceAccount,
        AuthMethod::Relay,
    ] {
        let mut plain = auth.clone();
        plain.chat = None;
        plain.auth_method = method;
        let result = raw_call(&u, &plain, false, "download_file", json!({})).await;
        assert_eq!(text(&result), String::from_utf8_lossy(&bytes));
    }
    assert_eq!(
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_attachment::COLLECTION_NAME)
            .count_documents(doc! {"origin":"tool"})
            .await
            .unwrap(),
        0
    );
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_inline_files_keep_legacy_root_payload_without_auth_document_writes() {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let u = setup_raw("raw_inline_compatibility").await;
    let auth = authenticate(&u.f).await;
    let keys =
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::api_key::COLLECTION_NAME);
    let credentials =
        u.f.state.db.collection::<bson::Document>(
            crate::models::assistant_agent_credential::COLLECTION_NAME,
        );
    let key_before = keys
        .find_one(doc! {"_id":&u.f.chat.api_key_id})
        .await
        .unwrap()
        .unwrap();
    let credential_before = credentials
        .find_one(doc! {"api_key_id":&u.f.chat.api_key_id})
        .await
        .unwrap()
        .unwrap();
    let bytes = vec![0xff; crate::services::assistant_tool_files::INLINE_LIMIT];
    let _reservation = uploads::byte_budget::reserve(bytes.len()).await.unwrap();
    u.f.state.db.run_command(doc! {"profile":2}).await.unwrap();
    let note = files::retain(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        auth.chat.as_ref().unwrap(),
        "inline.pdf",
        "application/pdf",
        &bytes,
    )
    .await
    .unwrap();
    u.f.state.db.run_command(doc! {"profile":0}).await.unwrap();
    let auth_namespaces: Vec<_> = [
        crate::models::api_key::COLLECTION_NAME,
        crate::models::assistant_agent_credential::COLLECTION_NAME,
    ]
    .iter()
    .map(|name| format!("{}.{}", u.f.state.db.name(), name))
    .collect();
    assert_eq!(
        u.f.state
            .db
            .collection::<bson::Document>("system.profile")
            .count_documents(doc! {
                "$or":[{"command.update":{"$in":[crate::models::api_key::COLLECTION_NAME,
                    crate::models::assistant_agent_credential::COLLECTION_NAME]}},
                    {"op":"update","ns":{"$in":auth_namespaces}}]
            })
            .await
            .unwrap(),
        0
    );
    let meta: Value = serde_json::from_str(note.lines().next().unwrap()).unwrap();
    let id = meta["attachment_id"].as_str().unwrap();
    let row =
        u.f.state
            .db
            .collection::<crate::models::assistant_attachment::AssistantAttachment>(
                crate::models::assistant_attachment::COLLECTION_NAME,
            )
            .find_one(doc! {"_id":id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        crate::services::assistant_record_service::decrypt_image(&u.f.state.encryption_keys, &row)
            .await
            .unwrap()
            .as_slice(),
        bytes
    );
    let raw = bson::to_document(&row).unwrap();
    assert!(bson::to_vec(&raw).unwrap().len() < 16 * 1024 * 1024);
    assert_eq!(row.chunks, 0);
    let mut legacy = raw.clone();
    legacy.remove("chunks");
    assert_eq!(
        bson::from_document::<crate::models::assistant_attachment::AssistantAttachment>(legacy)
            .unwrap()
            .chunks,
        0
    );
    crate::services::assistant_record_service::verify_current_attachment(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        &raw,
    )
    .await
    .unwrap();
    assert_eq!(
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_attachment::COLLECTION_NAME)
            .count_documents(doc! {"parent_attachment_id":id})
            .await
            .unwrap(),
        0
    );
    let key_after = keys
        .find_one(doc! {"_id":&u.f.chat.api_key_id})
        .await
        .unwrap()
        .unwrap();
    let credential_after = credentials
        .find_one(doc! {"api_key_id":&u.f.chat.api_key_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(key_before, key_after);
    assert_eq!(credential_before, credential_after);
    assert!(
        uploads::for_egress(&u.f.state.db, auth.chat.as_ref().unwrap(), id)
            .await
            .is_err()
    );
    assert!(
        uploads::chat_bytes(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            auth.chat.as_ref().unwrap(),
            id,
            true
        )
        .await
        .is_err()
    );
    assert!(
        uploads::for_file_egress(&u.f.state.db, auth.chat.as_ref().unwrap(), id)
            .await
            .is_ok()
    );
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_candidate_text_is_identical_to_legacy_reqwest_decoding() {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let u = setup_raw("raw_candidate_text").await;
    let auth = authenticate(&u.f).await;
    let mut ordinary = auth.clone();
    ordinary.chat = None;
    for (mime, bytes) in [
        (
            "application/x-amz-json-1.0",
            b"{\"TableNames\":[\"one\"]}".as_slice(),
        ),
        (
            "application/x-amz-json-1.1",
            b"{\"TableNames\":[\"two\"]}".as_slice(),
        ),
        (
            "application/jwt",
            b"eyJhbGciOiJIUzI1NiJ9.e30.signature".as_slice(),
        ),
        (
            "application/x-javascript",
            b"console.log('hello');".as_slice(),
        ),
        (
            "application/octet-stream",
            b"{\"mislabelled\":true}".as_slice(),
        ),
        (
            "application/octet-stream",
            b"\xef\xbb\xbf{\"bom\":true}".as_slice(),
        ),
        (
            "application/octet-stream; charset=windows-1252",
            "caf\u{e9}".as_bytes(),
        ),
        (
            "application/octet-stream; charset=utf-16le",
            b"\xff\xfeh\0i\0".as_slice(),
        ),
        (
            "application/octet-stream; charset=windows-1252",
            b"caf\xe9".as_slice(),
        ),
    ] {
        u.server.reset().await;
        Mock::given(method("GET"))
            .and(path("/open-apis/download"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", mime)
                    .set_body_bytes(bytes),
            )
            .mount(&u.server)
            .await;
        let expected = raw_call(&u, &ordinary, false, "download_file", json!({})).await;
        // UTF-8 candidates take the buffered fallback. Invalid UTF-8 is a file
        // when capture is available, and takes the original reader under pressure.
        if std::str::from_utf8(bytes).is_ok() {
            for meta in [false, true] {
                let result = raw_call(&u, &auth, meta, "download_file", json!({})).await;
                assert_eq!(text(&result), text(&expected), "{mime}");
            }
        }
        let all = uploads::byte_budget::reserve(uploads::byte_budget::CAPACITY / 2)
            .await
            .unwrap();
        let result = raw_call(&u, &auth, false, "download_file", json!({})).await;
        assert_eq!(text(&result), text(&expected), "{mime}");
        drop(all);
    }
    assert_eq!(
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_attachment::COLLECTION_NAME)
            .count_documents(doc! {"origin":"tool"})
            .await
            .unwrap(),
        0
    );
    // Content-Disposition explicitly turns otherwise textual octet-stream data
    // into a file. The retained bytes must still equal the provider response.
    for (disposition, bytes) in [
        (Some("attachment"), b"{\"mislabelled\":true}".as_slice()),
        (
            Some("inline; filename=reply.json"),
            b"{\"mislabelled\":true}".as_slice(),
        ),
        (
            Some("inline; filename*=UTF-8''reply.json"),
            b"{\"mislabelled\":true}".as_slice(),
        ),
        (None, b"caf\xe9".as_slice()),
    ] {
        u.server.reset().await;
        let mut template = ResponseTemplate::new(200)
            .insert_header(
                "content-type",
                "application/octet-stream; charset=windows-1252",
            )
            .set_body_bytes(bytes);
        if let Some(disposition) = disposition {
            template = template.insert_header("content-disposition", disposition);
        }
        Mock::given(method("GET"))
            .and(path("/open-apis/download"))
            .respond_with(template)
            .mount(&u.server)
            .await;
        let result = raw_call(&u, &auth, false, "download_file", json!({})).await;
        let metadata_text = if let Ok(legacy_text) = std::str::from_utf8(bytes) {
            text(&result)
                .strip_prefix(&format!("{legacy_text}\n"))
                .expect("short UTF-8 files preserve the original text")
                .split_once(" Use attachment_id")
                .unwrap()
                .0
        } else {
            text(&result).lines().next().unwrap()
        };
        let meta: Value = serde_json::from_str(metadata_text).unwrap();
        let id = meta["attachment_id"].as_str().unwrap();
        assert_eq!(
            engine::read_attachment(
                &u.f.state.db,
                &u.f.state.encryption_keys,
                &u.f.owner,
                &u.f.row.id,
                id
            )
            .await
            .unwrap()
            .1
            .as_slice(),
            bytes
        );
    }
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_invalid_contract_is_clear_and_preparation_validates_once() {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let u = setup_raw("raw_validation_once").await;
    let auth = authenticate(&u.f).await;
    let service = loaded(&u, &auth).await;
    let endpoint = service
        .endpoints
        .iter()
        .find(|e| e.name == "upload_file")
        .unwrap();
    let args = raw_args(&u.attachment_id);
    let (db, finds) = monitored_finds(&u.f.state.db).await;
    let count = |name: &str| {
        finds
            .lock()
            .unwrap()
            .iter()
            .filter(|(collection, _)| collection == name)
            .count()
    };
    let validated = crate::services::raw_attachment_tool::uses_handle(
        &db,
        auth.chat.as_ref(),
        &service,
        endpoint,
        &args,
    )
    .await
    .unwrap()
    .unwrap();
    let prepared = crate::services::raw_attachment_tool::materialize(
        &db,
        &u.f.state.encryption_keys,
        validated,
    )
    .await
    .unwrap();
    assert_eq!(count(service_endpoint::COLLECTION_NAME), 1);
    assert_eq!(count("feature_flag_overrides"), 0);
    // All three identity snapshots (before/after materialization and final egress)
    // project only metadata; no payload or key-rotation metadata is fetched.
    let guard = crate::services::assistant_service_execution::HttpEgressGuard::with_attachment(
        None,
        &db,
        &service,
        endpoint,
        Some(&prepared.binding),
    )
    .unwrap();
    guard.revalidate().await.unwrap();
    let snapshots: Vec<_> = finds
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(collection, projection)| {
            let projection = projection.as_ref()?;
            (collection == crate::models::assistant_attachment::COLLECTION_NAME
                && projection.get_i32("chunk_index") == Ok(1))
            .then(|| projection.clone())
        })
        .collect();
    assert_eq!(snapshots.len(), 3);
    for projection in snapshots {
        for field in [
            "data_encrypted",
            "text_encrypted",
            "secret_context_versions",
        ] {
            assert!(!projection.contains_key(field));
        }
    }
    assert_eq!(count(service_endpoint::COLLECTION_NAME), 2);
    assert_eq!(count("feature_flag_overrides"), 0);
    drop(guard);
    drop(prepared);
    let endpoints =
        u.f.state
            .db
            .collection::<bson::Document>(service_endpoint::COLLECTION_NAME);
    endpoints
        .update_one(
            doc! {"_id":&endpoint.endpoint_id},
            doc! {"$set":{"publication":"draft"}},
        )
        .await
        .unwrap();
    let refusal = mcp_service::prepare_chat_proxy_tool_call(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        auth.chat.as_ref(),
        &auth.assistant_operation_scopes,
        &service,
        endpoint,
        &args,
    )
    .await
    .err()
    .unwrap();
    assert!(
        refusal
            .to_string()
            .contains("File uploads by attachment_id are unavailable")
    );
    assert!(!refusal.to_string().contains("base64"));
    // Ineligible callers still get precisely the old parser; flag state does
    // not change the clear contract refusal for eligible chat callers.
    let expected = mcp_service::prepare_proxy_tool_call(&service, endpoint, &args)
        .err()
        .unwrap()
        .to_string();
    for enabled in [false, true] {
        writes(&u.f, enabled).await;
        if enabled {
            u.f.state.db.collection::<bson::Document>("feature_flag_overrides")
                .update_one(doc!{"flag_key":crate::services::feature_flag_service::ASSISTANT_ATTACHMENT_WRITES_FLAG_KEY},
                    doc!{"$set":{"enabled":"invalid"}}).await.unwrap();
        }
        for chat in [None, auth.chat.as_ref()] {
            let actual = mcp_service::prepare_chat_proxy_tool_call(
                &u.f.state.db,
                &u.f.state.encryption_keys,
                chat,
                &auth.assistant_operation_scopes,
                &service,
                endpoint,
                &args,
            )
            .await
            .err()
            .unwrap();
            if chat.is_none() {
                assert_eq!(actual.to_string(), expected);
            } else {
                assert!(
                    actual
                        .to_string()
                        .contains("File uploads by attachment_id are unavailable")
                );
            }
        }
    }
    assert_no_requests(&u).await;
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_non_raster_images_are_opaque_and_image_wildcards_refuse() {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let u = setup_raw("raw_opaque_image").await;
    let auth = authenticate(&u.f).await;
    Mock::given(method("GET"))
        .and(path("/open-apis/download"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/tiff")
                .set_body_bytes(b"II\x2a\x00\xff\x00".as_slice()),
        )
        .mount(&u.server)
        .await;
    let result = raw_call(&u, &auth, false, "download_file", json!({})).await;
    let metadata: Value = serde_json::from_str(text(&result).lines().next().unwrap()).unwrap();
    assert_eq!(metadata["type"], "application/octet-stream");
    let id = metadata["attachment_id"].as_str().unwrap();
    assert!(
        uploads::chat_bytes(
            &u.f.state.db,
            &u.f.state.encryption_keys,
            auth.chat.as_ref().unwrap(),
            id,
            true
        )
        .await
        .is_err()
    );
    u.f.state
        .db
        .collection::<bson::Document>(service_endpoint::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&u.endpoint.id},
            doc! {"$set":{"request_content_type":"image/*"}},
        )
        .await
        .unwrap();
    let result = raw_call(&u, &auth, false, "upload_file", raw_args(id)).await;
    assert_error(&result);
    assert_eq!(
        u.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method.as_str() == "POST")
            .count(),
        0
    );
    u.f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_large_candidate_fallbacks_use_large_result_parts_and_legacy_decoder() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = setup_raw("raw_large_result_composition").await;
    let auth = authenticate(&u.f).await;
    let mut ordinary = auth.clone();
    ordinary.chat = None;
    // Exercise buffered UTF-8/BOM/charset fallbacks and the unbuffered reader
    // under full budget pressure, through both direct and universal dispatch.
    for (mime, bytes, budget_full) in [
        (
            "application/x-amz-json-1.0",
            format!("{{\"items\":\"{}\"}}", "正文😀".repeat(3500)).into_bytes(),
            false,
        ),
        (
            "application/octet-stream",
            [b"\xef\xbb\xbf".as_slice(), "正文😀".repeat(3500).as_bytes()].concat(),
            false,
        ),
        (
            "application/octet-stream; charset=windows-1252",
            "caf\u{e9}".repeat(4000).into_bytes(),
            false,
        ),
        (
            "application/octet-stream; charset=windows-1252",
            b"caf\xe9".repeat(4000),
            true,
        ),
    ] {
        u.server.reset().await;
        Mock::given(method("GET"))
            .and(path("/open-apis/download"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", mime)
                    .set_body_bytes(bytes),
            )
            .mount(&u.server)
            .await;
        let expected = raw_call(&u, &ordinary, false, "download_file", json!({})).await;
        let budget = if budget_full {
            Some(
                uploads::byte_budget::reserve(uploads::byte_budget::CAPACITY / 2)
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        for meta in [false, true] {
            let result = raw_call(&u, &auth, meta, "download_file", json!({})).await;
            assert_legacy_chat_projection(&u, &auth, meta, &result, text(&expected)).await;
        }
        drop(budget);
    }
    assert_eq!(
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_attachment::COLLECTION_NAME)
            .count_documents(doc! {"origin":"tool"})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        u.server.received_requests().await.unwrap().len(),
        3,
        "Part reads must not repeat the provider request"
    );
    u.f.state.db.drop().await.unwrap();
}

async fn setup_google_workspace_drive(
    f: &Fixture,
    drive: &MockServer,
    slug: &str,
    catalog_slug: &str,
    mounted_spec_url: Option<String>,
) -> (DownstreamService, String) {
    let spec_path = catalog_spec_registry::spec_path_for_slug(catalog_slug).unwrap();
    let default_spec_url = format!("https://api.nyxid.ai{spec_path}");
    let mut catalog = downstream_service::test_helpers::dummy_service();
    catalog.id = Uuid::new_v4().to_string();
    catalog.name = if catalog_slug == "api-google-workspace" {
        "Google Workspace".into()
    } else {
        "Google Drive".into()
    };
    catalog.slug = catalog_slug.into();
    catalog.created_by = "system".into();
    catalog.base_url = drive.uri();
    catalog.openapi_spec_url = Some(default_spec_url.clone());
    if let Some(product) = crate::services::google_workspace::GoogleProduct::from_slug(catalog_slug)
    {
        catalog.proxy_operation_policy = Some(product.operation_policy().unwrap());
        if product.has_editor_destinations() {
            catalog.destination_targets = std::collections::BTreeMap::from([
                ("docs".into(), drive.uri()),
                ("sheets".into(), drive.uri()),
                ("slides".into(), drive.uri()),
            ]);
        }
    }
    f.state
        .db
        .collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&catalog)
        .await
        .unwrap();
    let instance = connected(&f.state.db, &f.owner, slug, &drive.uri()).await;
    f.state
        .db
        .collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &instance},
            doc! {"$set": {"catalog_service_id": &catalog.id}},
        )
        .await
        .unwrap();
    let user_service = f
        .state
        .db
        .collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME)
        .find_one(doc! {"_id": &instance})
        .await
        .unwrap()
        .unwrap();
    let endpoint_id = user_service.get_str("endpoint_id").unwrap();
    f.state
        .db
        .collection::<bson::Document>(crate::models::user_endpoint::COLLECTION_NAME)
        .update_one(
            doc! {"_id": endpoint_id},
            doc! {"$set": {"openapi_spec_url": mounted_spec_url.unwrap_or(default_spec_url)}},
        )
        .await
        .unwrap();
    let spec = catalog_spec_registry::spec_for_slug(&catalog.slug).unwrap();
    for input in catalog_spec_sync::destination_endpoint_inputs(&catalog, &spec).unwrap() {
        let row = service_endpoint_service::endpoint_from_input(
            &catalog.id,
            input,
            PublicationState::Published,
        );
        f.state
            .db
            .collection::<ServiceEndpoint>(service_endpoint::COLLECTION_NAME)
            .insert_one(&row)
            .await
            .unwrap();
    }
    (catalog, instance)
}

fn valid_receipt_png() -> Vec<u8> {
    let img = image::ImageBuffer::<image::Rgba<u8>, Vec<u8>>::from_pixel(
        2,
        2,
        image::Rgba([42, 99, 128, 255]),
    );
    let mut bytes = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Png,
    )
    .unwrap();
    bytes
}

#[tokio::test]
async fn raw_attachment_inherited_default_hosted_catalog_spec_allows_upload_while_custom_mounts_stay_excluded()
 {
    use wiremock::matchers::query_param;
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let f = orchestrator_fixture("raw_inherited_hosted_spec_3249").await;
    writes(&f, true).await;
    let drive = MockServer::start().await;
    let photo = valid_receipt_png();
    let photo_item = uploads::upload(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        &f.row.id,
        "receipt.png",
        photo.clone(),
    )
    .await
    .unwrap();
    let user_msg = f
        .state
        .db
        .collection::<bson::Document>(crate::models::assistant_message::COLLECTION_NAME)
        .find_one(doc! {"conversation_id": &f.row.id, "role": "user"})
        .await
        .unwrap()
        .unwrap();
    let mut session = f.state.db.client().start_session().await.unwrap();
    session.start_transaction().await.unwrap();
    uploads::bind(
        &f.state.db,
        &f.owner,
        &f.row.id,
        user_msg.get_str("_id").unwrap(),
        std::slice::from_ref(&photo_item.id),
        &mut session,
    )
    .await
    .unwrap();
    session.commit_transaction().await.unwrap();
    let attachment_id = photo_item.id;
    let (_catalog, instance) = setup_google_workspace_drive(
        &f,
        &drive,
        "api-google-workspace",
        "api-google-workspace",
        None,
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/upload/drive/v3/files"))
        .and(query_param("uploadType", "media"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id": "file_ws_1", "name": "receipt.png"})),
        )
        .mount(&drive)
        .await;

    let auth = authenticate(&f).await;
    let listed = rpc(&f, &auth, "tools/list", None).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    for op in ["drive_upload_file", "drive_upload_file_content"] {
        let tool = tools
            .iter()
            .find(|t| t["name"] == format!("api-google-workspace__{op}"))
            .unwrap_or_else(|| panic!("missing {op} in tools/list"));
        assert_eq!(
            tool["inputSchema"]["properties"]["attachment_id"]["type"], "string",
            "{op} must expose attachment_id on default inherited hosted catalog spec: {tool}"
        );
        let row =
            chat_authority_tests::signature_row(&f, &format!("api-google-workspace__{op}")).await;
        assert!(
            row["signature"]
                .as_str()
                .unwrap()
                .ends_with("Promise<Record<string, unknown>>"),
            "{row}"
        );
    }

    let pending = rpc(
        &f,
        &auth,
        "tools/call",
        Some(json!({
            "name": "api-google-workspace__drive_upload_file",
            "arguments": {"uploadType": "media", "attachment_id": attachment_id}
        })),
    )
    .await;
    assert_error(&pending);
    let pending_body = payload(&pending);
    assert_eq!(pending_body["error"], "acknowledgement_required");
    let ack_id = pending_body["acknowledgement_id"].as_str().unwrap();
    acks::decide(&f.state.db, &f.owner, &f.row.id, ack_id, true)
        .await
        .unwrap();
    let uploaded = rpc(
        &f,
        &auth,
        "tools/call",
        Some(json!({
            "name": "api-google-workspace__drive_upload_file",
            "arguments": {"uploadType": "media", "attachment_id": attachment_id, "acknowledgement_id": ack_id}
        })),
    )
    .await;
    assert_eq!(uploaded["result"]["isError"], false, "{uploaded}");
    assert!(text(&uploaded).contains("file_ws_1"), "{uploaded}");
    let requests = drive.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body, photo);

    // Custom, remote, wrong-host, wrong-slug, or query-bearing mounted specs stay strictly excluded.
    let user_service = f
        .state
        .db
        .collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME)
        .find_one(doc! {"_id": &instance})
        .await
        .unwrap()
        .unwrap();
    let endpoint_id = user_service.get_str("endpoint_id").unwrap();
    for bad_spec in [
        "https://example.invalid/custom.json",
        "https://evil.example/api/v1/catalog-specs/google-workspace/openapi.json",
        "https://api.nyxid.ai/api/v1/catalog-specs/google-drive/openapi.json",
        "https://api.nyxid.ai/api/v1/catalog-specs/google-workspace/openapi.json?v=2",
    ] {
        f.state
            .db
            .collection::<bson::Document>(crate::models::user_endpoint::COLLECTION_NAME)
            .update_one(
                doc! {"_id": endpoint_id},
                doc! {"$set": {"openapi_spec_url": bad_spec}},
            )
            .await
            .unwrap();
        let listed = rpc(&f, &auth, "tools/list", None).await;
        let tools = listed["result"]["tools"].as_array().unwrap();
        if let Some(tool) = tools
            .iter()
            .find(|t| t["name"] == "api-google-workspace__drive_upload_file")
        {
            assert!(
                tool["inputSchema"]["properties"]
                    .get("attachment_id")
                    .is_none(),
                "custom/mismatched mounted spec {bad_spec} must not expose attachment_id: {tool}"
            );
        }
        let denied = rpc(
            &f,
            &auth,
            "tools/call",
            Some(json!({
                "name": "api-google-workspace__drive_upload_file",
                "arguments": {"uploadType": "media", "attachment_id": attachment_id}
            })),
        )
        .await;
        assert_error(&denied);
    }
    assert_eq!(drive.received_requests().await.unwrap().len(), 1);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_attachment_empty_binary_upload_is_refused_without_creating_drive_file() {
    use wiremock::matchers::query_param;
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let f = orchestrator_fixture("raw_empty_binary_upload_3249").await;
    writes(&f, true).await;
    let drive = MockServer::start().await;
    let (_catalog, _instance) =
        setup_google_workspace_drive(&f, &drive, "api-google-drive", "api-google-drive", None)
            .await;
    Mock::given(method("POST"))
        .and(path("/upload/drive/v3/files"))
        .and(query_param("uploadType", "media"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id": "should_never_be_created", "size": "0"})),
        )
        .mount(&drive)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/upload/drive/v3/files/file_existing"))
        .and(query_param("uploadType", "media"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": "file_existing", "size": "0"})),
        )
        .mount(&drive)
        .await;

    let auth = authenticate(&f).await;
    for meta in [false, true] {
        for (tool_name, args) in [
            (
                "api-google-drive__drive_upload_file",
                json!({"uploadType": "media", "body": ""}),
            ),
            (
                "api-google-drive__drive_upload_file",
                json!({"uploadType": "media", "body": "   "}),
            ),
            (
                "api-google-drive__drive_upload_file_content",
                json!({"fileId": "file_existing", "uploadType": "media", "body": ""}),
            ),
        ] {
            let params = if meta {
                json!({"name": "nyx__call_tool", "arguments": {"tool_name": tool_name, "arguments_json": args.to_string()}})
            } else {
                json!({"name": tool_name, "arguments": args})
            };
            let result = rpc(&f, &auth, "tools/call", Some(params)).await;
            assert_error(&result);
            let msg = text(&result);
            assert!(
                !msg.contains("should_never_be_created"),
                "empty upload must never return a created file id: {msg}"
            );
            assert!(
                msg.to_ascii_lowercase().contains("empty"),
                "error should clearly state empty upload was refused: {msg}"
            );
        }
    }
    assert!(
        drive.received_requests().await.unwrap().is_empty(),
        "no Drive request may be sent for empty binary upload bodies"
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn specialist_receipt_photo_upload_to_drive_folder_e2e_with_approvals_and_read_after_one_use_grant()
 {
    use crate::models::{
        agent_operation_scope::AgentOperationScope,
        approval_grant::ApprovalGrant,
        assistant_agent::AgentGrants,
        assistant_settings::AccessMode,
        execution_permission::{
            Audience, ConnectionBinding, ConversationScope, ExecutionContext, ExecutionContract,
            ExecutionFloor, ExecutionLane, ExecutionPermission, LEGACY_SCOPE, Principal, Subject,
            VERSION, Validity,
        },
    };
    use crate::services::{
        assistant_agent_credential_service as credentials,
        assistant_authority_tests::direct_fixture, assistant_settings_service,
        assistant_team_service as team, execution_permission as contract,
    };
    use wiremock::matchers::query_param;

    let _budget_guard = uploads::byte_budget::test_guard().await;
    let mut f = direct_fixture("specialist_receipt_drive_e2e_3249").await;
    writes(&f, true).await;
    crate::services::execution_permission_dispatch::phase_b_tests::enroll_global(
        &f.state.db,
        &f.owner,
    )
    .await;
    assistant_settings_service::update(
        &f.state.db,
        &f.owner,
        assistant_settings_service::Update {
            access_mode: Some(AccessMode::Nyxmode),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let drive = MockServer::start().await;
    let (catalog, instance) = setup_google_workspace_drive(
        &f,
        &drive,
        "api-google-workspace",
        "api-google-workspace",
        None,
    )
    .await;
    team::set_grants(
        &f.state.db,
        &f.owner,
        &f.chat.agent_id,
        team::GrantChange::Add(AgentGrants {
            service_ids: vec![instance.clone()],
            ..Default::default()
        }),
    )
    .await
    .unwrap();

    // Start an enrolled owner turn in the specialist's conversation after enrollment.
    f.finish_turn(&f.row).await;
    let turn_req = engine::TurnRequest {
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: Vec::new(),
        agent_id: None,
        conversation_id: Some(f.row.id.clone()),
        text: "Save this receipt photo to my Receipts folder".into(),
        model: None,
        access_mode: None,
    };
    let mut start: engine::TurnStart = (&turn_req).into();
    start.execution_enrollment = true;
    f.row = engine::begin_turn(&f.state.db, &f.owner, start, &f.state.encryption_keys)
        .await
        .unwrap();
    assert!(
        f.row
            .active_turn
            .as_ref()
            .and_then(|t| t.execution_task.as_ref())
            .is_some()
    );

    // Owner attaches a non-empty receipt photo in this specialist chat.
    let receipt_bytes = valid_receipt_png();
    let photo_item = uploads::upload(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        &f.row.id,
        "receipt.png",
        receipt_bytes.clone(),
    )
    .await
    .unwrap();
    let user_msg = f
        .state
        .db
        .collection::<bson::Document>(crate::models::assistant_message::COLLECTION_NAME)
        .find_one(doc! {"conversation_id": &f.row.id, "role": "user"})
        .sort(doc! {"created_at": -1})
        .await
        .unwrap()
        .unwrap();
    let mut session = f.state.db.client().start_session().await.unwrap();
    session.start_transaction().await.unwrap();
    uploads::bind(
        &f.state.db,
        &f.owner,
        &f.row.id,
        user_msg.get_str("_id").unwrap(),
        std::slice::from_ref(&photo_item.id),
        &mut session,
    )
    .await
    .unwrap();
    session.commit_transaction().await.unwrap();

    // Seed a completed (revoked, 30-day retained) one-use execution grant on this
    // connection for this specialist — reproducing the exact state from #3249.
    let now = chrono::Utc::now();
    let prior_grant = ApprovalGrant {
        id: Uuid::new_v4().to_string(),
        user_id: f.owner.clone(),
        service_id: instance.clone(),
        service_name: "Google Workspace".into(),
        requester_type: "api_key".into(),
        requester_id: f.row.credential_api_key_id.clone(),
        requester_label: Some("worker".into()),
        approval_request_id: Uuid::new_v4().to_string(),
        scope: Some(LEGACY_SCOPE.into()),
        granted_at: now - chrono::Duration::minutes(5),
        expires_at: contract::terminal_expiry(now),
        revoked: true,
        org_scoped: false,
        org_policy: None,
        execution: Some(ExecutionPermission {
            version: VERSION,
            v1: Some(ExecutionContract {
                revision: 1,
                subject: Subject {
                    actor_user_id: f.owner.clone(),
                    principal: Principal::Agent(f.chat.agent_id.clone()),
                    lane: ExecutionLane::Owner,
                },
                binding: ConnectionBinding {
                    connection_id: instance.clone(),
                    owner_user_id: f.owner.clone(),
                    credential_id: None,
                    credential_epoch: 0,
                    authority_digest: "prior-digest".into(),
                    behavior_digest: None,
                },
                context: ExecutionContext {
                    audience: Audience::Private {
                        user_id: f.owner.clone(),
                    },
                    conversation: ConversationScope::Exact {
                        conversation_id: f.row.id.clone(),
                    },
                },
                operations: AgentOperationScope {
                    revision: 1,
                    catalog_service_id: Some(catalog.id.clone()),
                    operations: Vec::new(),
                },
                resource_policy: None,
                validity: Validity::Operation {
                    operation_id: Uuid::new_v4().to_string(),
                    prepared_digest: "prior-effect-digest".into(),
                    expires_at: now + chrono::Duration::hours(1),
                },
                satisfies: vec![ExecutionFloor::AccessModeRisk],
            }),
        }),
        execution_use: None,
        execution_review: None,
        execution_last_used_at: Some(now - chrono::Duration::minutes(4)),
    };
    f.state
        .db
        .collection::<ApprovalGrant>("approval_grants")
        .insert_one(&prior_grant)
        .await
        .unwrap();

    // Mount Drive doubles for:
    // 1. read-only folder listing (GET /drive/v3/files)
    // 2. metadata creation in chosen folder (POST /drive/v3/files)
    // 3. raw binary photo upload to that file (PATCH /upload/drive/v3/files/{fileId}?uploadType=media)
    Mock::given(method("GET"))
        .and(path("/drive/v3/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "files": [{"id": "folder_receipts_123", "name": "Receipts", "mimeType": "application/vnd.google-apps.folder"}]
        })))
        .expect(1)
        .mount(&drive)
        .await;
    Mock::given(method("POST"))
        .and(path("/drive/v3/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "drive_file_receipt_99",
            "name": "receipt-2026-12-04.png",
            "mimeType": "image/png",
            "parents": ["folder_receipts_123"]
        })))
        .expect(1)
        .mount(&drive)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/upload/drive/v3/files/drive_file_receipt_99"))
        .and(query_param("uploadType", "media"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "drive_file_receipt_99",
            "name": "receipt-2026-12-04.png",
            "mimeType": "image/png",
            "size": receipt_bytes.len().to_string(),
            "webViewLink": "https://drive.google.com/file/d/drive_file_receipt_99/view"
        })))
        .expect(1)
        .mount(&drive)
        .await;

    // 1. Read-only folder listing succeeds with Auto mode (no 403 from prior one-use grant!).
    let auth = authenticate(&f).await;
    let listed = rpc(
        &f,
        &auth,
        "tools/call",
        Some(json!({
            "name": "api-google-workspace__drive_list_files",
            "arguments": {"q": "name = 'Receipts' and mimeType = 'application/vnd.google-apps.folder' and trashed = false"}
        })),
    )
    .await;
    assert_eq!(listed["result"]["isError"], false, "folder list: {listed}");
    let folder_body: Value = serde_json::from_str(text(&listed)).unwrap();
    let folder_id = folder_body["files"][0]["id"].as_str().unwrap();
    assert_eq!(folder_id, "folder_receipts_123");

    // 2. Create file metadata inside the owner's chosen folder.
    let auth = authenticate(&f).await;
    let create_args = json!({
        "name": "receipt-2026-12-04.png",
        "mimeType": "image/png",
        "parents": [folder_id]
    });
    let create_req = rpc(
        &f,
        &auth,
        "tools/call",
        Some(json!({
            "name": "api-google-workspace__drive_create_file",
            "arguments": create_args
        })),
    )
    .await;
    let file_id = if create_req["result"]["isError"] == false {
        let body: Value = serde_json::from_str(text(&create_req)).unwrap();
        body["id"].as_str().unwrap().to_owned()
    } else {
        let create_approval: Value = serde_json::from_str(text(&create_req)).unwrap();
        if let Some(ack_id) = create_approval["acknowledgement_id"].as_str() {
            acks::decide(&f.state.db, &f.owner, &f.row.id, ack_id, true)
                .await
                .unwrap();
            let mut confirmed = create_args.clone();
            confirmed["acknowledgement_id"] = json!(ack_id);
            let auth = authenticate(&f).await;
            let created = rpc(
                &f,
                &auth,
                "tools/call",
                Some(json!({
                    "name": "api-google-workspace__drive_create_file",
                    "arguments": confirmed
                })),
            )
            .await;
            assert_eq!(
                created["result"]["isError"], false,
                "create file: {created}"
            );
            let body: Value = serde_json::from_str(text(&created)).unwrap();
            body["id"].as_str().unwrap().to_owned()
        } else {
            let req_id = create_approval["request_id"].as_str().unwrap_or_else(|| {
                panic!("expected approval request_id or acknowledgement_id: {create_req}")
            });
            let approval_row = f
                .state
                .db
                .collection::<crate::models::approval_request::ApprovalRequest>("approval_requests")
                .find_one(doc! {"_id": req_id})
                .await
                .unwrap()
                .unwrap();
            let p =
                crate::services::execution_permission_dispatch::proposals::proposal(&approval_row)
                    .unwrap();
            let op_choice = p.choices.iter().find(|c| c.id == "operation").unwrap();
            crate::services::execution_permission_dispatch::proposals::decide(
                &f.state,
                &f.owner,
                req_id,
                &crate::services::execution_permission_dispatch::proposals::Decision {
                    approved: true,
                    expected_revision: p.revision,
                    choice_id: Some(op_choice.id.clone()),
                    choice_digest: Some(op_choice.digest.clone()),
                    idempotency_key: Uuid::new_v4().to_string(),
                },
            )
            .await
            .unwrap();
            f.finish_turn(&f.row).await;
            let resumed_req = engine::TurnRequest {
                acknowledgement_id: None,
                retry_of: None,
                attachment_ids: Vec::new(),
                agent_id: None,
                conversation_id: Some(f.row.id.clone()),
                text: String::new(),
                model: None,
                access_mode: None,
            };
            let mut resumed_start: engine::TurnStart = (&resumed_req).into();
            resumed_start.origin = crate::models::assistant_conversation::TurnOrigin::Event;
            f.row = engine::begin_turn(
                &f.state.db,
                &f.owner,
                resumed_start,
                &f.state.encryption_keys,
            )
            .await
            .unwrap();
            let egress = crate::handlers::assistant_nyxagent::http_egress(
                f.state.clone(),
                crate::test_utils::test_auth_user(&f.owner),
            );
            let credential = credentials::load_for_conversation(
                &f.state.db,
                &f.state.encryption_keys,
                &f.owner,
                &f.row.id,
            )
            .await
            .unwrap()
            .unwrap();
            let outcome = crate::services::execution_permission_dispatch::proposals::resume_turn(
                &f.state,
                egress.as_ref(),
                &f.row,
                &credential,
            )
            .await
            .unwrap()
            .unwrap();
            if let crate::services::execution_permission_dispatch::proposals::ResumeOutcome::Continue(
                continuation,
            ) = &outcome
            {
                assert!(
                    continuation
                        .release(&f.state, &f.row, &credential)
                        .await
                        .unwrap()
                );
            }
            let note = outcome.into_text();
            assert!(note.contains("drive_file_receipt_99"), "{note}");
            "drive_file_receipt_99".to_owned()
        }
    };
    assert_eq!(file_id, "drive_file_receipt_99");

    // 3. Upload the owner's receipt photo bytes by attachment_id into that folder file.
    // Normal approval stays ON: first call requests owner confirmation without uploading bytes.
    let auth = authenticate(&f).await;
    let upload_args = json!({
        "fileId": file_id,
        "uploadType": "media",
        "fields": "id,name,mimeType,size,webViewLink",
        "attachment_id": photo_item.id
    });
    let pending = rpc(
        &f,
        &auth,
        "tools/call",
        Some(json!({
            "name": "api-google-workspace__drive_upload_file_content",
            "arguments": upload_args
        })),
    )
    .await;
    assert_error(&pending);
    let pending_body = payload(&pending);
    assert_eq!(pending_body["error"], "acknowledgement_required");
    let ack_id = pending_body["acknowledgement_id"].as_str().unwrap();

    // No PATCH upload bytes have reached Drive before the owner approves.
    assert_eq!(
        drive
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method.as_str() == "PATCH")
            .count(),
        0
    );

    // Owner approves the upload card; specialist retries with acknowledgement_id.
    acks::decide(&f.state.db, &f.owner, &f.row.id, ack_id, true)
        .await
        .unwrap();
    let mut confirmed_upload = upload_args.clone();
    confirmed_upload["acknowledgement_id"] = json!(ack_id);
    let auth = authenticate(&f).await;
    let uploaded = rpc(
        &f,
        &auth,
        "tools/call",
        Some(json!({
            "name": "api-google-workspace__drive_upload_file_content",
            "arguments": confirmed_upload
        })),
    )
    .await;
    assert_eq!(uploaded["result"]["isError"], false, "upload: {uploaded}");
    let uploaded_body: Value = serde_json::from_str(text(&uploaded)).unwrap();
    assert_eq!(uploaded_body["id"], "drive_file_receipt_99");
    assert_eq!(
        uploaded_body["webViewLink"],
        "https://drive.google.com/file/d/drive_file_receipt_99/view"
    );

    // Exact PNG receipt bytes reached the Drive double, and metadata targeted the chosen folder.
    let requests = drive.received_requests().await.unwrap();
    let create_req = requests
        .iter()
        .find(|r| r.method.as_str() == "POST" && r.url.path() == "/drive/v3/files")
        .expect("Drive POST metadata request");
    let create_json: Value = serde_json::from_slice(&create_req.body).unwrap();
    assert_eq!(create_json["parents"], json!(["folder_receipts_123"]));
    let patch_req = requests
        .iter()
        .find(|r| {
            r.method.as_str() == "PATCH"
                && r.url.path() == "/upload/drive/v3/files/drive_file_receipt_99"
        })
        .expect("Drive PATCH media upload request");
    assert_eq!(patch_req.body, receipt_bytes);

    f.state.db.drop().await.unwrap();
}
