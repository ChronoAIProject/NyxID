use super::*;
use crate::node::ws_client::NodeWsMessage;
use nyxid_machine::config::Config;

impl Runtime {
    pub(crate) async fn hold_desktop_input_for_test(
        &self,
    ) -> tokio::sync::MutexGuard<'_, Option<zeroize::Zeroizing<Vec<u8>>>> {
        self.desktop_secret.lock().await
    }
}

struct TestDesktopFixture {
    _root: tempfile::TempDir,
    runtime: Arc<Runtime>,
    session_id: Uuid,
    secret: Vec<u8>,
    outbound: tokio::sync::mpsc::Receiver<NodeWsMessage>,
}

impl TestDesktopFixture {
    async fn new(hook: TestInputHook) -> Self {
        let root = tempfile::tempdir().unwrap();
        let config_dir = root.path().join("node");
        std::fs::create_dir_all(&config_dir).unwrap();
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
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
        .unwrap();
        let secret = Uuid::new_v4().as_bytes().to_vec();
        let (tx, outbound) = tokio::sync::mpsc::channel(64);
        *runtime.desktop.sender.lock().await = Some(tx.into());
        *runtime.desktop_secret.lock().await = Some(zeroize::Zeroizing::new(secret.clone()));
        *runtime.desktop.test_input.lock().unwrap() = Some(hook);
        let session_id = Uuid::new_v4();
        let open = runtime
            .handle(
                Self::signed_request(
                    "test-node",
                    Operation::DesktopOpen,
                    json!({"display":"secure","session_id":session_id.to_string()}),
                    &secret,
                ),
                &secret,
            )
            .await;
        assert_eq!(open["streaming"], true, "open: {open}");
        let control = runtime
            .handle(
                Self::signed_request(
                    "test-node",
                    Operation::DesktopControl,
                    json!({
                        "display": "secure",
                        "session_id": session_id.to_string(),
                        "owner": true,
                        "viewer_id": "owner-1",
                        "revision": 1
                    }),
                    &secret,
                ),
                &secret,
            )
            .await;
        assert_eq!(control["controller"], "owner", "control: {control}");
        Self {
            _root: root,
            runtime,
            session_id,
            secret,
            outbound,
        }
    }

    fn signed_request(
        node_id: &str,
        operation: Operation,
        parameters: Value,
        secret: &[u8],
    ) -> Request {
        let mut request = Request {
            version: 1,
            authority: None,
            external_authority: None,
            request_id: Uuid::new_v4().to_string(),
            node_id: node_id.into(),
            operation,
            parameters,
            timestamp: chrono::Utc::now().timestamp(),
            nonce: Uuid::new_v4().to_string(),
            signature: String::new(),
        };
        request.signature = nyxid_machine::signing::sign(&request, secret);
        request
    }

    fn binary_input_frame(
        &self,
        sequence: u64,
        revision: u64,
        tool: &str,
        arguments: Value,
        secret: &[u8],
    ) -> Vec<u8> {
        Self::binary_input_frame_for(
            self.session_id,
            None,
            sequence,
            revision,
            tool,
            arguments,
            secret,
        )
    }

    fn binary_input_frame_for(
        session_id: Uuid,
        context_id: Option<&str>,
        sequence: u64,
        revision: u64,
        tool: &str,
        arguments: Value,
        secret: &[u8],
    ) -> Vec<u8> {
        let mut parameters = json!({
            "display": "secure",
            "session_id": session_id.to_string(),
            "viewer_id": "owner-1",
            "revision": revision,
            "tool": tool,
            "arguments": arguments,
        });
        if let Some(context_id) = context_id {
            parameters["context_id"] = json!(context_id);
        }
        let request =
            Self::signed_request("test-node", Operation::DesktopInput, parameters, secret);
        Self::encode_input(session_id, sequence, &request)
    }

    fn encode_input(session_id: Uuid, sequence: u64, request: &Request) -> Vec<u8> {
        let payload = serde_json::to_vec(request).unwrap();
        Frame {
            kind: Kind::Input,
            end: false,
            id: session_id,
            sequence,
            bytes: &payload,
        }
        .encode()
        .unwrap()
    }

    async fn recv_activity_json(&mut self) -> Value {
        self.recv_activity().await.1
    }

    async fn recv_activity(&mut self) -> (u64, Value) {
        let msg = tokio::time::timeout(Duration::from_secs(5), self.outbound.recv())
            .await
            .expect("timed out waiting for desktop frame")
            .expect("outbound channel closed");
        let NodeWsMessage::Binary(bytes) = msg else {
            panic!("expected binary desktop frame");
        };
        let frame = Frame::decode(&bytes).unwrap();
        assert_eq!(frame.kind, Kind::DesktopActivity);
        assert_eq!(frame.id, self.session_id);
        (frame.sequence, serde_json::from_slice(frame.bytes).unwrap())
    }
}

mod input;
mod native_delivery;
mod privacy_capacity;
mod routing;
