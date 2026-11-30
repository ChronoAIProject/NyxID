use super::*;
use crate::services::zoho_lark_transfer::{chat::TOOL, provider::tests as vendors};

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
        acks::decide_reply(&f.state.db, &f.owner, &[f.row.id.clone()], "allow", None)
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
    f.state.db.drop().await.unwrap();
}
