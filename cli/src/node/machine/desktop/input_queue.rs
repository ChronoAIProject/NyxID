use super::*;
use nyxid_machine::{Operation, Request};

/// Bounded FIFO buffer for binary owner input frames awaiting sequential execution.
const OWNER_INPUT_QUEUE_CAPACITY: usize = 256;

pub struct QueuedInput {
    session_id: Uuid,
    sequence: u64,
    display: Display,
    request: Request,
    secret: zeroize::Zeroizing<Vec<u8>>,
}

impl Runtime {
    async fn desktop_target_runtime(
        self: &Arc<Self>,
        context_id: Option<&str>,
    ) -> Option<Arc<Self>> {
        let Some(id) = context_id else {
            return Some(Arc::clone(self));
        };
        #[cfg(target_os = "linux")]
        {
            self.contexts.lock().await.runtimes.get(id).cloned()
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = id;
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn emit_input_error(
        self: &Arc<Self>,
        display: Display,
        session_id: Uuid,
        context_id: Option<&str>,
        input_tool: &str,
        reason: &str,
        code: Option<u64>,
        limit_bytes: Option<u64>,
    ) {
        if !matches!(
            input_tool,
            "move_cursor" | "click" | "drag" | "scroll" | "type_text" | "press_key" | "hotkey"
        ) {
            return;
        }
        let Some(target) = self.desktop_target_runtime(context_id).await else {
            return;
        };
        let desktop = target.desktop_for(display);
        let frame = {
            let mut session = desktop.session.lock().await;
            let Some(active) = session
                .as_mut()
                .filter(|s| s.id == session_id && s.controller.is_some())
            else {
                return;
            };
            // Metadata only: never echo typed text, paths, or untrusted input.
            let mut payload = json!({
                "tool": "",
                "event": "input_error",
                "input_tool": input_tool,
                "reason": reason,
            });
            if let Some(code) = code {
                payload["code"] = json!(code);
            }
            if let Some(limit_bytes) = limit_bytes {
                payload["limit_bytes"] = json!(limit_bytes);
            }
            let Ok(bytes) = serde_json::to_vec(&payload) else {
                return;
            };
            active.sequence += 1;
            active.refreshed = Instant::now();
            Frame {
                kind: Kind::DesktopActivity,
                end: false,
                id: active.id,
                sequence: active.sequence,
                bytes: &bytes,
            }
            .encode()
            .ok()
        };
        if let Some(frame) = frame
            && let Some(sender) = desktop.sender.lock().await.clone()
        {
            let _ = tokio::time::timeout(
                Duration::from_millis(200),
                sender.send(crate::node::ws_client::NodeWsMessage::Binary(frame)),
            )
            .await;
        }
    }

    async fn process_input_frame(self: &Arc<Self>, item: QueuedInput) {
        let tool = item
            .request
            .parameters
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let context_id = item
            .request
            .parameters
            .get("context_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let result = self
            .handle_desktop_input_frame(item.request, &item.secret, item.sequence)
            .await;
        if let Some(error) = result.get("error") {
            let code = error["code"].as_u64();
            if code == Some(12401) {
                return;
            }
            let reason = error["reason"].as_str().unwrap_or("input_refused");
            if matches!(reason, "controller_required" | "controller_changed") {
                return;
            }
            if reason == "coordinates_unavailable" && tool != "type_text" {
                return;
            }
            self.emit_input_error(
                item.display,
                item.session_id,
                context_id.as_deref(),
                &tool,
                reason,
                code,
                error["limit_bytes"].as_u64(),
            )
            .await;
        }
    }

    pub(in crate::node::machine) async fn input_frame(self: &Arc<Self>, frame: Frame<'_>) {
        if frame.kind != Kind::Input {
            return;
        }
        let Ok(request) = serde_json::from_slice::<Request>(frame.bytes) else {
            return;
        };
        if request.operation != Operation::DesktopInput
            || request.parameters["session_id"] != frame.id.to_string()
        {
            return;
        }
        let Ok(display) = Display::from_parameters(&request.parameters) else {
            return;
        };
        let Some(secret) = self.desktop_secret.lock().await.clone() else {
            return;
        };
        let context_id = request
            .parameters
            .get("context_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let Some(target) = self.desktop_target_runtime(context_id.as_deref()).await else {
            return;
        };
        let desktop = target.desktop_for(display);
        let (queue_tx, _) = desktop.input_queue.get_or_init(|| {
            let (tx, mut rx) =
                tokio::sync::mpsc::channel::<QueuedInput>(OWNER_INPUT_QUEUE_CAPACITY);
            let weak = Arc::downgrade(self);
            let worker = tokio::spawn(async move {
                while let Some(item) = rx.recv().await {
                    let Some(runtime) = weak.upgrade() else {
                        break;
                    };
                    runtime.process_input_frame(item).await;
                }
            });
            (tx, worker)
        });
        let queued = QueuedInput {
            session_id: frame.id,
            sequence: frame.sequence,
            display,
            request,
            secret,
        };
        if let Err(tokio::sync::mpsc::error::TrySendError::Full(queued)) = queue_tx.try_send(queued)
        {
            let verified = self
                .replay
                .lock()
                .await
                .verify_signature_and_freshness(
                    &queued.request,
                    &self.node_id,
                    &queued.secret,
                    chrono::Utc::now().timestamp(),
                )
                .is_ok();
            if !verified {
                return;
            }
            let authorized = {
                let session = desktop.session.lock().await;
                session.as_ref().is_some_and(|active| {
                    active.id == queued.session_id
                        && active.controller.is_some()
                        && active.controller.as_deref()
                            == queued.request.parameters["viewer_id"].as_str()
                        && queued.request.parameters["revision"].as_u64()
                            == Some(active.control_revision)
                })
            };
            if authorized {
                let tool = queued
                    .request
                    .parameters
                    .get("tool")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                self.emit_input_error(
                    queued.display,
                    queued.session_id,
                    context_id.as_deref(),
                    tool,
                    DesktopInputFailure::QueueFull.reason(),
                    Some(12407),
                    None,
                )
                .await;
            }
        }
    }
}
