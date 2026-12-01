use super::*;
use crate::services::zoho_lark_transfer::{chat::TOOL, provider::tests as vendors};

async fn cleanup_archive_fixture(f: &Fixture) {
    crate::services::security_readiness_service::stop_test_replica(&f.state.db).await;
    crate::test_utils::drop_test_database(&f.state.db).await;
}

// The real owner routes must expose and decide the card in Full access. Calling
// acks::decide alone misses both the HTTP authority check and client projection.
async fn mounted_archive_owner_review(f: &Fixture, card_id: &str) {
    use crate::models::assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME};
    use axum::{
        body::Body,
        http::{Method, Request, StatusCode},
    };
    use tower::ServiceExt;

    let token = crate::crypto::jwt::generate_access_token(
        &f.state.jwt_keys,
        &f.state.config,
        &uuid::Uuid::parse_str(&f.owner).unwrap(),
        "openid profile proxy",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let (public, private) = crate::routes::build_router_with_state(f.state.clone());
    let router = public.merge(private).with_state(f.state.clone());
    let request = |method: Method, path: String, body: Value| {
        let router = router.clone();
        let token = token.clone();
        async move {
            let response = Box::pin(
                router.oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header("authorization", format!("Bearer {token}"))
                        .header("content-type", "application/json")
                        .body(if body.is_null() {
                            Body::empty()
                        } else {
                            Body::from(body.to_string())
                        })
                        .unwrap(),
                ),
            )
            .await
            .unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap())
        }
    };
    let cards = f
        .state
        .db
        .collection::<AssistantAcknowledgement>(COLLECTION_NAME);
    let original = cards.find_one(doc! {"_id":card_id}).await.unwrap().unwrap();
    assert_eq!(
        original.confirmation.as_ref().unwrap().mandatory,
        Some(crate::models::assistant_acknowledgement::MandatoryConfirmation::ZohoLarkArchive)
    );
    let mut legacy = original.clone();
    legacy.id = uuid::Uuid::new_v4().to_string();
    legacy.confirmation.as_mut().unwrap().mandatory = None;
    let mut ordinary = legacy.clone();
    ordinary.id = uuid::Uuid::new_v4().to_string();
    ordinary.tool_name = Some("synthetic_ordinary_policy_action".into());
    let mut expired = original.clone();
    expired.id = uuid::Uuid::new_v4().to_string();
    expired.expires_at = chrono::Utc::now() - chrono::Duration::seconds(1);
    cards
        .insert_many([legacy.clone(), ordinary.clone(), expired.clone()])
        .await
        .unwrap();

    let history_path = |id: &str| {
        format!(
            "/api/v1/assistant/nyxagent/conversations/{}?card={id}",
            f.row.id
        )
    };
    let decision_path = |id: &str| {
        format!(
            "/api/v1/assistant/nyxagent/conversations/{}/acknowledgements/{id}",
            f.row.id
        )
    };
    let (status, body) = request(
        Method::PUT,
        "/api/v1/assistant/nyxagent/settings".into(),
        json!({"access_mode":"ask_every_time"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for sweep in [false, true] {
        if sweep {
            acks::retire_full_access_confirmations(&f.state.db, None, None)
                .await
                .unwrap();
        } else {
            let (status, body) = request(
                Method::PUT,
                "/api/v1/assistant/nyxagent/settings".into(),
                json!({"access_mode":"autopilot"}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        for id in [card_id, legacy.id.as_str()] {
            let (status, body) = request(Method::GET, history_path(id), Value::Null).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let shown = body["acknowledgements"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == id)
                .unwrap();
            assert_eq!(shown["status"], "pending");
            assert_eq!(shown["confirmation"]["mandatory"], "zoho_lark_archive");
            assert_eq!(shown["confirmation"]["reason"], "policy");
        }
    }
    let ordinary = cards
        .find_one(doc! {"_id":&ordinary.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ordinary.status, "expired",
        "ordinary policy retirement stays intact"
    );
    assert!(ordinary.decided_by.is_none());
    assert!(
        acks::decide_reply(
            &f.state.db,
            &f.owner,
            std::slice::from_ref(&f.row.id),
            "allow",
            None,
        )
        .await
        .unwrap()
        .is_none(),
        "a chat reply cannot replace the mandatory owner card"
    );
    let (status, body) = request(Method::GET, history_path(&expired.id), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["acknowledgements"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == expired.id)
            .unwrap()["status"],
        "expired"
    );
    let (status, _) = request(
        Method::POST,
        decision_path(&expired.id),
        json!({"decision":"allow"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // An assistant key cannot use the owner HTTP endpoint to approve the floor.
    let credential = credentials::load_for_conversation(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        &f.row.id,
    )
    .await
    .unwrap()
    .unwrap();
    let response = Box::pin(
        router.clone().oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(decision_path(card_id))
                .header("x-api-key", credential.raw_key.as_str())
                .header("content-type", "application/json")
                .body(Body::from(r#"{"decision":"allow"}"#))
                .unwrap(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    for id in [card_id, legacy.id.as_str()] {
        let (status, body) =
            request(Method::POST, decision_path(id), json!({"decision":"allow"})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["status"], "allowed");
        assert_eq!(body["decided_by"], "user");
    }
    // Exercise the legacy row's exact one-use digest without a vendor dispatch;
    // the original typed row is consumed by the real MCP transfer below.
    let transfer = f
        .state
        .db
        .collection::<crate::models::zoho_lark_transfer::Transfer>(
            crate::models::zoho_lark_transfer::COLLECTION_NAME,
        )
        .find_one(doc! {"user_id":&f.owner})
        .await
        .unwrap()
        .unwrap();
    let binding = json!({"transfer_id":transfer.id,"confirmation":transfer.confirmation,"selection":transfer.scope});
    assert!(
        acks::consume_action(&f.state.db, &f.chat, &legacy.id, TOOL, &binding)
            .await
            .unwrap()
    );
    assert!(
        !acks::consume_action(&f.state.db, &f.chat, &legacy.id, TOOL, &binding)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn zoho_lark_transfer_owner_card_binds_selection_and_returns_only_receipt() {
    let _budget_guard = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let f = Box::pin(orchestrator_fixture("zoho_lark_chat_card")).await;
    crate::db::ensure_zoho_lark_transfer_indexes(&f.state.db)
        .await
        .unwrap();
    let (selection, vendor, server) = vendors::mcp_fixture(&f.state, &f.owner).await;
    let auth = authenticate(&f).await;
    let args = json!({"selection": selection});
    let listed = Box::pin(handle_tools_list(
        &f.state,
        &auth,
        None,
        &JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/list".into(),
            params: None,
        },
    ))
    .await;
    let bytes = axum::body::to_bytes(listed.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let list: Value = serde_json::from_slice(&bytes).unwrap();
    let expected_schema = json!({
        "type":"object", "additionalProperties":false, "required":["selection"],
        "properties": {
            "selection": {
                "type":"object", "additionalProperties":false,
                "required":["source_connection_id","account_id","folder_id","message_id","attachment_id","destination_connection_id","destination_folder_token"],
                "properties": {
                    "source_connection_id":{"type":"string"}, "account_id":{"type":"string"},
                    "folder_id":{"type":"string"}, "message_id":{"type":"string"},
                    "attachment_id":{"type":"string"}, "destination_connection_id":{"type":"string"},
                    "destination_folder_token":{"type":"string"}
                }
            },
            "acknowledgement_id":{"type":"string"}
        }
    });
    let published = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == TOOL)
        .unwrap();
    assert_eq!(published["inputSchema"], expected_schema);
    let search = result(
        direct_call(
            &f,
            &auth,
            "nyx__search_tools",
            json!({"query":"archive zoho attachment"}),
        )
        .await,
        false,
    )
    .await;
    let found = search["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == TOOL)
        .unwrap();
    assert_eq!(found["inputSchema"], expected_schema);
    let mut malformed_ack = args.clone();
    malformed_ack["acknowledgement_id"] = json!("synthetic-invalid-uuid");
    let rejected = direct_call(&f, &auth, TOOL, malformed_ack).await;
    let rejected = axum::body::to_bytes(rejected.into_body(), 8192)
        .await
        .unwrap();
    let rejected: Value = serde_json::from_slice(&rejected).unwrap();
    assert!(rejected.get("error").is_some() || rejected["result"]["isError"] == true);

    let mut card_id = Value::Null;
    use crate::models::assistant_settings::AccessMode;
    for mode in [
        AccessMode::AskEveryTime,
        AccessMode::Nyxmode,
        AccessMode::Autopilot,
    ] {
        set_access_mode(&f, mode).await;
        let pending = result(direct_call(&f, &auth, TOOL, args.clone()).await, true).await;
        assert_eq!(pending["error"], "acknowledgement_required", "{pending}");
        card_id = pending["acknowledgement_id"].clone();
        let same = result(call(&f, &auth, TOOL, args.clone()).await, true).await;
        assert_eq!(same["acknowledgement_id"], card_id);
    }
    assert_eq!(vendor.downloads.load(Ordering::SeqCst), 0);
    let card = acks::history(&f.state.db, &f.owner, &f.row.id)
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.id == card_id.as_str().unwrap())
        .unwrap();
    for selector in [
        &selection.source_connection_id,
        &selection.account_id,
        &selection.folder_id,
        &selection.message_id,
        &selection.attachment_id,
        &selection.destination_connection_id,
        &selection.destination_folder_token,
    ] {
        assert!(card.summary.contains(selector));
    }
    assert!(card.summary.contains(vendors::NAME));
    Box::pin(mounted_archive_owner_review(&f, card_id.as_str().unwrap())).await;
    assert_eq!(vendor.downloads.load(Ordering::SeqCst), 0);
    assert!(vendor.uploads.lock().unwrap().is_empty());
    let mut approved = args;
    approved["acknowledgement_id"] = card_id;
    let mut other = approved.clone();
    other["selection"]["destination_folder_token"] = json!("folder_lost");
    assert_eq!(
        result(call(&f, &auth, TOOL, other).await, true).await["error"],
        "acknowledgement_invalid"
    );
    assert!(vendor.uploads.lock().unwrap().is_empty());
    let (direct, meta) = tokio::join!(
        direct_call(&f, &auth, TOOL, approved.clone()),
        call(&f, &auth, TOOL, approved.clone())
    );
    let final_receipt = result(meta, false).await;
    assert_eq!(final_receipt["status"], "succeeded", "{final_receipt}");
    assert_eq!(final_receipt.as_object().unwrap().len(), 2);
    assert_eq!(result(direct, false).await, final_receipt);
    assert_eq!(
        result(direct_call(&f, &auth, TOOL, approved).await, false).await,
        final_receipt
    );
    assert_eq!(vendor.downloads.load(Ordering::SeqCst), 1);
    assert_eq!(vendor.uploads.lock().unwrap().len(), 1);
    assert_eq!(
        f.state
            .db
            .collection::<crate::models::assistant_acknowledgement::AssistantAcknowledgement>(
                crate::models::assistant_acknowledgement::COLLECTION_NAME
            )
            .find_one(doc! {"_id":&card.id})
            .await
            .unwrap()
            .unwrap()
            .status,
        "used"
    );
    let mut denied = json!({"selection":selection});
    denied["selection"]["destination_folder_token"] = json!("folder_denied");
    let pending = result(direct_call(&f, &auth, TOOL, denied.clone()).await, true).await;
    let denied_id = pending["acknowledgement_id"].as_str().unwrap();
    acks::decide(&f.state.db, &f.owner, &f.row.id, denied_id, false)
        .await
        .unwrap();
    denied["acknowledgement_id"] = json!(denied_id);
    let denied_reply = result(call(&f, &auth, TOOL, denied).await, true).await;
    assert_eq!(denied_reply["status"], "denied");
    let mut guarded = json!({"selection":selection});
    guarded["selection"]["destination_folder_token"] = json!("folder_final_turn_denied");
    let pending = result(call(&f, &auth, TOOL, guarded.clone()).await, true).await;
    let guarded_id = pending["acknowledgement_id"].as_str().unwrap();
    acks::decide(&f.state.db, &f.owner, &f.row.id, guarded_id, true)
        .await
        .unwrap();
    guarded["acknowledgement_id"] = json!(guarded_id);
    let db = f.state.db.clone();
    let conversation = f.row.id.clone();
    let final_guard_reached = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reached = final_guard_reached.clone();
    let refused = vendors::at_upload_guard(
        Box::pin(async move {
            db.collection::<mongodb::bson::Document>(
                crate::models::assistant_conversation::COLLECTION_NAME,
            )
            .update_one(
                doc! {"_id":conversation},
                doc! {"$set":{"active_turn.stop_requested":true}},
            )
            .await
            .unwrap();
            reached.store(true, Ordering::SeqCst);
        }),
        call(&f, &auth, TOOL, guarded.clone()),
    )
    .await;
    let refused = axum::body::to_bytes(refused.into_body(), 8192)
        .await
        .unwrap();
    let refused: Value = serde_json::from_slice(&refused).unwrap();
    assert!(final_guard_reached.load(Ordering::SeqCst));
    assert!(refused.get("error").is_some() || refused["result"]["isError"] == true);
    assert_eq!(vendor.uploads.lock().unwrap().len(), 1);
    let row = f
        .state
        .db
        .collection::<crate::models::zoho_lark_transfer::Transfer>(
            crate::models::zoho_lark_transfer::COLLECTION_NAME,
        )
        .find_one(
            doc! {"user_id":&f.owner,"scope.destination_folder_token":"folder_final_turn_denied"},
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.state,
        crate::models::zoho_lark_transfer::TransferState::Reviewed
    );
    assert!(row.file_token.is_none());
    f.state
        .db
        .collection::<mongodb::bson::Document>(
            crate::models::assistant_conversation::COLLECTION_NAME,
        )
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{"active_turn.stop_requested":false}},
        )
        .await
        .unwrap();
    guarded
        .as_object_mut()
        .unwrap()
        .remove("acknowledgement_id");
    let fresh = result(call(&f, &auth, TOOL, guarded).await, true).await;
    assert_eq!(fresh["error"], "acknowledgement_required");
    assert_ne!(fresh["acknowledgement_id"], guarded_id);

    let mut halted = json!({"selection":selection});
    halted["selection"]["destination_folder_token"] = json!("folder_lost");
    let pending = result(call(&f, &auth, TOOL, halted.clone()).await, true).await;
    let id = pending["acknowledgement_id"].as_str().unwrap();
    acks::decide(&f.state.db, &f.owner, &f.row.id, id, true)
        .await
        .unwrap();
    halted["acknowledgement_id"] = json!(id);
    let conversations = f.state.db.collection::<mongodb::bson::Document>(
        crate::models::assistant_conversation::COLLECTION_NAME,
    );
    for update in [
        doc! {"active_turn.stop_requested":true},
        doc! {"active_turn.stop_requested":false,"active_turn.lease_expires_at":bson::DateTime::from_millis(0)},
    ] {
        conversations
            .update_one(doc! {"_id":&f.row.id}, doc! {"$set":update})
            .await
            .unwrap();
        let refused = call(&f, &auth, TOOL, halted.clone()).await;
        let body = axum::body::to_bytes(refused.into_body(), 8192)
            .await
            .unwrap();
        let envelope: Value = serde_json::from_slice(&body).unwrap();
        if envelope.get("error").is_some() {
            assert!(
                matches!(
                    (
                        envelope["error"]["code"].as_i64(),
                        envelope["error"]["message"].as_str()
                    ),
                    (Some(-32603), Some("Assistant turn is no longer active"))
                        | (
                            Some(-32003),
                            Some(
                                "This assistant key is only valid while its conversation has a live turn; start or resume the conversation"
                            )
                        )
                ),
                "{envelope}"
            );
        } else {
            assert_eq!(envelope["result"]["isError"], true);
            let error: Value =
                serde_json::from_str(envelope["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assert_eq!(error["error"], "assistant_turn_required");
        }
        assert_eq!(vendor.downloads.load(Ordering::SeqCst), 2);
        assert_eq!(vendor.uploads.lock().unwrap().len(), 1);
    }
    for collection in [
        "assistant_messages",
        "assistant_acknowledgements",
        "audit_log",
    ] {
        use futures::TryStreamExt;
        let rows: Vec<_> = f
            .state
            .db
            .collection::<mongodb::bson::Document>(collection)
            .find(doc! {})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        for row in rows {
            let serialized = mongodb::bson::to_vec(&row).unwrap();
            assert!(
                !serialized
                    .windows(vendors::ATTACHMENT.len())
                    .any(|w| w == vendors::ATTACHMENT)
            );
            use base64::Engine;
            let encoded = base64::engine::general_purpose::STANDARD.encode(vendors::ATTACHMENT);
            assert!(
                !serialized
                    .windows(encoded.len())
                    .any(|w| w == encoded.as_bytes())
            );
        }
    }
    assert_eq!(
        f.state
            .db
            .collection::<mongodb::bson::Document>("assistant_attachments")
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    server.abort();
    cleanup_archive_fixture(&f).await;
}

// Exercise the mounted MCP ingress and human routes, including authentication,
// rather than deciding a service request through an internal service helper.
async fn mounted_archive_request(
    f: &Fixture,
    human: bool,
    method: &str,
    path: &str,
    body: Value,
) -> Response {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    if human {
        let token = crate::crypto::jwt::generate_access_token(
            &f.state.jwt_keys,
            &f.state.config,
            &uuid::Uuid::parse_str(&f.owner).unwrap(),
            "openid profile proxy",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        builder = builder.header("authorization", format!("Bearer {token}"));
    } else {
        let key = credentials::load_for_conversation(
            &f.state.db,
            &f.state.encryption_keys,
            &f.owner,
            &f.row.id,
        )
        .await
        .unwrap()
        .unwrap();
        builder = builder.header("x-api-key", key.raw_key.as_str());
    }
    let (public, private) = crate::routes::build_router_with_state(f.state.clone());
    Box::pin(
        public
            .merge(private)
            .with_state(f.state.clone())
            .oneshot(builder.body(Body::from(body.to_string())).unwrap()),
    )
    .await
    .unwrap()
}

async fn mounted_archive_call(f: &Fixture, args: Value) -> Response {
    mounted_archive_request(
        f,
        false,
        "POST",
        "/mcp",
        json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":TOOL,"arguments":args}
        }),
    )
    .await
}

#[tokio::test]
async fn zoho_lark_transfer_mounted_terminal_replay_previews_once_and_requires_live_access() {
    use crate::models::{
        user_service,
        zoho_lark_transfer::{self, Transfer, TransferState},
    };
    let f = Box::pin(orchestrator_fixture("zoho_lark_terminal_preview")).await;
    crate::db::ensure_zoho_lark_transfer_indexes(&f.state.db)
        .await
        .unwrap();
    let (pair, vendor, server) = vendors::mcp_fixture(&f.state, &f.owner).await;
    let transfers = f
        .state
        .db
        .collection::<Transfer>(zoho_lark_transfer::COLLECTION_NAME);
    for (terminal, folder) in [
        (TransferState::Succeeded, "folder_ok"),
        (TransferState::Uncertain, "folder_lost"),
    ] {
        let selection = zoho_lark_transfer::TransferScope {
            destination_folder_token: folder.into(),
            ..pair.clone()
        };
        let args = json!({"selection":selection});
        let pending = result(mounted_archive_call(&f, args.clone()).await, true).await;
        assert_eq!(pending["error"], "acknowledgement_required");
        // Seed a synthetic terminal outcome on the real authorized review.
        // This fixture never downloads or uploads an attachment.
        let mut row = transfers
            .find_one(doc! {"user_id":&f.owner,"scope.destination_folder_token":folder})
            .await
            .unwrap()
            .unwrap();
        row.state = terminal;
        row.file_token =
            (terminal == TransferState::Succeeded).then(|| "synthetic-terminal-file".into());
        transfers
            .replace_one(doc! {"_id":&row.id}, &row)
            .await
            .unwrap();
        let expected = if terminal == TransferState::Succeeded {
            json!({"status":"succeeded","file_token":"synthetic-terminal-file"})
        } else {
            json!({"status":"uncertain"})
        };
        // Each separate mounted call proves the selection afresh, exactly once.
        for _ in 0..2 {
            let source_before = vendor.metadata_reads.load(Ordering::SeqCst);
            let folders_before = vendor.folder_reads.lock().unwrap().len();
            let replay = result(mounted_archive_call(&f, args.clone()).await, false).await;
            assert_eq!(replay, expected);
            assert_eq!(
                vendor.metadata_reads.load(Ordering::SeqCst),
                source_before + 1
            );
            assert_eq!(
                &vendor.folder_reads.lock().unwrap()[folders_before..],
                &[folder.to_owned()]
            );
            assert_eq!(vendor.downloads.load(Ordering::SeqCst), 0);
            assert!(vendor.uploads.lock().unwrap().is_empty());
        }
        for denied_leg in ["source", "destination"] {
            let services = f
                .state
                .db
                .collection::<bson::Document>(user_service::COLLECTION_NAME);
            if denied_leg == "source" {
                vendor.denied_source.store(true, Ordering::SeqCst);
            } else {
                services
                    .update_one(
                        doc! {"_id":&selection.destination_connection_id},
                        doc! {"$set":{"is_active":false}},
                    )
                    .await
                    .unwrap();
            }
            let response = mounted_archive_call(&f, args.clone()).await;
            let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            let refusal: Value = serde_json::from_slice(&bytes).unwrap();
            assert!(refusal.get("error").is_some() || refusal["result"]["isError"] == true);
            assert!(!refusal.to_string().contains("synthetic-terminal-file"));
            vendor.denied_source.store(false, Ordering::SeqCst);
            services
                .update_one(
                    doc! {"_id":&selection.destination_connection_id},
                    doc! {"$set":{"is_active":true}},
                )
                .await
                .unwrap();
            assert_eq!(vendor.downloads.load(Ordering::SeqCst), 0);
            assert!(vendor.uploads.lock().unwrap().is_empty());
        }
    }
    server.abort();
    cleanup_archive_fixture(&f).await;
}

async fn mounted_owner_allow_archive(f: &Fixture, args: Value) -> Value {
    let pending = result(mounted_archive_call(f, args.clone()).await, true).await;
    assert_eq!(pending["error"], "acknowledgement_required");
    let id = pending["acknowledgement_id"].as_str().unwrap();
    let path = format!(
        "/api/v1/assistant/nyxagent/conversations/{}/acknowledgements/{id}",
        f.row.id
    );
    let response =
        mounted_archive_request(f, true, "POST", &path, json!({"decision":"allow"})).await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let mut approved = args;
    approved["acknowledgement_id"] = json!(id);
    approved
}

async fn archive_upload_policy(
    f: &Fixture,
    connection: &str,
    upload_effect: crate::models::service_approval_config::ApprovalEffect,
    api_key_ids: Vec<String>,
) {
    use crate::models::service_approval_config::{
        self, ApprovalEffect, ApprovalMode, ApprovalRule, ServiceApprovalConfig,
    };
    let now = chrono::Utc::now();
    f.state
        .db
        .collection::<ServiceApprovalConfig>(service_approval_config::COLLECTION_NAME)
        .insert_one(ServiceApprovalConfig {
            disabled: false,
            grant_expiry_days: None,
            approvers: Default::default(),
            id: uuid::Uuid::new_v4().to_string(),
            user_id: f.owner.clone(),
            service_id: f
                .state
                .db
                .collection::<crate::models::user_service::UserService>(
                    crate::models::user_service::COLLECTION_NAME,
                )
                .find_one(doc! {"_id":connection})
                .await
                .unwrap()
                .unwrap()
                .catalog_service_id
                .unwrap(),
            service_name: "Synthetic Lark".into(),
            approval_required: true,
            approval_mode: ApprovalMode::PerRequest,
            // Granular rules auto-allow unmatched operations. Keep preparation
            // gated independently of the selected upload policy.
            rules: vec![
                ApprovalRule {
                    api_key_ids: api_key_ids.clone(),
                    mandatory_review: false,
                    methods: vec!["POST".into()],
                    resource_pattern: "/drive/v1/files/upload_prepare".into(),
                    verbs: vec![],
                    effect: ApprovalEffect::RequireApproval,
                    mode: ApprovalMode::PerRequest,
                },
                ApprovalRule {
                    api_key_ids,
                    mandatory_review: false,
                    methods: vec!["POST".into()],
                    resource_pattern: "/drive/v1/files/upload_all".into(),
                    verbs: vec![],
                    effect: upload_effect,
                    mode: ApprovalMode::PerRequest,
                },
            ],
            default_effect: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn zoho_lark_transfer_mounted_default_approvals_allow_deny_expire_and_refuse_before_wire() {
    use crate::models::{
        approval_request,
        assistant_settings::AccessMode,
        service_approval_config::{self, ApprovalEffect, ServiceApprovalConfig},
        zoho_lark_transfer::{self, Transfer, TransferState},
    };
    let _budget = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let f = Box::pin(orchestrator_fixture("zoho_lark_default_approvals")).await;
    crate::db::ensure_zoho_lark_transfer_indexes(&f.state.db)
        .await
        .unwrap();
    let (pair, vendor, server) = vendors::mcp_fixture(&f.state, &f.owner).await;
    set_access_mode(&f, AccessMode::Nyxmode).await;
    // Remove the old fixture's explicit bypass: absence is Writes-only.
    f.state
        .db
        .collection::<bson::Document>(crate::models::notification_channel::COLLECTION_NAME)
        .update_one(
            doc! {"user_id":&f.owner},
            doc! {"$unset":{"approval_required":""}},
        )
        .await
        .unwrap();
    assert!(
        crate::services::approval_service::user_requires_approval(
            &f.state.db,
            &f.owner,
            &crate::models::service_approval_config::ApprovalVerb::Write,
        )
        .await
        .unwrap()
    );
    assert!(
        !crate::services::approval_service::user_requires_approval(
            &f.state.db,
            &f.owner,
            &crate::models::service_approval_config::ApprovalVerb::Read,
        )
        .await
        .unwrap()
    );
    let requests = f
        .state
        .db
        .collection::<bson::Document>(approval_request::COLLECTION_NAME);
    let transfers = f
        .state
        .db
        .collection::<Transfer>(zoho_lark_transfer::COLLECTION_NAME);
    for (case, folder) in [
        ("allow", "folder_ok"),
        ("keyed_ask", "folder_keyed_ask"),
        ("deny", "folder_denied"),
        ("timeout", "folder_lost"),
        ("target_refusal", "folder_revoked"),
        ("late_policy_deny", "folder_final_destination_denied"),
        ("policy_deny", "folder_source_denied"),
    ] {
        let selection = zoho_lark_transfer::TransferScope {
            destination_folder_token: folder.into(),
            ..pair.clone()
        };
        let args = json!({"selection":selection});
        let approved = mounted_owner_allow_archive(&f, args.clone()).await;
        let old_acknowledgement = approved["acknowledgement_id"].clone();
        let before = transfers
            .find_one(doc! {"user_id":&f.owner,"scope.destination_folder_token":folder})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(before.state, TransferState::Reviewed);
        let writes = vendor.uploads.lock().unwrap().len();
        if case == "policy_deny" {
            archive_upload_policy(
                &f,
                &selection.destination_connection_id,
                ApprovalEffect::Deny,
                vec![],
            )
            .await;
        } else if case == "keyed_ask" {
            archive_upload_policy(
                &f,
                &selection.destination_connection_id,
                ApprovalEffect::RequireApproval,
                vec![f.row.credential_api_key_id.clone()],
            )
            .await;
        }
        let action = mounted_archive_call(&f, approved);
        tokio::pin!(action);
        for leg in ["upload_prepare", "upload_all"] {
            if case == "policy_deny" && leg == "upload_all" {
                break;
            }
            let pending = tokio::time::timeout(std::time::Duration::from_secs(15),async {
                tokio::select! {
                    response = &mut action => panic!("{case}/{leg} returned before ordinary approval: {}",response.status()),
                    pending = async {
                        loop {
                            if let Some(row) = requests.find_one(doc! {"user_id":&f.owner,"status":"pending"}).await.unwrap() {break row;}
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        }
                    } => pending,
                }
            }).await.expect("bounded synthetic pending approval");
            assert_eq!(
                pending.get_str("resource").unwrap(),
                format!("/drive/v1/files/{leg}"),
                "{case}/{leg}"
            );
            assert_eq!(pending.get_str("http_method").unwrap(), "POST");
            assert_eq!(pending.get_str("approval_mode").unwrap(), "per_request");
            if case == "keyed_ask" {
                assert!(pending.get_bool("fresh_decision").unwrap());
                assert_eq!(
                    pending.get_str("caller_api_key_id").unwrap(),
                    f.row.credential_api_key_id
                );
            }
            assert_eq!(vendor.uploads.lock().unwrap().len(), writes);
            let waiting = transfers
                .find_one(doc! {"_id":&before.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                waiting.state,
                TransferState::Preparing,
                "human waiting is not a wire attempt"
            );
            if leg == "upload_all" && case == "late_policy_deny" {
                archive_upload_policy(
                    &f,
                    &selection.destination_connection_id,
                    ApprovalEffect::Deny,
                    vec![f.row.credential_api_key_id.clone()],
                )
                .await;
                let operation = crate::services::operation_descriptor::build_http_descriptor(
                    pending.get_str("http_method").unwrap(),
                    pending.get_str("resource").unwrap(),
                    None,
                );
                assert!(
                    crate::services::approval_service::evaluate_deny_only(
                        &f.state.db,
                        &f.owner,
                        &f.owner,
                        pending.get_str("service_id").unwrap(),
                        &operation,
                        false,
                        Some(&f.row.credential_api_key_id),
                    )
                    .await
                    .unwrap(),
                    "the installed deny must match the actual pending upload"
                );
            }
            let id = pending.get_str("_id").unwrap();
            if leg == "upload_all" && case == "timeout" {
                // The production waiter polls persisted synthetic expiry. This
                // is the same no-send outcome as sweep/timeout, without 300s.
                requests
                    .update_one(
                        doc! {"_id":id},
                        doc! {"$set":{"expires_at":bson::DateTime::from_millis(0)}},
                    )
                    .await
                    .unwrap();
            } else {
                if leg == "upload_all" && case == "target_refusal" {
                    f.state
                        .db
                        .collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME)
                        .update_one(
                            doc! {"_id":&selection.destination_connection_id},
                            doc! {"$set":{"is_active":false}},
                        )
                        .await
                        .unwrap();
                }
                let response = mounted_archive_request(
                    &f,
                    true,
                    "POST",
                    &format!("/api/v1/approvals/requests/{id}/decide"),
                    json!({"approved":!(leg == "upload_all" && case == "deny")}),
                )
                .await;
                assert_eq!(
                    response.status(),
                    axum::http::StatusCode::OK,
                    "{case}/{leg}"
                );
            }
        }
        let response = tokio::time::timeout(std::time::Duration::from_secs(15), &mut action)
            .await
            .unwrap();
        if matches!(case, "allow" | "keyed_ask") {
            let value = result(response, false).await;
            assert_eq!(
                value,
                json!({"status":"succeeded","file_token":"synthetic_file_1"})
            );
            assert_eq!(vendor.uploads.lock().unwrap().len(), writes + 1);
        } else {
            let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            let refusal: Value = serde_json::from_slice(&bytes).unwrap();
            let row = transfers
                .find_one(doc! {"_id":&before.id})
                .await
                .unwrap()
                .unwrap();
            assert!(
                refusal.get("error").is_some() || refusal["result"]["isError"] == true,
                "{case}: {refusal}; state={:?}, attempt_present={}, token_present={}, uploads_before={writes}, uploads_after={}",
                row.state,
                row.attempt.is_some(),
                row.file_token.is_some(),
                vendor.uploads.lock().unwrap().len(),
            );
            assert_eq!(row.state, TransferState::Reviewed);
            assert!(row.attempt.is_none() && row.file_token.is_none());
            assert_ne!(row.confirmation, before.confirmation);
            assert_eq!(vendor.uploads.lock().unwrap().len(), writes);
            if case == "target_refusal" {
                f.state
                    .db
                    .collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME)
                    .update_one(
                        doc! {"_id":&selection.destination_connection_id},
                        doc! {"$set":{"is_active":true}},
                    )
                    .await
                    .unwrap();
            }
            let fresh = result(mounted_archive_call(&f, args).await, true).await;
            assert_eq!(fresh["error"], "acknowledgement_required");
            assert_ne!(fresh["acknowledgement_id"], old_acknowledgement);
            assert_eq!(vendor.uploads.lock().unwrap().len(), writes);
        }
        if matches!(case, "policy_deny" | "late_policy_deny" | "keyed_ask") {
            f.state
                .db
                .collection::<ServiceApprovalConfig>(service_approval_config::COLLECTION_NAME)
                .delete_many(doc! {"user_id":&f.owner})
                .await
                .unwrap();
        }
    }
    let records = requests
        .find(doc! {"user_id":&f.owner})
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert_eq!(
        records.len(),
        13,
        "one ordinary evaluation per POST, including refused attempts"
    );
    // Includes the stored operation descriptor, summaries and all nested fields.
    let serialized = serde_json::to_string(&records).unwrap();
    use base64::Engine as _;
    for sensitive in [
        "synthetic-private-record-marker".to_owned(),
        base64::engine::general_purpose::STANDARD.encode(vendors::ATTACHMENT),
        "synthetic-test-credential".into(),
        "synthetic-node-credential".into(),
    ] {
        assert!(
            !serialized.contains(&sensitive),
            "ordinary approval metadata must omit payload and credentials"
        );
    }
    assert_eq!(vendor.uploads.lock().unwrap().len(), 2);
    server.abort();
    cleanup_archive_fixture(&f).await;
}

#[tokio::test]
async fn zoho_lark_transfer_mounted_connect_refusal_is_actionable_and_allows_fresh_owner_card() {
    use crate::models::{
        user_endpoint::{self, UserEndpoint},
        user_service::{self, UserService},
        zoho_lark_transfer::{self, Transfer, TransferState},
    };
    let _budget = crate::services::assistant_upload_service::byte_budget::test_guard().await;
    let f = Box::pin(orchestrator_fixture("zoho_lark_connect_refusal_card")).await;
    crate::db::ensure_zoho_lark_transfer_indexes(&f.state.db)
        .await
        .unwrap();
    let (selection, vendor, server) = vendors::mcp_fixture(&f.state, &f.owner).await;
    let connection = f
        .state
        .db
        .collection::<UserService>(user_service::COLLECTION_NAME)
        .find_one(doc! {"_id":&selection.destination_connection_id})
        .await
        .unwrap()
        .unwrap();
    let endpoint = f
        .state
        .db
        .collection::<UserEndpoint>(user_endpoint::COLLECTION_NAME)
        .find_one(doc! {"_id":&connection.endpoint_id})
        .await
        .unwrap()
        .unwrap();
    let url = url::Url::parse(&endpoint.url).unwrap();
    let args = json!({"selection":selection});
    let approved = mounted_owner_allow_archive(&f, args.clone()).await;
    let old_card = approved["acknowledgement_id"].clone();
    let transfers = f
        .state
        .db
        .collection::<Transfer>(zoho_lark_transfer::COLLECTION_NAME);
    let before = transfers
        .find_one(doc! {"user_id":&f.owner})
        .await
        .unwrap()
        .unwrap();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        vendors::at_upload_guard(
            Box::pin(async move {
                server.abort();
                assert!(server.await.unwrap_err().is_cancelled());
            }),
            mounted_archive_call(&f, approved),
        ),
    )
    .await
    .unwrap();
    // MCP retains its ordinary tool-error envelope; the payload is the same
    // sanitized provider refusal shown by REST, with no uncertain receipt.
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let refusal = result(response, true).await;
    assert_eq!(
        refusal,
        json!({
            "error":"lark_transfer_unavailable",
            "message":"Lark Drive is temporarily unavailable. No file was uploaded. Review the transfer again before retrying."
        })
    );
    let unsent = transfers
        .find_one(doc! {"_id":&before.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unsent.state, TransferState::Reviewed);
    assert!(unsent.attempt.is_none() && unsent.file_token.is_none());
    assert_ne!(unsent.confirmation, before.confirmation);
    assert!(vendor.uploads.lock().unwrap().is_empty());
    assert_eq!(vendor.downloads.load(Ordering::SeqCst), 1);

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", url.port().unwrap()))
        .await
        .unwrap();
    let mock = vendors::vendor_router(vendor.clone());
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let fresh = result(mounted_archive_call(&f, args).await, true).await;
    assert_eq!(fresh["error"], "acknowledgement_required");
    assert_ne!(fresh["acknowledgement_id"], old_card);
    let cards = acks::history(&f.state.db, &f.owner, &f.row.id)
        .await
        .unwrap();
    assert!(cards.iter().any(
        |card| card.id == fresh["acknowledgement_id"].as_str().unwrap() && card.status == "pending"
    ));
    assert!(vendor.uploads.lock().unwrap().is_empty());
    assert_eq!(vendor.downloads.load(Ordering::SeqCst), 1);
    server.abort();
    cleanup_archive_fixture(&f).await;
}
