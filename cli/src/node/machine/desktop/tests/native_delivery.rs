use super::*;
use std::sync::Mutex as SyncMutex;

const A: &str = "synthetic alpha";
const B: &str = " synthetic beta";

fn text(fixture: &TestDesktopFixture, value: &str) -> Value {
    json!({
        "session_id": fixture.session_id, "viewer_id": "owner-1", "revision": 1,
        "tool": "type_text", "arguments": {"text": value},
    })
}

fn control(fixture: &TestDesktopFixture, revision: u64, owner: bool) -> Value {
    json!({
        "session_id": fixture.session_id, "viewer_id": "owner-1", "revision": revision,
        "owner": owner,
    })
}

fn assert_delivery_refused(result: Result<Value>) {
    let error = result.expect_err("the unconfirmed field must keep its controller");
    assert_eq!(
        error.downcast_ref::<DesktopInputFailure>(),
        Some(&DesktopInputFailure::DeliveryUncertain),
    );
}

async fn assert_excluded(fixture: &TestDesktopFixture) {
    assert!(
        fixture.runtime.owner_in_control(),
        "agent exclusion must remain active"
    );
    let session = fixture.runtime.desktop.session.lock().await;
    assert_eq!(session.as_ref().unwrap().control_revision, 1);
    assert!(!session.as_ref().unwrap().owner_field.is_empty());
}

async fn failed_chunk(partial: bool) {
    let field = Arc::new(SyncMutex::new(String::new()));
    let native = field.clone();
    let mut fixture = TestDesktopFixture::new(Arc::new(move |_, args| {
        let value = args["text"].as_str().unwrap();
        if value == B {
            if partial {
                native.lock().unwrap().push_str(&B[..7]);
                return Err(DesktopInputFailure::PasteNotAccepted.into());
            }
            bail!("synthetic native delivery failure");
        }
        native.lock().unwrap().push_str(value);
        Ok(())
    }))
    .await;

    fixture
        .runtime
        .desktop_input(&text(&fixture, A))
        .await
        .unwrap();
    let frame = fixture.binary_input_frame(1, 1, "type_text", json!({"text": B}), &fixture.secret);
    fixture.runtime.binary(&frame).await;
    assert_eq!(
        fixture.recv_activity_json().await,
        json!({
            "tool": "", "event": "input_error", "input_tool": "type_text",
            "reason": "input_delivery_uncertain", "code": 12407, "input_paused": true,
            "input_recovery": recovery(&fixture, "uncertain"),
        }),
    );
    let expected = if partial {
        format!("{A}{}", &B[..7])
    } else {
        A.to_owned()
    };
    assert!(
        *field.lock().unwrap() == expected,
        "verify the native test field"
    );
    assert_control_refused(&fixture, 2, false, "uncertain").await;
    assert_excluded(&fixture).await;
    for _ in 0..2 {
        assert_open_recovery(&fixture, "uncertain").await;
        fixture.runtime.disconnect().await;
    }
    let dev_id = Uuid::new_v4();
    let dev_open = fixture
        .runtime
        .open_display_session(dev_id, Display::Dev, false)
        .await
        .unwrap();
    assert_eq!(
        dev_open["input_recovery"],
        json!(DesktopInputRecoveryV1::new(
            fixture.runtime.runtime_id.clone(),
            dev_id,
            DesktopDeliveryState::Confirmed,
        ))
    );
    assert!(
        fixture
            .runtime
            .open_display_session(dev_id, Display::Secure, false)
            .await
            .is_err()
    );
    assert_open_recovery(&fixture, "uncertain").await;
    assert!(
        fixture
            .runtime
            .desktop_control(&control(&fixture, 3, true))
            .await
            .is_err()
    );
    assert_excluded(&fixture).await;
}

#[tokio::test]
async fn restarted_runtime_reports_confirmed_under_its_new_identity() {
    let previous = TestDesktopFixture::new(Arc::new(|_, _| Ok(()))).await;
    let config_dir = previous._root.path().join("restarted-node");
    std::fs::create_dir_all(&config_dir).unwrap();
    let restarted = Runtime::new(
        &Config {
            computer: true,
            allow_root: true,
            roots: vec![previous._root.path().join("workspace")],
            ..Default::default()
        },
        "test-node",
        &config_dir,
    )
    .unwrap();
    assert_ne!(restarted.runtime_id, previous.runtime.runtime_id);
    let opened = restarted
        .desktop_open(&json!({"session_id": previous.session_id}))
        .await
        .unwrap();
    assert_eq!(
        opened["input_recovery"],
        json!(DesktopInputRecoveryV1::new(
            restarted.runtime_id.clone(),
            previous.session_id,
            DesktopDeliveryState::Confirmed,
        ))
    );
    assert!(!restarted.owner_in_control());
}

fn recovery(fixture: &TestDesktopFixture, state: &str) -> Value {
    json!({
        "version": 1,
        "runtime_id": fixture.runtime.runtime_id,
        "session_id": fixture.session_id,
        "delivery_state": state,
    })
}

async fn assert_open_recovery(fixture: &TestDesktopFixture, state: &str) {
    let opened = fixture
        .runtime
        .desktop_open(&json!({"session_id": fixture.session_id, "refresh_frame": true}))
        .await
        .unwrap();
    assert_eq!(opened["input_recovery"], recovery(fixture, state));
}

async fn assert_control_refused(
    fixture: &TestDesktopFixture,
    revision: u64,
    owner: bool,
    state: &str,
) {
    let result = fixture
        .runtime
        .handle(
            TestDesktopFixture::signed_request(
                "test-node",
                Operation::DesktopControl,
                control(fixture, revision, owner),
                &fixture.secret,
            ),
            &fixture.secret,
        )
        .await;
    assert_eq!(result["error"]["reason"], "input_delivery_uncertain");
    assert_eq!(result["error"]["code"], 12407);
    assert_eq!(result["error"]["input_paused"], true);
    assert_eq!(result["error"]["input_recovery"], recovery(fixture, state));
}

#[tokio::test]
async fn refused_native_chunk_keeps_owner_exclusion() {
    failed_chunk(false).await;
}

#[tokio::test]
async fn partial_native_chunk_keeps_owner_exclusion() {
    failed_chunk(true).await;
}

async fn canceled_chunk(disconnect: bool) {
    let field = Arc::new(SyncMutex::new(String::new()));
    let native = field.clone();
    let started = Arc::new(tokio::sync::Notify::new());
    let entered = started.clone();
    let (resume, delayed) = std::sync::mpsc::channel();
    let delayed = SyncMutex::new(delayed);
    let fixture = TestDesktopFixture::new(Arc::new(move |_, args| {
        let value = args["text"].as_str().unwrap();
        if value == B {
            entered.notify_one();
            delayed
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            bail!("synthetic cancellation");
        }
        native.lock().unwrap().push_str(value);
        Ok(())
    }))
    .await;
    fixture
        .runtime
        .desktop_input(&text(&fixture, A))
        .await
        .unwrap();

    let runtime = fixture.runtime.clone();
    let next = text(&fixture, B);
    let task = tokio::spawn(async move { runtime.desktop_input(&next).await });
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    let display = Display::Secure;
    let prior = *fixture.runtime.control_for(display).borrow();
    assert_open_recovery(&fixture, "in_flight").await;
    let transition = tokio::time::timeout(Duration::from_secs(1), async {
        if disconnect {
            fixture.runtime.disconnect().await;
        } else {
            assert_control_refused(&fixture, 2, false, "in_flight").await;
        }
    })
    .await;
    let renewed_epoch = *fixture.runtime.control_for(display).borrow();
    resume.send(()).unwrap();
    assert_delivery_refused(task.await.unwrap());
    transition.expect("control transition must not wait for native I/O");
    assert_ne!(
        renewed_epoch, prior,
        "the native input epoch must be canceled"
    );
    assert!(
        *field.lock().unwrap() == A,
        "the second chunk never reached the native field"
    );
    if disconnect {
        assert_control_refused(&fixture, 2, true, "uncertain").await;
    }
    assert_excluded(&fixture).await;
    assert_open_recovery(&fixture, "uncertain").await;
    assert!(
        fixture
            .runtime
            .desktop_control(&control(&fixture, 3, false))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn hand_back_cancels_in_flight_native_chunk_and_keeps_owner_exclusion() {
    canceled_chunk(false).await;
}

#[tokio::test]
async fn disconnect_cancels_in_flight_native_chunk_and_keeps_owner_exclusion() {
    canceled_chunk(true).await;
}

#[tokio::test]
async fn proven_pre_dispatch_refusal_protects_only_the_confirmed_field() {
    use super::super::native_input::NativeInputError;

    let field = Arc::new(SyncMutex::new(String::new()));
    let native = field.clone();
    let started = Arc::new(tokio::sync::Notify::new());
    let entered = started.clone();
    let (resume, delayed) = std::sync::mpsc::channel();
    let delayed = SyncMutex::new(delayed);
    let fixture = TestDesktopFixture::new(Arc::new(move |_, args| {
        let value = args["text"].as_str().unwrap();
        if value == B {
            entered.notify_one();
            delayed
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            return Err(NativeInputError::not_started(DesktopInputFailure::InputRefused).into());
        }
        native.lock().unwrap().push_str(value);
        Ok(())
    }))
    .await;

    fixture
        .runtime
        .desktop_input(&text(&fixture, A))
        .await
        .unwrap();
    let runtime = fixture.runtime.clone();
    let next = text(&fixture, B);
    let task = tokio::spawn(async move { runtime.desktop_input(&next).await });
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    assert_control_refused(&fixture, 2, false, "in_flight").await;
    resume.send(()).unwrap();
    let error = task.await.unwrap().unwrap_err();
    assert_eq!(
        error.downcast_ref::<DesktopInputFailure>(),
        Some(&DesktopInputFailure::ControllerChanged),
    );
    assert_open_recovery(&fixture, "confirmed").await;
    assert!(*field.lock().unwrap() == A, "verify the native test field");
    fixture
        .runtime
        .desktop_control(&control(&fixture, 2, false))
        .await
        .unwrap();
    assert!(!fixture.runtime.owner_in_control());
    let redactor = fixture.runtime.redactor.lock().await;
    assert!(redactor.redact(&field.lock().unwrap()) == "[redacted]");
    assert!(
        redactor.redact(B) == B,
        "the proven unsent suffix consumes no patterns"
    );
}

#[tokio::test]
async fn queued_chunk_requires_a_fresh_grant_after_canceled_delivery() {
    use super::super::native_input::NativeInputError;

    let field = Arc::new(SyncMutex::new(String::new()));
    let native = field.clone();
    let started = Arc::new(tokio::sync::Notify::new());
    let entered = started.clone();
    let (resume, delayed) = std::sync::mpsc::channel();
    let delayed = SyncMutex::new(delayed);
    let fixture = TestDesktopFixture::new(Arc::new(move |_, args| {
        let value = args["text"].as_str().unwrap();
        if value == A {
            entered.notify_one();
            delayed
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            return Err(NativeInputError::not_started(DesktopInputFailure::InputRefused).into());
        }
        native.lock().unwrap().push_str(value);
        Ok(())
    }))
    .await;

    let runtime = fixture.runtime.clone();
    let first = text(&fixture, A);
    let task = tokio::spawn(async move { runtime.desktop_input(&first).await });
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    let second = text(&fixture, B);
    let queued = fixture.runtime.desktop_input(&second);
    tokio::pin!(queued);
    assert!(futures::poll!(&mut queued).is_pending());

    assert_control_refused(&fixture, 2, false, "in_flight").await;
    resume.send(()).unwrap();
    let canceled = task.await.unwrap().unwrap_err();
    assert_eq!(
        canceled.downcast_ref::<DesktopInputFailure>(),
        Some(&DesktopInputFailure::ControllerChanged),
    );
    assert_open_recovery(&fixture, "confirmed").await;
    let refused = queued
        .await
        .expect_err("the old grant must reject queued input");
    assert_eq!(
        refused.downcast_ref::<DesktopInputFailure>(),
        Some(&DesktopInputFailure::ControllerChanged),
    );
    assert!(field.lock().unwrap().is_empty());
    assert!(fixture.runtime.owner_in_control());

    fixture
        .runtime
        .desktop_control(&control(&fixture, 2, true))
        .await
        .unwrap();
    let mut fresh = text(&fixture, B);
    fresh["revision"] = json!(2);
    fixture.runtime.desktop_input(&fresh).await.unwrap();
    assert_eq!(*field.lock().unwrap(), B);
}

#[tokio::test]
async fn undelivered_paste_reports_refusal_without_pausing_input() {
    let field = Arc::new(SyncMutex::new(String::new()));
    let native = field.clone();
    let mut fixture = TestDesktopFixture::new(Arc::new(move |_, args| {
        let value = args["text"].as_str().unwrap();
        if value == B {
            // The page never requested the pasted text, so nothing was inserted.
            return Err(super::super::native_input::NativeInputError::not_started(
                DesktopInputFailure::PasteNotAccepted,
            )
            .into());
        }
        native.lock().unwrap().push_str(value);
        Ok(())
    }))
    .await;

    fixture
        .runtime
        .desktop_input(&text(&fixture, A))
        .await
        .unwrap();
    let frame = fixture.binary_input_frame(1, 1, "type_text", json!({"text": B}), &fixture.secret);
    fixture.runtime.binary(&frame).await;
    assert_eq!(
        fixture.recv_activity_json().await,
        json!({
            "tool": "", "event": "input_error", "input_tool": "type_text",
            "reason": "paste_not_accepted", "code": 12407,
            "input_recovery": recovery(&fixture, "confirmed"),
        }),
    );
    assert_open_recovery(&fixture, "confirmed").await;
    assert_eq!(*field.lock().unwrap(), A);

    fixture
        .runtime
        .desktop_input(&text(&fixture, " synthetic gamma"))
        .await
        .expect("input continues after a refused paste");
    assert_eq!(*field.lock().unwrap(), format!("{A} synthetic gamma"));
    fixture
        .runtime
        .desktop_control(&control(&fixture, 2, false))
        .await
        .expect("hand-back is not blocked by a refused paste");
    assert!(!fixture.runtime.owner_in_control());
}
