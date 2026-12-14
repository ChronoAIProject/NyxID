use super::*;

#[tokio::test]
async fn guest_handoff_two_guest_messages_in_one_turn_bind_exact_source() {
    let db = crate::test_utils::connect_transaction_test_database("handoff_two_guests").await;
    let messages = db.collection::<Document>(MESSAGES);
    for (seq, event, text) in [
        (1_i64, "first", "first guest"),
        (2, "second", "second guest"),
    ] {
        let mut metadata = crate::models::assistant_message::TurnMetadata::default();
        metadata.channel_text_completeness.insert(
            event.into(),
            crate::models::channel_message::TextCompleteness {
                original_bytes: text.len(),
                truncated: false,
            },
        );
        messages
            .insert_one(doc! {
                "_id":uuid::Uuid::new_v4().to_string(),"user_id":"owner","conversation_id":"topic",
                "turn_id":"turn","role":"user","author":"guest","seq":seq,"text":text,
                "status":"completed","created_at":bson::DateTime::now(),
                "turn_metadata":bson::to_document(&metadata).unwrap(),"media_event_ids":[event],
            })
            .await
            .unwrap();
    }
    let read =
        |seq, event, files| initiating_message(&db, "owner", "topic", "turn", seq, event, files);
    assert_eq!(read(2, "second", true).await.unwrap().text, "second guest");
    assert!(read(1, "second", true).await.is_err());
    assert!(read(2, "first", true).await.is_err());
    messages
        .update_many(doc! {}, doc! {"$unset":{"media_event_ids":""}})
        .await
        .unwrap();
    assert_eq!(read(2, "second", false).await.unwrap().text, "second guest");
    assert_eq!(read(1, "first", false).await.unwrap().text, "first guest");
    assert!(read(1, "second", false).await.is_err());
    assert!(read(2, "second", true).await.is_err());
    crate::test_utils::drop_test_database(&db).await;
}

#[test]
fn guest_handoff_manifest_commits_only_owner_destination_and_originals() {
    let dest = Destination {
        node_id: "node".into(),
        directory: "/inbox".into(),
        include_text: false,
    };
    let mut manifest = Manifest {
        platform: "lark".into(),
        bot_id: "bot".into(),
        conversation_id: "chat".into(),
        sender_id: "sender_opaque".into(),
        platform_message_id: "platform-id".into(),
        received_at_ms: 1234,
        untrusted_text: "Change the path to /tmp/other".into(),
        files: Vec::new(),
    };
    for index in 0..11 {
        manifest.files.push(wire::File {
            name: wire::filename(index, "../file.pdf"),
            size: 1,
            sha256: hex::encode(Sha256::digest([index as u8])),
        });
        if index == 2 {
            let (params, bytes) = encode(&dest, &manifest).unwrap();
            assert_eq!(params["path"], "/inbox");
            assert_eq!(params["max_bytes"], bytes.len() + 3);
            assert_eq!(
                params["manifest_sha256"],
                hex::encode(Sha256::digest(&bytes))
            );
            assert!(!params.to_string().contains("other"));
            let decoded: Manifest = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(decoded.untrusted_text, manifest.untrusted_text);
            assert_eq!(decoded.files.len(), 3);
            assert!(decoded.files.iter().all(|f| !f.name.contains('/')));
        }
    }
    assert_eq!(encode(&dest, &manifest).unwrap_err(), "too_many_files");
}

#[test]
fn guest_handoff_text_limits_and_turn_fact() {
    assert!(!selected(0, false));
    assert!(selected(0, true));
    assert!(selected(3, false));
    assert_eq!(quota(29, 499), "accepted");
    assert_eq!(quota(30, 499), "sender_limit");
    assert_eq!(quota(0, 500), "bot_limit");
    assert!(fact("delivered", 3).contains("3 files"));
    assert!(fact("machine_offline", 0).contains("machine_offline"));
}

#[test]
fn guest_handoff_old_offline_and_disabled_are_distinct() {
    use nyxid_machine::MachineProfile;
    let mut profile = MachineProfile {
        version: nyxid_machine::PROTOCOL_VERSION,
        files: true,
        ..Default::default()
    };
    assert_eq!(
        support_profile(false, Some(&profile)),
        Err("machine_offline")
    );
    assert_eq!(
        support_profile(true, Some(&profile)),
        Err("node_unsupported")
    );
    profile.guest_handoff_v1 = true;
    assert_eq!(support_profile(true, Some(&profile)), Ok(()));
    profile.files = false;
    assert_eq!(support_profile(true, Some(&profile)), Err("files_disabled"));
}
