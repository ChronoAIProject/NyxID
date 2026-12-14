use super::*;

#[cfg(target_os = "linux")]
#[tokio::test]
async fn separated_context_binary_input_routes_to_context_desktop_and_never_parent() {
    let parent_events = Arc::new(std::sync::Mutex::new(Vec::<(String, Value)>::new()));
    let parent_sink = parent_events.clone();
    let mut fixture = TestDesktopFixture::new(Arc::new(move |tool, args| {
        parent_sink
            .lock()
            .unwrap()
            .push((tool.to_owned(), args.clone()));
        Ok(())
    }))
    .await;

    let child_events = Arc::new(std::sync::Mutex::new(Vec::<(String, Value)>::new()));
    let child_sink = child_events.clone();
    let child_dir = fixture._root.path().join("child-node");
    std::fs::create_dir_all(&child_dir).unwrap();
    let child_workspace = fixture._root.path().join("child-workspace");
    std::fs::create_dir_all(&child_workspace).unwrap();
    let child = Runtime::new(
        &Config {
            computer: true,
            allow_root: true,
            roots: vec![child_workspace],
            ..Default::default()
        },
        "test-node",
        &child_dir,
    )
    .unwrap();
    let (child_tx, mut child_outbound) = tokio::sync::mpsc::channel(64);
    *child.desktop.sender.lock().await = Some(child_tx.into());
    *child.desktop.test_input.lock().unwrap() = Some(Arc::new(move |tool, args| {
        child_sink
            .lock()
            .unwrap()
            .push((tool.to_owned(), args.clone()));
        Ok(())
    }));

    let context_id = Uuid::new_v4().to_string();
    fixture
        .runtime
        .contexts
        .lock()
        .await
        .runtimes
        .insert(context_id.clone(), child.clone());

    let child_session_id = Uuid::new_v4();
    let open = fixture
        .runtime
        .handle(
            TestDesktopFixture::signed_request(
                "test-node",
                Operation::DesktopOpen,
                json!({
                    "display": "secure",
                    "session_id": child_session_id.to_string(),
                    "context_id": context_id,
                }),
                &fixture.secret,
            ),
            &fixture.secret,
        )
        .await;
    assert_eq!(open["streaming"], true, "child open: {open}");
    assert_eq!(
        open["input_recovery"],
        json!(DesktopInputRecoveryV1::new(
            child.runtime_id.clone(),
            child_session_id,
            DesktopDeliveryState::Confirmed,
        ))
    );
    let control = fixture
        .runtime
        .handle(
            TestDesktopFixture::signed_request(
                "test-node",
                Operation::DesktopControl,
                json!({
                    "display": "secure",
                    "session_id": child_session_id.to_string(),
                    "context_id": context_id,
                    "owner": true,
                    "viewer_id": "owner-1",
                    "revision": 1,
                }),
                &fixture.secret,
            ),
            &fixture.secret,
        )
        .await;
    assert_eq!(control["controller"], "owner", "child control: {control}");

    let chunk1 = format!("CTX-CHUNK-1-{}", "a".repeat(8150));
    let chunk2 = format!("CTX-CHUNK-2-{}", "b".repeat(1400));
    let full_text = format!("{chunk1}{chunk2}");
    for (seq, tool, args) in [
        (1, "type_text", json!({"text": chunk1})),
        (2, "type_text", json!({"text": chunk2})),
        (3, "press_key", json!({"key": "ENTER"})),
    ] {
        let frame = TestDesktopFixture::binary_input_frame_for(
            child_session_id,
            Some(&context_id),
            seq,
            1,
            tool,
            args,
            &fixture.secret,
        );
        fixture.runtime.binary(&frame).await;
    }

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if child_events.lock().unwrap().len() == 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("separated context input frames applied");

    let recorded = child_events.lock().unwrap().clone();
    assert_eq!(recorded[0].0, "type_text");
    assert_eq!(recorded[1].0, "type_text");
    assert_eq!(recorded[2].0, "press_key");
    assert_eq!(
        format!(
            "{}{}",
            recorded[0].1["text"].as_str().unwrap(),
            recorded[1].1["text"].as_str().unwrap()
        ),
        full_text
    );
    assert!(
        parent_events.lock().unwrap().is_empty(),
        "separated context input must never land on the parent display"
    );
    assert!(
        fixture
            .runtime
            .desktop
            .session
            .lock()
            .await
            .as_ref()
            .unwrap()
            .owner_field
            .is_empty()
    );
    assert_eq!(
        child
            .redactor
            .lock()
            .await
            .redact(&format!("echo {full_text}")),
        "echo [redacted]"
    );

    // Over-limit frame for the separated context emits input_error on the context's session.
    let oversized = TestDesktopFixture::binary_input_frame_for(
        child_session_id,
        Some(&context_id),
        4,
        1,
        "type_text",
        json!({"text": "z".repeat(OWNER_TYPE_TEXT_CHUNK_MAX_BYTES + 1)}),
        &fixture.secret,
    );
    fixture.runtime.binary(&oversized).await;
    let msg = tokio::time::timeout(Duration::from_secs(5), child_outbound.recv())
        .await
        .expect("timed out waiting for child input_error")
        .expect("child outbound closed");
    let NodeWsMessage::Binary(bytes) = msg else {
        panic!("expected binary child activity frame");
    };
    let frame = Frame::decode(&bytes).unwrap();
    assert_eq!(frame.kind, Kind::DesktopActivity);
    assert_eq!(frame.id, child_session_id);
    let err: Value = serde_json::from_slice(frame.bytes).unwrap();
    assert_eq!(err["tool"], "");
    assert_eq!(err["event"], "input_error");
    assert_eq!(err["reason"], "text_limit_exceeded");
    assert_eq!(err["limit_bytes"], OWNER_TYPE_TEXT_CHUNK_MAX_BYTES);
    assert_eq!(err["input_recovery"], open["input_recovery"]);
    assert!(fixture.outbound.try_recv().is_err());

    // Stopping the separated context must refuse further input without falling back to parent.
    fixture
        .runtime
        .contexts
        .lock()
        .await
        .runtimes
        .remove(&context_id);
    let after_stop = TestDesktopFixture::binary_input_frame_for(
        fixture.session_id,
        Some(&context_id),
        5,
        1,
        "type_text",
        json!({"text": "must-not-hit-parent"}),
        &fixture.secret,
    );
    fixture.runtime.binary(&after_stop).await;
    let direct = fixture
        .runtime
        .handle_desktop_input_frame(
            TestDesktopFixture::signed_request(
                "test-node",
                Operation::DesktopInput,
                json!({
                    "display": "secure",
                    "session_id": fixture.session_id.to_string(),
                    "context_id": context_id,
                    "viewer_id": "owner-1",
                    "revision": 1,
                    "tool": "type_text",
                    "arguments": {"text": "must-not-hit-parent-2"},
                }),
                &fixture.secret,
            ),
            &fixture.secret,
            6,
        )
        .await;
    assert_eq!(direct["error"]["code"], 12419);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(parent_events.lock().unwrap().is_empty());

    child.shutdown().await;
    fixture.runtime.shutdown().await;
}

#[cfg(not(target_os = "linux"))]
#[tokio::test]
async fn separated_context_binary_input_never_falls_back_to_parent_on_non_linux() {
    let parent_events = Arc::new(std::sync::Mutex::new(Vec::<(String, Value)>::new()));
    let parent_sink = parent_events.clone();
    let mut fixture = TestDesktopFixture::new(Arc::new(move |tool, args| {
        parent_sink
            .lock()
            .unwrap()
            .push((tool.to_owned(), args.clone()));
        Ok(())
    }))
    .await;

    let context_id = Uuid::new_v4().to_string();
    let frame = TestDesktopFixture::binary_input_frame_for(
        fixture.session_id,
        Some(&context_id),
        1,
        1,
        "type_text",
        json!({"text": "must-not-hit-parent"}),
        &fixture.secret,
    );
    fixture.runtime.binary(&frame).await;

    let direct = fixture
        .runtime
        .handle_desktop_input_frame(
            TestDesktopFixture::signed_request(
                "test-node",
                Operation::DesktopInput,
                json!({
                    "display": "secure",
                    "session_id": fixture.session_id.to_string(),
                    "context_id": context_id,
                    "viewer_id": "owner-1",
                    "revision": 1,
                    "tool": "type_text",
                    "arguments": {"text": "must-not-hit-parent-2"},
                }),
                &fixture.secret,
            ),
            &fixture.secret,
            2,
        )
        .await;
    assert_eq!(direct["error"]["code"], 12419);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(parent_events.lock().unwrap().is_empty());
    assert!(
        fixture
            .runtime
            .desktop
            .session
            .lock()
            .await
            .as_ref()
            .unwrap()
            .owner_field
            .is_empty()
    );
    assert!(fixture.outbound.try_recv().is_err());

    fixture.runtime.shutdown().await;
}
