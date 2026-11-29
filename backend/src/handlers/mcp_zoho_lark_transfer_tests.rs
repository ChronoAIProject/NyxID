use super::*;
use crate::services::zoho_lark_transfer::{chat::TOOL, provider::tests as vendors};

#[tokio::test]
async fn zoho_lark_transfer_owner_card_binds_selection_and_returns_only_receipt() {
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
    assert!(
        list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == TOOL)
    );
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
    assert!(
        search["matches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == TOOL)
    );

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
        assert_eq!(vendor.downloads.load(Ordering::SeqCst), 1);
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
