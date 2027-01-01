use super::*;

#[test]
fn input_maps_downscaled_retina_frames_to_display_points() {
    let coordinates = Coordinates {
        image: [1280.0, 800.0],
        screen: [2560.0, 1600.0],
    };
    let mut input =
        json!({"x":640,"y":400,"from_x":0,"from_y":100,"to_x":1200,"to_y":700,"amount":3});
    coordinates.translate(&mut input).unwrap();
    assert_eq!(
        input,
        json!({"x":1280.0,"y":800.0,"from_x":0.0,"from_y":200.0,"to_x":2400.0,"to_y":1400.0,"amount":3})
    );
    for point in [-1.0, 1280.0, 1e30] {
        assert!(
            coordinates
                .translate(&mut json!({"x":point,"y":1}))
                .is_err()
        );
    }
}

#[tokio::test]
async fn chunked_owner_binary_input_applies_strictly_in_order_and_redacts_full_paste() {
    let recorded = Arc::new(std::sync::Mutex::new(Vec::<(String, Value)>::new()));
    let sink = recorded.clone();
    let fixture = TestDesktopFixture::new(Arc::new(move |tool, args| {
        // Delay the first chunk so any concurrent execution would reorder chunk 2 ahead of it.
        if tool == "type_text"
            && args["text"]
                .as_str()
                .is_some_and(|s| s.starts_with("CHUNK-1-"))
        {
            std::thread::sleep(Duration::from_millis(40));
        }
        sink.lock().unwrap().push((tool.to_owned(), args.clone()));
        Ok(())
    }))
    .await;

    let chunk1 = format!(
        "CHUNK-1-{}",
        "a".repeat(OWNER_TYPE_TEXT_CHUNK_MAX_BYTES - 8)
    );
    let chunk2 = format!("CHUNK-2-交接日志🌿\n\"\\{}", "b".repeat(8150));
    let full = format!("{chunk1}{chunk2}");
    assert!(full.len() > OWNER_TYPE_TEXT_CHUNK_MAX_BYTES);
    assert!(full.len() <= OWNER_FIELD_TEXT_MAX_BYTES);

    let f1 =
        fixture.binary_input_frame(1, 1, "type_text", json!({"text": chunk1}), &fixture.secret);
    let f2 =
        fixture.binary_input_frame(2, 1, "type_text", json!({"text": chunk2}), &fixture.secret);
    let f3 =
        fixture.binary_input_frame(3, 1, "press_key", json!({"key": "ENTER"}), &fixture.secret);

    // Enqueueing the slow first chunk must not block the WS reader loop.
    let enqueue_start = Instant::now();
    fixture.runtime.binary(&f1).await;
    assert!(enqueue_start.elapsed() < Duration::from_millis(30));
    fixture.runtime.binary(&f2).await;
    fixture.runtime.binary(&f3).await;

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if recorded.lock().unwrap().len() == 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("all three frames applied");

    let events = recorded.lock().unwrap().clone();
    assert_eq!(events[0].0, "type_text");
    assert_eq!(events[1].0, "type_text");
    assert_eq!(events[2].0, "press_key");
    let combined = format!(
        "{}{}",
        events[0].1["text"].as_str().unwrap(),
        events[1].1["text"].as_str().unwrap()
    );
    assert_eq!(combined, full);

    // The redactor must cover the entire multi-chunk paste after flush.
    let redactor = fixture.runtime.redactor.lock().await;
    assert_eq!(redactor.redact(&full), "[redacted]");
    drop(redactor);
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn owner_binary_input_refusals_emit_metadata_only_errors_without_leaking_text() {
    let fail_mode = Arc::new(std::sync::atomic::AtomicU8::new(0));
    let fail_flag = fail_mode.clone();
    let enter_handled = Arc::new(tokio::sync::Notify::new());
    let notify_enter = enter_handled.clone();
    let mut fixture = TestDesktopFixture::new(Arc::new(move |tool, args| {
        match fail_flag.load(std::sync::atomic::Ordering::Acquire) {
            1 => bail!("simulated driver failure with secret-value-do-not-leak"),
            2 => Err(super::super::native_input::NativeInputError::not_started(
                DesktopInputFailure::PasteNotAccepted,
            )
            .into()),
            _ => {
                if tool == "press_key" && args["key"] == "ENTER" {
                    notify_enter.notify_one();
                }
                Ok(())
            }
        }
    }))
    .await;

    // 1. Single chunk over 8,192 bytes is refused without mutating owner field.
    let oversize_chunk = format!(
        "SECRET-CHUNK-{}",
        "x".repeat(OWNER_TYPE_TEXT_CHUNK_MAX_BYTES)
    );
    let f1 = fixture.binary_input_frame(
        1,
        1,
        "type_text",
        json!({"text": oversize_chunk}),
        &fixture.secret,
    );
    fixture.runtime.binary(&f1).await;
    let err1 = fixture.recv_activity_json().await;
    assert_eq!(err1["tool"], "");
    assert_eq!(err1["event"], "input_error");
    assert_eq!(err1["input_tool"], "type_text");
    assert_eq!(err1["reason"], "text_limit_exceeded");
    assert_eq!(err1["limit_bytes"], OWNER_TYPE_TEXT_CHUNK_MAX_BYTES);
    assert!(!err1.to_string().contains("SECRET-CHUNK"));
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
            .is_empty(),
        "oversized chunk must not pollute owner field"
    );

    // 2. Serialized arguments over 16,384 bytes (newline-heavy JSON escaping).
    let oversize_json = "\n".repeat(OWNER_TYPE_TEXT_CHUNK_MAX_BYTES);
    let f2 = fixture.binary_input_frame(
        2,
        1,
        "type_text",
        json!({"text": oversize_json}),
        &fixture.secret,
    );
    fixture.runtime.binary(&f2).await;
    let err2 = fixture.recv_activity_json().await;
    assert_eq!(err2["reason"], "input_limit_exceeded");
    assert_eq!(err2["limit_bytes"], OWNER_INPUT_ARGS_MAX_BYTES);

    // 3. Cumulative field limit (> 16,384 bytes across chunks).
    let half = "m".repeat(OWNER_TYPE_TEXT_CHUNK_MAX_BYTES);
    let f3 = fixture.binary_input_frame(3, 1, "type_text", json!({"text": half}), &fixture.secret);
    let f4 = fixture.binary_input_frame(4, 1, "type_text", json!({"text": half}), &fixture.secret);
    let f5 = fixture.binary_input_frame(
        5,
        1,
        "type_text",
        json!({"text": "SECRET-OVERFLOW-1"}),
        &fixture.secret,
    );
    fixture.runtime.binary(&f3).await;
    fixture.runtime.binary(&f4).await;
    fixture.runtime.binary(&f5).await;
    let err3 = fixture.recv_activity_json().await;
    assert_eq!(err3["reason"], "field_limit_exceeded");
    assert_eq!(err3["limit_bytes"], OWNER_FIELD_TEXT_MAX_BYTES);
    assert!(!err3.to_string().contains("SECRET-OVERFLOW"));

    // 4. Reset the field with Enter, then refuse a paste before native dispatch.
    let f6 =
        fixture.binary_input_frame(6, 1, "press_key", json!({"key": "ENTER"}), &fixture.secret);
    fixture.runtime.binary(&f6).await;
    tokio::time::timeout(Duration::from_secs(5), enter_handled.notified())
        .await
        .expect("driver handled Enter");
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
            .is_empty(),
        "Enter must flush the owner field"
    );

    fail_mode.store(2, std::sync::atomic::Ordering::Release);
    let f7 =
        fixture.binary_input_frame(7, 1, "type_text", json!({"text": "hello"}), &fixture.secret);
    fixture.runtime.binary(&f7).await;
    let err4 = fixture.recv_activity_json().await;
    assert_eq!(err4["tool"], "");
    assert_eq!(err4["event"], "input_error");
    assert_eq!(err4["input_tool"], "type_text");
    assert_eq!(err4["reason"], "paste_not_accepted");
    assert_eq!(err4["code"], 12407);
    assert!(err4.get("input_paused").is_none());

    // 5. An uncertain native driver failure still emits a metadata-only error.
    fail_mode.store(1, std::sync::atomic::Ordering::Release);
    let f8 = fixture.binary_input_frame(
        8,
        1,
        "type_text",
        json!({"text": "交接-secret-paste"}),
        &fixture.secret,
    );
    fixture.runtime.binary(&f8).await;
    let err5 = fixture.recv_activity_json().await;
    assert_eq!(err5["tool"], "");
    assert_eq!(err5["event"], "input_error");
    assert_eq!(err5["input_tool"], "type_text");
    assert_eq!(err5["reason"], "input_delivery_uncertain");
    assert_eq!(err5["input_paused"], true);
    assert!(err5.get("text_not_inserted").is_none());
    assert!(!err5.to_string().contains("secret-value-do-not-leak"));
    assert_eq!(err5["code"], 12407);
    assert!(!err5.to_string().contains("交接-secret-paste"));

    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn out_of_order_and_unauthenticated_binary_frames_cannot_corrupt_order_or_spoof_errors() {
    let recorded = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink = recorded.clone();
    let mut fixture = TestDesktopFixture::new(Arc::new(move |tool, args| {
        if tool == "type_text" {
            sink.lock()
                .unwrap()
                .push(args["text"].as_str().unwrap().to_owned());
        }
        Ok(())
    }))
    .await;

    // Forged frame with wrong signing secret and huge sequence number.
    let wrong_secret = Uuid::new_v4().as_bytes().to_vec();
    let forged = fixture.binary_input_frame(
        999_999,
        1,
        "type_text",
        json!({"text": "forged"}),
        &wrong_secret,
    );
    fixture.runtime.binary(&forged).await;

    // Valid sequence 2 succeeds, then out-of-order sequence 1 is rejected, then 3 succeeds.
    let f2 =
        fixture.binary_input_frame(2, 1, "type_text", json!({"text": "first"}), &fixture.secret);
    let f1 =
        fixture.binary_input_frame(1, 1, "type_text", json!({"text": "stale"}), &fixture.secret);
    let f3 = fixture.binary_input_frame(
        3,
        1,
        "type_text",
        json!({"text": "second"}),
        &fixture.secret,
    );
    fixture.runtime.binary(&f2).await;
    fixture.runtime.binary(&f1).await;
    fixture.runtime.binary(&f3).await;

    let err = fixture.recv_activity_json().await;
    assert_eq!(err["event"], "input_error");
    assert_eq!(err["input_tool"], "type_text");
    assert_eq!(err["reason"], "input_refused");
    assert_eq!(err["code"], 12407);

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if recorded.lock().unwrap().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("valid frames 2 and 3 applied");
    assert_eq!(*recorded.lock().unwrap(), vec!["first", "second"]);
    // The hook records the native write before the FIFO worker confirms it.
    let completed = tokio::time::timeout(
        Duration::from_secs(5),
        fixture.runtime.desktop.input_serial.lock(),
    )
    .await
    .expect("valid frames confirmed by the FIFO worker");
    drop(completed);

    // Hand-back followed by stale-revision input must not emit a spurious error.
    let hand_back = fixture
        .runtime
        .handle(
            TestDesktopFixture::signed_request(
                "test-node",
                Operation::DesktopControl,
                json!({
                    "display": "secure",
                    "session_id": fixture.session_id.to_string(),
                    "owner": false,
                    "viewer_id": "owner-1",
                    "revision": 2
                }),
                &fixture.secret,
            ),
            &fixture.secret,
        )
        .await;
    assert_eq!(hand_back["controller"], "agent");
    let stale =
        fixture.binary_input_frame(4, 1, "type_text", json!({"text": "late"}), &fixture.secret);
    fixture.runtime.binary(&stale).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        fixture.outbound.try_recv().is_err(),
        "stale controller refusal after hand-back must stay silent"
    );

    fixture.runtime.shutdown().await;
}
