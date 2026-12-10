use super::*;

fn form(index: usize) -> String {
    format!(
        "START---{}T{index:09}-final-approved",
        "reviewed QA 已签收 ✅📦\n".repeat(405),
    )
}

#[tokio::test]
async fn capacity_refuses_before_text_and_pauses_the_queued_keys() {
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let native = observed.clone();
    let mut fixture = TestDesktopFixture::new(Arc::new(move |tool, _| {
        native.lock().unwrap().push(tool.to_owned());
        Ok(())
    }))
    .await;

    let prior_forms = (0..4).map(form).collect::<Vec<_>>();
    {
        let mut registry = fixture.runtime.redactor.lock().await;
        for field in &prior_forms {
            registry.register(field).expect("four long fields fit");
        }
    }

    let field = form(4);
    let split = field.floor_char_boundary(OWNER_TYPE_TEXT_CHUNK_MAX_BYTES);
    for (sequence, tool, args) in [
        (1, "type_text", json!({"text": &field[..split]})),
        (2, "type_text", json!({"text": &field[split..]})),
        (3, "press_key", json!({"key": "TAB"})),
        (4, "press_key", json!({"key": "ENTER"})),
    ] {
        let frame = fixture.binary_input_frame(sequence, 1, tool, args, &fixture.secret);
        fixture.runtime.binary(&frame).await;
    }

    let first = fixture.recv_activity_json().await;
    assert_eq!(first["reason"], "redactor_full");
    assert_eq!(
        first["input_tool"], "type_text",
        "privacy capacity must refuse the field before native input",
    );
    assert_eq!(first["code"], 12407);
    assert_eq!(first["input_paused"], true);
    assert_eq!(first["text_not_inserted"], true);
    assert!(!first.to_string().contains("final-approved"));
    for expected_tool in ["type_text", "press_key", "press_key"] {
        let refusal = fixture.recv_activity_json().await;
        assert_eq!(refusal["input_tool"], expected_tool);
        assert_eq!(refusal["reason"], "redactor_full");
        assert_eq!(refusal["input_paused"], true);
    }
    assert!(
        observed.lock().unwrap().is_empty(),
        "no native input while paused"
    );
    let registry = fixture.runtime.redactor.lock().await;
    assert!(
        prior_forms
            .iter()
            .all(|field| registry.redact(field) == "[redacted]")
    );
    drop(registry);
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn admitted_field_commits_before_tab_when_other_writers_fill_capacity() {
    let (events, mut native) = tokio::sync::mpsc::unbounded_channel();
    let fixture = TestDesktopFixture::new(Arc::new(move |tool, arguments| {
        let value = arguments["text"]
            .as_str()
            .or(arguments["key"].as_str())
            .unwrap();
        events.send((tool.to_owned(), value.to_owned())).unwrap();
        Ok(())
    }))
    .await;
    let text = form(5);
    let split = text.floor_char_boundary(OWNER_TYPE_TEXT_CHUNK_MAX_BYTES);
    let frame = fixture.binary_input_frame(
        1,
        1,
        "type_text",
        json!({"text": &text[..split]}),
        &fixture.secret,
    );
    fixture.runtime.binary(&frame).await;
    let (_, head) = tokio::time::timeout(Duration::from_secs(5), native.recv())
        .await
        .unwrap()
        .unwrap();
    {
        let mut registry = fixture.runtime.redactor.lock().await;
        for index in 0..3 {
            registry.register_credential(&form(index)).unwrap();
        }
        assert!(registry.register_credential(&form(3)).is_err());
    }
    for (sequence, tool, args) in [
        (2, "type_text", json!({"text": &text[split..]})),
        (3, "press_key", json!({"key": "TAB"})),
        (4, "press_key", json!({"key": "ENTER"})),
    ] {
        let frame = fixture.binary_input_frame(sequence, 1, tool, args, &fixture.secret);
        fixture.runtime.binary(&frame).await;
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        let (tool, tail) = native.recv().await.unwrap();
        assert_eq!(tool, "type_text");
        assert!(
            format!("{head}{tail}") == text,
            "complete UTF-8 native input"
        );
        assert_eq!(native.recv().await.unwrap().1, "TAB");
        assert_eq!(native.recv().await.unwrap().1, "ENTER");
    })
    .await
    .unwrap();
    let registry = fixture.runtime.redactor.lock().await;
    assert!(registry.redact(&text) == "[redacted]");
    drop(registry);
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn failed_field_commit_keeps_owner_exclusion_and_pending_text() {
    use nyxid_machine::text::Redactor;

    let fixture = TestDesktopFixture::new(Arc::new(|_, _| Ok(()))).await;
    let mut foreign = Redactor::default();
    {
        let mut session = fixture.runtime.desktop.session.lock().await;
        let active = session.as_mut().unwrap();
        active
            .owner_field
            .append(&mut foreign, "test field")
            .unwrap();
    }
    let reply = fixture.runtime.handle(TestDesktopFixture::signed_request(
        "test-node", Operation::DesktopControl,
        json!({"session_id": fixture.session_id, "viewer_id":"owner-1", "owner":false, "revision":2}),
        &fixture.secret,
    ), &fixture.secret).await;
    assert_eq!(reply["error"]["reason"], "redactor_full");
    assert!(fixture.runtime.owner_in_control());
    let session = fixture.runtime.desktop.session.lock().await;
    let active = session.as_ref().unwrap();
    assert_eq!(active.controller.as_deref(), Some("owner-1"));
    assert_eq!(active.control_revision, 1);
    assert!(!active.owner_field.is_empty());
}

#[tokio::test]
async fn disconnect_commits_pending_field_and_requires_fresh_control() {
    let fixture = TestDesktopFixture::new(Arc::new(|_, _| Ok(()))).await;
    let text = "desktop reconnect test field";
    let input = json!({
        "session_id":fixture.session_id, "viewer_id":"owner-1", "revision":1,
        "tool":"type_text", "arguments":{"text":text},
    });
    fixture.runtime.desktop_input(&input).await.unwrap();
    fixture.runtime.disconnect().await;
    assert!(fixture.runtime.redactor.lock().await.redact(text) == "[redacted]");
    assert!(fixture.runtime.desktop_input(&input).await.is_err());
    let revision =
        json!({"session_id":fixture.session_id, "viewer_id":"owner-1", "owner":true, "revision":2});
    fixture.runtime.desktop_control(&revision).await.unwrap();
    let tab = json!({
        "session_id":fixture.session_id, "viewer_id":"owner-1", "revision":2,
        "tool":"press_key", "arguments":{"key":"TAB"},
    });
    fixture.runtime.desktop_input(&tab).await.unwrap();
    assert!(fixture.runtime.redactor.lock().await.redact(text) == "[redacted]");
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn rejected_backspace_does_not_forget_native_field_contents() {
    let fixture = TestDesktopFixture::new(Arc::new(|tool, arguments| {
        if tool == "press_key" && arguments["key"] == "BACKSPACE" {
            return Err(super::super::native_input::NativeInputError::not_started(
                DesktopInputFailure::InputRefused,
            )
            .into());
        }
        Ok(())
    }))
    .await;
    let text = "owner test phrase";
    let params = |tool, arguments| {
        json!({
            "session_id":fixture.session_id, "viewer_id":"owner-1", "revision":1,
            "tool":tool, "arguments":arguments,
        })
    };
    fixture
        .runtime
        .desktop_input(&params("type_text", json!({"text":text})))
        .await
        .unwrap();
    assert!(
        fixture
            .runtime
            .desktop_input(&params("press_key", json!({"key":"BACKSPACE"})))
            .await
            .is_err()
    );
    fixture
        .runtime
        .desktop_input(&params("press_key", json!({"key":"TAB"})))
        .await
        .unwrap();
    assert!(fixture.runtime.redactor.lock().await.redact(text) == "[redacted]");
    fixture.runtime.shutdown().await;
}

#[tokio::test]
async fn renewed_controller_restores_navigation_without_resetting_capacity() {
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let native = observed.clone();
    let fixture = TestDesktopFixture::new(Arc::new(move |tool, _| {
        native.lock().unwrap().push(tool.to_owned());
        Ok(())
    }))
    .await;
    let prior = (0..4).map(form).collect::<Vec<_>>();
    {
        let mut registry = fixture.runtime.redactor.lock().await;
        for field in &prior {
            registry.register(field).unwrap();
        }
    }
    let input = |revision, tool, arguments| {
        json!({
            "session_id":fixture.session_id, "viewer_id":"owner-1", "revision":revision,
            "tool":tool, "arguments":arguments,
        })
    };
    let control = |revision, owner| {
        json!({
            "session_id":fixture.session_id, "viewer_id":"owner-1", "revision":revision, "owner":owner,
        })
    };
    let text = json!({"text":"new field"});
    let tab = json!({"key":"TAB"});
    assert!(
        fixture
            .runtime
            .desktop_input(&input(1, "type_text", text.clone()))
            .await
            .is_err()
    );
    assert!(
        fixture
            .runtime
            .desktop_control(&control(1, true))
            .await
            .is_err()
    );
    assert!(
        fixture
            .runtime
            .desktop_input(&input(1, "press_key", tab.clone()))
            .await
            .is_err()
    );
    fixture
        .runtime
        .desktop_control(&control(2, false))
        .await
        .unwrap();
    fixture
        .runtime
        .desktop_control(&control(3, true))
        .await
        .unwrap();
    assert!(
        fixture
            .runtime
            .desktop_input(&input(1, "press_key", tab.clone()))
            .await
            .is_err()
    );
    fixture
        .runtime
        .desktop_input(&input(3, "press_key", tab))
        .await
        .unwrap();
    assert!(
        fixture
            .runtime
            .desktop_input(&input(3, "type_text", text))
            .await
            .is_err()
    );
    assert_eq!(*observed.lock().unwrap(), ["press_key"]);
    assert!(
        prior.iter().all(
            |field| fixture.runtime.redactor.try_lock().unwrap().redact(field) == "[redacted]"
        )
    );
    fixture.runtime.shutdown().await;
}
