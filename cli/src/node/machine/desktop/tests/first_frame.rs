use super::{Display, Operation, Runtime, TestDesktopFixture, Uuid, json};
use nyxid_machine::config::Config;
use tokio::sync::mpsc;
use tokio::time::{Duration, timeout};

#[tokio::test]
async fn desktop_open_does_not_ack_streaming_before_capture_can_send_a_frame() {
    let root = tempfile::tempdir().expect("create runtime fixture");
    let config_dir = root.path().join("node");
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&config_dir).expect("create node config directory");
    std::fs::create_dir(&workspace).expect("create workspace directory");
    let runtime = Runtime::new(
        &Config {
            computer: true,
            allow_root: true,
            roots: vec![workspace],
            ..Default::default()
        },
        "test-node",
        &config_dir,
    )
    .expect("create computer-enabled runtime");
    let (tx, mut outbound) = mpsc::channel(64);
    let desktop = runtime.desktop_for(Display::Secure);
    *desktop.sender.lock().await = Some(tx);
    // Withhold the capture worker while still allowing an open request.
    assert!(desktop.capture.get().is_none());
    let secret = Uuid::new_v4();
    let request = TestDesktopFixture::signed_request(
        "test-node",
        Operation::DesktopOpen,
        json!({"display": "secure", "session_id": Uuid::new_v4().to_string()}),
        secret.as_bytes(),
    );
    let reply = timeout(
        Duration::from_secs(2),
        runtime.handle(request, secret.as_bytes()),
    )
    .await;

    assert!(matches!(
        outbound.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert!(
        !reply.is_ok_and(|response| response["streaming"] == true),
        "DesktopOpen acknowledged streaming:true while capture had no worker and queued no frame"
    );
}
