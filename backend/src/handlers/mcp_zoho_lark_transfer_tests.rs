use super::*;
use crate::services::zoho_lark_transfer::{chat::TOOL, provider::tests as vendors};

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
    acks::decide(
        &f.state.db,
        &f.owner,
        &f.row.id,
        card_id.as_str().unwrap(),
        true,
    )
    .await
    .unwrap();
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
