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
    let hand_back = fixture
        .runtime
        .desktop_control(&control(&fixture, 2, false))
        .await;
    assert_delivery_refused(hand_back);
    assert_excluded(&fixture).await;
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
    let transition = tokio::time::timeout(Duration::from_secs(1), async {
        if disconnect {
            fixture.runtime.disconnect().await;
            None
        } else {
            Some(
                fixture
                    .runtime
                    .desktop_control(&control(&fixture, 2, false))
                    .await,
            )
        }
    })
    .await;
    let renewed_epoch = *fixture.runtime.control_for(display).borrow();
    resume.send(()).unwrap();
    assert_delivery_refused(task.await.unwrap());
    let transition = transition.expect("control transition must not wait for native I/O");
    assert_ne!(
        renewed_epoch, prior,
        "the native input epoch must be canceled"
    );
    assert!(
        *field.lock().unwrap() == A,
        "the second chunk never reached the native field"
    );
    if let Some(result) = transition {
        assert_delivery_refused(result);
    } else {
        let takeover = fixture
            .runtime
            .desktop_control(&control(&fixture, 2, true))
            .await;
        assert_delivery_refused(takeover);
    }
    assert_excluded(&fixture).await;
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
    let fixture = TestDesktopFixture::new(Arc::new(move |_, args| {
        let value = args["text"].as_str().unwrap();
        if value == B {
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
    let error = fixture
        .runtime
        .desktop_input(&text(&fixture, B))
        .await
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<DesktopInputFailure>(),
        Some(&DesktopInputFailure::InputRefused),
    );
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
        }),
    );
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
