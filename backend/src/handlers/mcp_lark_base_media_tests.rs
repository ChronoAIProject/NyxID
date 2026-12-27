//! Assert the actual provider wire request, rather than a successful file token.
use super::*;

#[path = "mcp_lark_base_filename_tests.rs"]
mod original_names;

pub(super) fn raster(format: image::ImageFormat) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut bytes, format)
        .unwrap();
    bytes.into_inner()
}

fn assert_upload(request: &wiremock::Request, bytes: &[u8], name: &str, kind: &str) {
    let content_type = request.headers["content-type"].to_str().unwrap();
    let boundary = content_type
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    let file_header = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: {kind}\r\n\r\n"
    );
    let offset = request
        .body
        .windows(file_header.len())
        .position(|part| part == file_header.as_bytes())
        .expect("typed file part");
    let prefix = std::str::from_utf8(&request.body[..offset]).unwrap();
    for (field, value) in [
        ("file_name", name.to_owned()),
        (
            "parent_type",
            if kind.starts_with("image/") {
                "bitable_image"
            } else {
                "bitable_file"
            }
            .into(),
        ),
        ("parent_node", "base".into()),
        ("size", bytes.len().to_string()),
        ("extra", "{\"drive_route_token\":\"base\"}".into()),
    ] {
        assert!(
            prefix.contains(&format!("name=\"{field}\"\r\n\r\n{value}\r\n")),
            "{prefix}"
        );
    }
    let payload = offset + file_header.len();
    assert_eq!(&request.body[payload..payload + bytes.len()], bytes);
    assert_eq!(
        &request.body[payload + bytes.len()..],
        format!("\r\n--{boundary}--\r\n").as_bytes()
    );
}

pub(super) async fn retain_file(u: &BaseFixture, mime: &str, bytes: &[u8]) -> String {
    let _reservation = uploads::byte_budget::reserve(bytes.len()).await.unwrap();
    let result = crate::services::assistant_tool_files::retain(
        &u.f.state.db,
        &u.f.state.encryption_keys,
        &u.f.chat,
        "invoice.pdf",
        mime,
        bytes,
    )
    .await
    .unwrap();
    let meta: Value = serde_json::from_str(result.lines().next().unwrap()).unwrap();
    meta["attachment_id"].as_str().unwrap().to_owned()
}

fn upload_args(id: &str) -> Value {
    json!({"attachment_id":id, "parent_type":"bitable_file", "parent_node":"base"})
}

#[tokio::test]
async fn lark_base_tool_pdf_one_approval_per_operation_preserves_wire_bytes_on_all_catalogs() {
    use crate::services::{
        assistant_acknowledgement_service as acks, assistant_settings_service as settings,
    };
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let bytes = pdf();
    for slug in ["api-lark", "api-feishu", "api-lark-bot", "api-feishu-bot"] {
        for operation in [attachment::COMPOSITE_OPERATION, UPLOAD_OPERATION] {
            let u = setup_catalog("base_tool_pdf", slug).await;
            settings::update(
                &u.f.state.db,
                &u.f.owner,
                settings::Update {
                    access_mode: Some(crate::models::assistant_settings::AccessMode::AskEveryTime),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let auth = authenticate(&u.f).await;
            let id = retain_file(&u, "application/pdf", &bytes).await;
            let standalone = operation == UPLOAD_OPERATION;
            let mut input = if standalone {
                upload_args(&id)
            } else {
                args(&id)
            };
            let response = named_call(&u, &auth, false, operation, input.clone()).await;
            assert_error(&response);
            let card = payload(&response);
            assert_eq!(card["error"], "acknowledgement_required", "{response}");
            assert!(requests(&u).await.is_empty());
            let decision = card["acknowledgement_id"].as_str().unwrap();
            acks::decide(&u.f.state.db, &u.f.owner, &u.f.row.id, decision, true)
                .await
                .unwrap();
            input["acknowledgement_id"] = json!(decision);
            let result = named_call(&u, &auth, true, operation, input).await;
            assert_eq!(result["result"]["isError"], false, "{result}");
            assert_eq!(
                acks::history(&u.f.state.db, &u.f.owner, &u.f.row.id)
                    .await
                    .unwrap()
                    .len(),
                1
            );
            let sent = requests(&u).await;
            let mut uploads = sent
                .iter()
                .filter(|r| r.url.path().ends_with("/upload_all"));
            assert_upload(
                uploads.next().unwrap(),
                &bytes,
                "invoice.pdf",
                "application/pdf",
            );
            assert!(uploads.next().is_none());
            let mut creates = sent.iter().filter(|r| r.url.path().ends_with("/records"));
            if standalone {
                assert_eq!(payload(&result)["data"]["file_token"], "file_receipt");
            } else {
                assert_eq!(
                    payload(&result),
                    json!({"record_id":"rec_receipt","already_created":false})
                );
                let body: Value = serde_json::from_slice(&creates.next().unwrap().body).unwrap();
                assert_eq!(
                    body["fields"]["Receipt"],
                    json!([{"file_token":"file_receipt"}])
                );
            }
            assert!(creates.next().is_none());
            cleanup(u).await;
        }
    }
}

#[tokio::test]
async fn lark_base_tool_pdf_requires_type_signature_file_parent_and_live_owner_access() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = setup("base_tool_pdf_refusal").await;
    let mut auth = authenticate(&u.f).await;
    let bytes = pdf();
    let valid = retain_file(&u, "application/pdf", &bytes).await;
    assert!(
        uploads::for_egress(&u.f.state.db, &u.f.chat, &valid)
            .await
            .is_err()
    );
    let mut wrong_parent = upload_args(&valid);
    wrong_parent["parent_type"] = json!("bitable_image");
    assert_error(&named_call(&u, &auth, false, UPLOAD_OPERATION, wrong_parent).await);
    let owner = auth.chat.clone();
    for id in [
        retain_file(&u, "application/pdf", b"prefix%PDF-1.7").await,
        retain_file(&u, "application/zip", &bytes).await,
        retain_file(&u, "text/plain", b"text").await,
    ] {
        assert_error(&call(&u, &auth, false, args(&id)).await);
        assert_error(&named_call(&u, &auth, true, UPLOAD_OPERATION, upload_args(&id)).await);
    }
    for case in ["guest", "non_chat", "flag_off"] {
        auth.chat = owner.clone();
        match case {
            "guest" => auth.chat.as_mut().unwrap().guest = true,
            "non_chat" => auth.chat = None,
            _ => writes(&u.f, false).await,
        }
        assert_error(&call(&u, &auth, false, args(&valid)).await);
        assert_error(&named_call(&u, &auth, false, UPLOAD_OPERATION, upload_args(&valid)).await);
    }
    assert!(requests(&u).await.is_empty());
    assert!(
        crate::services::assistant_acknowledgement_service::history(
            &u.f.state.db,
            &u.f.owner,
            &u.f.row.id
        )
        .await
        .unwrap()
        .is_empty()
    );
    cleanup(u).await;
}

#[tokio::test]
async fn lark_base_tool_pdf_mixed_set_checks_completeness_and_replays_without_resending() {
    let _budget_guard = uploads::byte_budget::test_guard().await;
    let u = setup("base_tool_pdf_mixed").await;
    let auth = authenticate(&u.f).await;
    let bytes = pdf();
    let file = retain_file(&u, "application/pdf", &bytes).await;
    let png = raster(image::ImageFormat::Png);
    let image = bind_named_upload(&u.f, "receipt.png", &png).await;
    let rows =
        u.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_upload::COLLECTION_NAME);
    rows.update_one(doc! {"_id":&image}, doc! {"$set":{"source":{
        "event_key":"event","declared":2i64,"index":0i64,"embedded":false,"turn_id":u.f.chat.turn_id.as_deref()
    }}}).await.unwrap();
    let mut mixed = args(&file);
    mixed["attachments"]["Receipt"] = json!([image, file]);
    for (input, noun) in [(args(&image), "photos"), (mixed.clone(), "attachments")] {
        let error = call(&u, &auth, false, input).await;
        assert_error(&error);
        assert!(
            text(&error).contains(&format!(
                "1 of 2 {noun} from that message could not be read"
            )),
            "{error}"
        );
    }
    assert!(requests(&u).await.is_empty());
    rows.update_one(doc! {"_id":&image}, doc! {"$set":{"source.declared":1i64}})
        .await
        .unwrap();
    let first = call(&u, &auth, false, mixed.clone()).await;
    assert_eq!(payload(&first)["already_created"], false, "{first}");
    let sent = requests(&u).await;
    assert_eq!(sent.len(), 4);
    let (pdf_index, image_index) = if file < image { (1, 2) } else { (2, 1) };
    assert_upload(&sent[pdf_index], &bytes, "invoice.pdf", "application/pdf");
    assert_upload(&sent[image_index], &png, "receipt.png", "image/png");
    let replay = call(&u, &auth, true, mixed).await;
    assert_eq!(
        payload(&replay),
        json!({"record_id":"rec_receipt","already_created":true})
    );
    let conflict = call(&u, &auth, false, args(&file)).await;
    assert_error(&conflict);
    assert!(
        text(&conflict).contains("Attachment already belongs to record rec_receipt"),
        "{conflict}"
    );
    assert_eq!(requests(&u).await.len(), sent.len());
    cleanup(u).await;
}

#[tokio::test]
async fn lark_base_media_retained_images_and_pdfs_transmit_original_bytes_and_typed_defaults() {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    for (kind, bytes, source_name, label, expected) in [
        (
            "image/png",
            raster(image::ImageFormat::Png),
            "attachment",
            "attachment",
            "attachment.png",
        ),
        (
            "image/jpeg",
            raster(image::ImageFormat::Jpeg),
            "attachment",
            "attachment",
            "attachment.jpg",
        ),
        (
            "application/pdf",
            pdf(),
            "invoice.pdf",
            "invoice.pdf",
            "invoice.pdf",
        ),
        (
            "image/jpeg",
            raster(image::ImageFormat::Jpeg),
            "receipt",
            "receipt",
            "receipt",
        ),
        (
            "image/jpeg",
            raster(image::ImageFormat::Jpeg),
            "收据.JPG",
            "收据.JPG",
            "收据.JPG",
        ),
        (
            "application/pdf",
            pdf(),
            "Original receipt",
            "Original receipt",
            "Original receipt",
        ),
        (
            "application/pdf",
            pdf(),
            "attachment",
            "attachment",
            "attachment.pdf",
        ),
        (
            "text/plain",
            b"original text".to_vec(),
            "attachment",
            "attachment",
            "attachment.txt",
        ),
        (
            "text/markdown",
            b"# Receipt".to_vec(),
            "source.md",
            "attachment",
            "attachment.md",
        ),
        (
            "text/csv",
            b"amount,currency\n12.34,SGD\n".to_vec(),
            "source.csv",
            "attachment",
            "attachment.csv",
        ),
        (
            "application/json",
            br#"{"amount":12.34}"#.to_vec(),
            "source.json",
            "attachment",
            "attachment.json",
        ),
    ] {
        let u = setup("base_media_retained").await;
        let id = bind_named_upload(&u.f, source_name, &bytes).await;
        // This is the persisted shape of an older channel image: a verified
        // type and encrypted bytes, with a generic extensionless display label.
        let rows =
            u.f.state
                .db
                .collection::<bson::Document>(crate::models::assistant_upload::COLLECTION_NAME);
        rows.update_one(
            doc! {"_id":&id},
            doc! {"$set":{"label":label,
            "source":{"event_key":"retained-channel-source", "declared":1_i64, "index":0_i64,
                "embedded":false,"turn_id":"previous-channel-turn"}}, "$unset":{"filename_is_original":""}},
        )
        .await
        .unwrap();
        let stored = rows.find_one(doc! {"_id":&id}).await.unwrap().unwrap();
        assert_eq!(stored.get_str("label").unwrap(), label);
        assert_eq!(stored.get_str("content_type").unwrap(), kind);
        let auth = authenticate(&u.f).await;
        for meta in [false, true] {
            let response = named_call(&u, &auth, meta, UPLOAD_OPERATION, json!({"attachment_id":id,
                "parent_type":if kind.starts_with("image/") {"bitable_image"} else {"bitable_file"}, "parent_node":"base"})).await;
            assert_eq!(response["result"]["isError"], false, "{response}");
        }
        let response = call(&u, &auth, false, args(&id)).await;
        assert_eq!(payload(&response)["record_id"], "rec_receipt");
        assert_eq!(
            payload(&call(&u, &auth, true, args(&id)).await)["already_created"],
            true
        );
        let sent = requests(&u).await;
        let uploads: Vec<_> = sent
            .iter()
            .filter(|r| r.url.path().ends_with("upload_all"))
            .collect();
        assert_eq!(uploads.len(), 3);
        for upload in uploads {
            assert_upload(upload, &bytes, expected, kind);
        }
        let create = sent
            .iter()
            .find(|r| r.url.path().ends_with("/records"))
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&create.body).unwrap()["fields"]["Receipt"],
            json!([{"file_token":"file_receipt"}])
        );
        use sha2::{Digest, Sha256};
        assert_eq!(
            ledger(&u).await.files[0].content_sha256,
            hex::encode(Sha256::digest(&bytes))
        );
        let after = rows.find_one(doc! {"_id":&id}).await.unwrap().unwrap();
        assert_eq!(after.get("source"), stored.get("source"));
        assert_eq!(after.get("content_sha256"), stored.get("content_sha256"));
        // Repair happens at egress and does not mutate retained source metadata.
        assert_eq!(
            rows.find_one(doc! {"_id":&id})
                .await
                .unwrap()
                .unwrap()
                .get_str("label")
                .unwrap(),
            label
        );
        cleanup(u).await;
    }
}

#[tokio::test]
async fn lark_base_media_long_unicode_defaults_survive_multipart_and_explicit_names_stay_exact() {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let u = setup("base_media_names").await;
    let bytes = raster(image::ImageFormat::Png);
    let label = "照片".repeat(120);
    let id = bind_named_upload(&u.f, &label, &bytes).await;
    let auth = authenticate(&u.f).await;
    let default = uploads::safe_name(&label);
    for (meta, explicit) in [
        (false, None),
        (true, Some("owner-chosen")),
        (false, Some("receipt.JPEG")),
    ] {
        let mut input =
            json!({"attachment_id":id,"parent_type":"bitable_image","parent_node":"base"});
        if let Some(name) = explicit {
            input["file_name"] = json!(name);
        }
        let response = named_call(&u, &auth, meta, UPLOAD_OPERATION, input).await;
        assert_eq!(response["result"]["isError"], false, "{response}");
        assert_upload(
            requests(&u).await.last().unwrap(),
            &bytes,
            explicit.unwrap_or(&default),
            "image/png",
        );
    }
    let response = call(&u, &auth, true, args(&id)).await;
    assert_eq!(payload(&response)["record_id"], "rec_receipt");
    let sent = requests(&u).await;
    assert_upload(
        sent.iter()
            .rev()
            .find(|r| r.url.path().ends_with("upload_all"))
            .unwrap(),
        &bytes,
        &default,
        "image/png",
    );
    cleanup(u).await;
}
