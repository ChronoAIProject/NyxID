//! Human capture and input are independent of cua agent sessions.
use super::{Runtime, native_desktop, string};
use anyhow::{Context, Result, bail};
use nyxid_machine::{
    Operation, Request,
    binary::{Frame, Kind},
    desktop::*,
};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use uuid::Uuid;

/// Maximum UTF-8 bytes accepted for a serialized owner-input `arguments` JSON object.
pub(super) const OWNER_INPUT_ARGS_MAX_BYTES: usize = 16_384;
/// Maximum cumulative UTF-8 bytes accumulated in `owner_text` for one field
/// (matching `Redactor::register`'s `MAX_SECRET_BYTES`).
pub(super) const OWNER_FIELD_TEXT_MAX_BYTES: usize = nyxid_machine::text::MAX_SECRET_BYTES;
/// Maximum raw UTF-8 bytes accepted in a single `type_text` frame.
pub(super) const OWNER_TYPE_TEXT_CHUNK_MAX_BYTES: usize = 8_192;
/// Bounded FIFO buffer for binary owner input frames awaiting sequential execution.
const OWNER_INPUT_QUEUE_CAPACITY: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum DesktopInputFailure {
    #[error("owner controller required")]
    ControllerRequired,
    #[error("desktop controller changed")]
    ControllerChanged,
    #[error("wait for the first desktop frame")]
    CoordinatesUnavailable,
    #[error("desktop input sequence out of order")]
    OutOfOrderSequence,
    #[error("desktop input limit exceeded")]
    InputLimitExceeded,
    #[error("owner text chunk limit exceeded")]
    TextLimitExceeded,
    #[error("owner input field limit exceeded")]
    FieldLimitExceeded,
    #[error("owner input redactor limit reached")]
    RedactorFull,
    #[error("owner input queue full")]
    QueueFull,
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    #[error("remote desktop did not accept pasted text")]
    PasteNotAccepted,
    #[error("owner input refused")]
    InputRefused,
}

impl DesktopInputFailure {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::ControllerRequired => "controller_required",
            Self::ControllerChanged => "controller_changed",
            Self::CoordinatesUnavailable => "coordinates_unavailable",
            Self::OutOfOrderSequence => "input_refused",
            Self::InputLimitExceeded => "input_limit_exceeded",
            Self::TextLimitExceeded => "text_limit_exceeded",
            Self::FieldLimitExceeded => "field_limit_exceeded",
            Self::RedactorFull => "redactor_full",
            Self::QueueFull => "input_queue_full",
            Self::PasteNotAccepted => "paste_not_accepted",
            Self::InputRefused => "input_refused",
        }
    }

    pub(super) fn limit_bytes(self) -> Option<usize> {
        match self {
            Self::InputLimitExceeded => Some(OWNER_INPUT_ARGS_MAX_BYTES),
            Self::TextLimitExceeded => Some(OWNER_TYPE_TEXT_CHUNK_MAX_BYTES),
            Self::FieldLimitExceeded => Some(OWNER_FIELD_TEXT_MAX_BYTES),
            _ => None,
        }
    }

    pub(super) fn public_message(self) -> &'static str {
        match self {
            Self::ControllerRequired => "owner controller required",
            Self::ControllerChanged => "desktop controller changed",
            Self::CoordinatesUnavailable => "wait for the first desktop frame",
            Self::OutOfOrderSequence => "desktop input sequence out of order",
            Self::InputLimitExceeded => "desktop input limit exceeded",
            Self::TextLimitExceeded => "owner text chunk limit exceeded",
            Self::FieldLimitExceeded => "owner input field limit exceeded",
            Self::RedactorFull => "owner input redactor limit reached",
            Self::QueueFull => "owner input queue full",
            Self::PasteNotAccepted => "remote desktop did not accept pasted text",
            Self::InputRefused => "owner input refused",
        }
    }
}

pub struct QueuedInput {
    session_id: Uuid,
    sequence: u64,
    display: Display,
    request: Request,
    secret: zeroize::Zeroizing<Vec<u8>>,
}

#[cfg(test)]
pub(super) type TestInputHook = Arc<dyn Fn(&str, &Value) -> Result<()> + Send + Sync>;

pub struct Session {
    pub id: Uuid,
    pub refreshed: Instant,
    pub controller: Option<String>,
    pub control_revision: u64,
    pub last_input_sequence: u64,
    pub owner_text: zeroize::Zeroizing<String>,
    pub frame_revision: u64,
    coordinates: Option<Coordinates>,
    pub budget: FrameBudget,
    sequence: u64,
    frame_sequence: u64,
    #[cfg(target_os = "macos")]
    last_hotkey_at: Option<Instant>,
}

impl Session {
    pub(super) async fn flush_owner_text(
        &mut self,
        redactor: &Mutex<nyxid_machine::text::Redactor>,
    ) -> Result<(), DesktopInputFailure> {
        if !self.owner_text.is_empty() {
            redactor
                .lock()
                .await
                .register(&self.owner_text)
                .map_err(|_| DesktopInputFailure::RedactorFull)?;
            self.owner_text = Default::default();
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn custody_test_session() -> Session {
    Session {
        id: Uuid::new_v4(),
        refreshed: Instant::now(),
        controller: None,
        control_revision: 0,
        last_input_sequence: 0,
        owner_text: zeroize::Zeroizing::new(String::new()),
        frame_revision: 0,
        coordinates: None,
        budget: FrameBudget::default(),
        sequence: 0,
        frame_sequence: 0,
        #[cfg(target_os = "macos")]
        last_hotkey_at: None,
    }
}

#[derive(Default)]
pub struct Desktop {
    pub session: Mutex<Option<Session>>,
    pub sender: Mutex<Option<tokio::sync::mpsc::Sender<crate::node::ws_client::NodeWsMessage>>>,
    pub capture: std::sync::OnceLock<tokio::task::JoinHandle<()>>,
    pub input_serial: Mutex<()>,
    pub input_queue: std::sync::OnceLock<(
        tokio::sync::mpsc::Sender<QueuedInput>,
        tokio::task::JoinHandle<()>,
    )>,
    #[cfg(target_os = "linux")]
    input: Arc<std::sync::Mutex<Option<native_desktop::Input>>>,
    #[cfg(test)]
    pub(super) test_input: std::sync::Mutex<Option<TestInputHook>>,
}
struct CaptureState {
    capture: native_desktop::Capture,
    encoder: native_desktop::Encoder,
    session: Uuid,
    revision: u64,
}
impl Runtime {
    pub(super) async fn desktop_activity(&self, tool: &str, display: Display) {
        let desktop = self.desktop_for(display);
        let mut session = desktop.session.lock().await;
        let Some(active) = session.as_mut().filter(|s| s.controller.is_none()) else {
            return;
        };
        // The native capture includes the cursor. No cua I/O or arguments enter
        // the metadata channel; takeover cannot wait for this notification.
        let Ok(bytes) = serde_json::to_vec(&json!({"tool":tool})) else {
            return;
        };
        active.sequence += 1;
        active.refreshed = Instant::now();
        let frame = Frame {
            kind: Kind::DesktopActivity,
            end: false,
            id: active.id,
            sequence: active.sequence,
            bytes: &bytes,
        }
        .encode();
        drop(session);
        if let Ok(frame) = frame
            && let Some(sender) = desktop.sender.lock().await.as_ref()
        {
            let _ = sender.try_send(crate::node::ws_client::NodeWsMessage::Binary(frame));
        }
    }

    pub(super) async fn desktop_open(&self, parameters: &Value) -> Result<Value> {
        let id = Uuid::parse_str(string(parameters, "session_id")?)?;
        let display = Display::from_parameters(parameters).map_err(anyhow::Error::msg)?;
        if display == Display::Secure {
            self.ensure_browser().await?;
        } else {
            self.ensure_dev_browser().await?;
        }
        let desktop = self.desktop_for(display);
        let mut session = desktop.session.lock().await;
        if session
            .as_ref()
            .is_some_and(|s| s.controller.is_none() && s.refreshed.elapsed() > IDLE_TIMEOUT)
        {
            *session = None;
        }
        if let Some(active) = session.as_mut() {
            if active.id != id {
                bail!("desktop session already open");
            }
            active.refreshed = Instant::now();
            if parameters["refresh_frame"] == true {
                active.frame_revision += 1;
                active.budget.reset();
            }
        } else {
            *session = Some(Session {
                id,
                refreshed: Instant::now(),
                controller: None,
                control_revision: 0,
                last_input_sequence: 0,
                owner_text: zeroize::Zeroizing::new(String::new()),
                frame_revision: 0,
                coordinates: None,
                budget: FrameBudget::default(),
                sequence: 0,
                frame_sequence: 0,
                #[cfg(target_os = "macos")]
                last_hotkey_at: None,
            });
        }
        Ok(json!({"session_id":id,"streaming":true}))
    }

    pub(super) async fn desktop_input(&self, parameters: &Value) -> Result<Value> {
        let display = Display::from_parameters(parameters).map_err(anyhow::Error::msg)?;
        let desktop = self.desktop_for(display);
        // Serialize owner input actions on this display so chunked `type_text`
        // frames cannot interleave or reorder between `owner_text` updates and
        // OS keystroke delivery. Control/capture paths never take this lock.
        let _serial = desktop.input_serial.lock().await;
        let mut session = desktop.session.lock().await;
        let active = session
            .as_mut()
            .ok_or(DesktopInputFailure::ControllerRequired)?;
        if parameters["session_id"] != active.id.to_string()
            || active.controller.as_deref() != parameters["viewer_id"].as_str()
            || parameters["revision"].as_u64() != Some(active.control_revision)
            || active.controller.is_none()
        {
            return Err(DesktopInputFailure::ControllerRequired.into());
        }
        if let Some(sequence) = parameters
            .get("_desktop_input_sequence")
            .and_then(Value::as_u64)
        {
            if sequence == 0 || sequence <= active.last_input_sequence {
                return Err(DesktopInputFailure::OutOfOrderSequence.into());
            }
            active.last_input_sequence = sequence;
        }
        let tool = string(parameters, "tool")
            .map_err(|_| DesktopInputFailure::InputRefused)?
            .to_owned();
        if !matches!(
            tool.as_str(),
            "move_cursor" | "click" | "drag" | "scroll" | "type_text" | "press_key" | "hotkey"
        ) {
            return Err(DesktopInputFailure::InputRefused.into());
        }
        let mut args = parameters["arguments"].clone();
        if !args.is_object() || args.to_string().len() > OWNER_INPUT_ARGS_MAX_BYTES {
            return Err(DesktopInputFailure::InputLimitExceeded.into());
        }
        if matches!(tool.as_str(), "move_cursor" | "click" | "drag" | "scroll") {
            active
                .coordinates
                .as_ref()
                .ok_or(DesktopInputFailure::CoordinatesUnavailable)?
                .translate(&mut args)
                .map_err(|_| DesktopInputFailure::InputRefused)?;
        }
        if tool == "type_text" {
            let value = string(&args, "text").map_err(|_| DesktopInputFailure::InputRefused)?;
            if value.len() > OWNER_TYPE_TEXT_CHUNK_MAX_BYTES {
                return Err(DesktopInputFailure::TextLimitExceeded.into());
            }
            if active.owner_text.len() + value.len() > OWNER_FIELD_TEXT_MAX_BYTES {
                return Err(DesktopInputFailure::FieldLimitExceeded.into());
            }
            active.owner_text.push_str(value);
        } else if tool == "press_key" && args["key"] == "BACKSPACE" {
            active.owner_text.pop();
        } else if matches!(tool.as_str(), "click" | "drag" | "press_key" | "hotkey") {
            active.flush_owner_text(&self.redactor).await?;
        }
        active.refreshed = Instant::now();
        #[cfg(target_os = "macos")]
        let (session_id, control_rev, hotkey_settle) = {
            let settle = native_desktop::input::post_hotkey_settle_delay(
                active.last_hotkey_at,
                &tool,
                Instant::now(),
            );
            if native_desktop::input::clears_post_hotkey_settle(&tool) {
                active.last_hotkey_at = None;
            }
            (active.id, active.control_revision, settle)
        };
        let control = self.control_for(display).subscribe();
        let revision = *control.borrow();
        drop(session);
        #[cfg(test)]
        {
            let test_hook = desktop.test_input.lock().expect("test input lock").clone();
            if let Some(hook) = test_hook {
                let tool_name = tool.clone();
                let args_value = args.clone();
                let control_check = control.clone();
                let result =
                    tokio::task::spawn_blocking(move || hook(&tool_name, &args_value)).await?;
                if let Err(err) = result {
                    if let Some(failure) = err.downcast_ref::<DesktopInputFailure>() {
                        return Err((*failure).into());
                    }
                    if *control_check.borrow() != revision {
                        return Err(DesktopInputFailure::ControllerChanged.into());
                    }
                    return Err(DesktopInputFailure::InputRefused.into());
                }
                return Ok(json!({"accepted":true}));
            }
        }
        #[cfg(target_os = "linux")]
        {
            let input = desktop.input.clone();
            let endpoint = self.display_endpoint(display);
            let control_check = control.clone();
            let result = tokio::task::spawn_blocking(move || -> Result<()> {
                let mut input = input
                    .lock()
                    .map_err(|_| anyhow::anyhow!("owner input stopped"))?;
                if *control.borrow() != revision {
                    return Err(DesktopInputFailure::ControllerChanged.into());
                }
                if input.is_none() {
                    *input = Some(native_desktop::Input::for_display(display, endpoint)?);
                }
                input
                    .as_mut()
                    .context("owner input unavailable")?
                    .send(&tool, &args, control, revision)
            })
            .await?;
            if let Err(err) = result {
                if let Some(failure) = err.downcast_ref::<DesktopInputFailure>() {
                    return Err((*failure).into());
                }
                if *control_check.borrow() != revision
                    || err.to_string().contains("desktop controller changed")
                {
                    return Err(DesktopInputFailure::ControllerChanged.into());
                }
                return Err(DesktopInputFailure::InputRefused.into());
            }
        }
        #[cfg(target_os = "macos")]
        {
            let mut control = control;
            if !hotkey_settle.is_zero() {
                tokio::select! {
                    biased;
                    _ = control.changed() => return Err(DesktopInputFailure::ControllerChanged.into()),
                    _ = tokio::time::sleep(hotkey_settle) => {}
                }
                if *control.borrow() != revision {
                    return Err(DesktopInputFailure::ControllerChanged.into());
                }
            }
            args["session"] = json!("nyxid-owner");
            args["target"] = json!({"kind":"desktop","display_id":"primary"});
            if tool == "click" {
                args["delivery_mode"] = json!("foreground");
                if args.get("count").is_some() {
                    args["count"] = json!(native_desktop::input::parse_click_count(&args));
                }
            }
            let result = tokio::select! {
                biased;
                _ = control.changed() => return Err(DesktopInputFailure::ControllerChanged.into()),
                result = self
                    .owner_driver
                    .as_ref()
                    .ok_or(DesktopInputFailure::InputRefused)?
                    .call(&tool, args) => match result {
                        Ok(value) => value,
                        Err(_) if *control.borrow() != revision => {
                            return Err(DesktopInputFailure::ControllerChanged.into());
                        }
                        Err(_) => return Err(DesktopInputFailure::InputRefused.into()),
                    },
            };
            if *control.borrow() != revision {
                return Err(DesktopInputFailure::ControllerChanged.into());
            }
            if result["isError"] == true {
                return Err(DesktopInputFailure::InputRefused.into());
            }
            if tool == "hotkey"
                && let Some(active) = desktop.session.lock().await.as_mut()
                && active.id == session_id
                && active.control_revision == control_rev
            {
                active.last_hotkey_at = Some(Instant::now());
            }
        }
        Ok(json!({"accepted":true}))
    }

    pub(super) fn start_capture(self: &Arc<Self>, display: Display) {
        let weak = Arc::downgrade(self);
        self.desktop_for(display).capture.get_or_init(|| {
            tokio::spawn(async move {
                let state = Arc::new(std::sync::Mutex::new(None));
                let mut interval = tokio::time::interval(FRAME_INTERVAL);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    let Some(runtime) = weak.upgrade() else {
                        break;
                    };
                    let _ = runtime.capture_once(display, state.clone()).await;
                }
            })
        });
    }

    async fn capture_once(
        &self,
        display: Display,
        state: Arc<std::sync::Mutex<Option<CaptureState>>>,
    ) -> Result<()> {
        let desktop = self.desktop_for(display);
        let snapshot = {
            let mut session = desktop.session.lock().await;
            if let Some(active) = session.as_ref()
                && active.refreshed.elapsed() > IDLE_TIMEOUT
                && active.controller.is_none()
            {
                *session = None;
            }
            session
                .as_ref()
                .filter(|s| s.refreshed.elapsed() <= IDLE_TIMEOUT)
                .map(|s| {
                    (
                        s.id,
                        s.frame_revision,
                        s.frame_sequence,
                        *self.control_for(display).borrow(),
                    )
                })
        };
        let Some((id, revision, base, control)) = snapshot else {
            tokio::task::spawn_blocking(move || {
                if let Ok(mut state) = state.lock() {
                    state.take();
                }
            })
            .await?;
            return Ok(());
        };
        let sender = desktop
            .sender
            .lock()
            .await
            .clone()
            .context("desktop offline")?;
        if sender.capacity() < 4 {
            return Ok(());
        }
        // Neither authority nor session locks are held across capture/encoding.
        #[cfg(target_os = "linux")]
        let endpoint = self.display_endpoint(display);
        let encoded = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut state = state
                .lock()
                .map_err(|_| anyhow::anyhow!("capture stopped"))?;
            if state.is_none() {
                *state = Some(CaptureState {
                    capture: native_desktop::Capture::for_display(
                        display,
                        #[cfg(target_os = "linux")]
                        endpoint,
                    )?,
                    encoder: native_desktop::Encoder::new(),
                    session: id,
                    revision,
                });
            }
            let state = state.as_mut().context("capture unavailable")?;
            let reset = state.session != id || state.revision != revision;
            state.session = id;
            state.revision = revision;
            let Some(pixels) = state.capture.capture()? else {
                return Ok(None);
            };
            state.encoder.encode(pixels, base, reset)
        })
        .await??;
        let Some((bytes, screen)) = encoded else {
            return Ok(());
        };
        let mut session = desktop.session.lock().await;
        let Some(active) = session.as_mut().filter(|s| s.id == id) else {
            return Ok(());
        };
        if *self.control_for(display).borrow() != control || active.frame_revision != revision {
            active.frame_revision += 1;
            return Ok(());
        }
        if !active.budget.admit(&bytes, bytes.len(), Instant::now()) {
            active.frame_revision += 1;
            return Ok(());
        }
        active.sequence += 1;
        let frame = Frame {
            kind: Kind::Desktop,
            end: false,
            id,
            sequence: active.sequence,
            bytes: &bytes,
        }
        .encode()
        .map_err(anyhow::Error::msg)?;
        if sender
            .try_send(crate::node::ws_client::NodeWsMessage::Binary(frame))
            .is_err()
        {
            active.frame_revision += 1;
            active.budget.reset();
        } else {
            active.frame_sequence = active.sequence;
            active.coordinates = Some(Coordinates {
                image: [
                    f64::from(u16::from_be_bytes(bytes[4..6].try_into()?)),
                    f64::from(u16::from_be_bytes(bytes[6..8].try_into()?)),
                ],
                screen,
            });
        }
        Ok(())
    }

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

    pub(super) async fn input_frame(self: &Arc<Self>, frame: Frame<'_>) {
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

/// The browser sends capture pixels; cua accepts display points on Retina and
/// display pixels on Linux. The capture's own metadata is the authority.
struct Coordinates {
    image: [f64; 2],
    screen: [f64; 2],
}
impl Coordinates {
    fn translate(&self, arguments: &mut Value) -> Result<()> {
        for (key, axis) in [
            ("x", 0),
            ("y", 1),
            ("from_x", 0),
            ("from_y", 1),
            ("to_x", 0),
            ("to_y", 1),
        ] {
            if let Some(value) = arguments.get_mut(key) {
                let point = value
                    .as_f64()
                    .filter(|n| n.is_finite() && *n >= 0.0 && *n < self.image[axis])
                    .context("desktop coordinate outside frame")?;
                *value = json!(point * self.screen[axis] / self.image[axis]);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::ws_client::NodeWsMessage;
    use nyxid_machine::config::Config;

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
            *runtime.desktop.sender.lock().await = Some(tx);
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
            let payload = serde_json::to_vec(&request).unwrap();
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
            serde_json::from_slice(frame.bytes).unwrap()
        }
    }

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
    async fn full_registry_preserves_pending_field_and_owner_control_on_retries() {
        let mut fixture = TestDesktopFixture::new(Arc::new(|tool, _| {
            assert_eq!(tool, "type_text");
            Ok(())
        }))
        .await;
        let field = {
            let mut redactor = fixture.runtime.redactor.lock().await;
            let mut index = 0;
            loop {
                let value = format!("{index:08}{}", "交".repeat(2600));
                if redactor.register(&value).is_err() {
                    break value;
                }
                index += 1;
            }
        };
        let typed =
            fixture.binary_input_frame(1, 1, "type_text", json!({"text":field}), &fixture.secret);
        fixture.runtime.binary(&typed).await;
        let epoch = *fixture.runtime.owner_control.borrow();
        for seq in 2..=3 {
            let enter = fixture.binary_input_frame(
                seq,
                1,
                "press_key",
                json!({"key":"ENTER"}),
                &fixture.secret,
            );
            fixture.runtime.binary(&enter).await;
            assert_eq!(
                fixture.recv_activity_json().await["reason"],
                "redactor_full"
            );
            let session = fixture.runtime.desktop.session.lock().await;
            assert_eq!(session.as_ref().unwrap().owner_text.as_str(), field);
        }
        for _ in 0..2 {
            let response = fixture.runtime.handle(
                TestDesktopFixture::signed_request("test-node", Operation::DesktopControl,
                    json!({"display":"secure", "session_id":fixture.session_id, "owner":false, "viewer_id":"owner-1", "revision":2}), &fixture.secret),
                &fixture.secret,
            ).await;
            assert_eq!(response["error"]["code"], 12407);
            assert_eq!(
                response["error"]["message"],
                DesktopInputFailure::RedactorFull.public_message()
            );
            let session = fixture.runtime.desktop.session.lock().await;
            let active = session.as_ref().unwrap();
            assert_eq!(active.controller.as_deref(), Some("owner-1"));
            assert_eq!(active.control_revision, 1);
            assert_eq!(active.last_input_sequence, 3);
            assert_eq!(active.owner_text.as_str(), field);
            assert_eq!(*fixture.runtime.owner_control.borrow(), epoch);
        }
        fixture.runtime.shutdown().await;
    }

    #[tokio::test]
    async fn owner_binary_input_refusals_emit_metadata_only_errors_without_leaking_text() {
        let fail_mode = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let fail_flag = fail_mode.clone();
        let mut fixture = TestDesktopFixture::new(Arc::new(move |_tool, _args| {
            match fail_flag.load(std::sync::atomic::Ordering::Acquire) {
                1 => bail!("simulated driver failure with secret-value-do-not-leak"),
                2 => Err(DesktopInputFailure::PasteNotAccepted.into()),
                _ => Ok(()),
            }
        }))
        .await;

        // 1. Single chunk over 8,192 bytes is refused without mutating owner_text.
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
                .owner_text
                .is_empty(),
            "oversized chunk must not pollute owner_text"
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
        let f3 =
            fixture.binary_input_frame(3, 1, "type_text", json!({"text": half}), &fixture.secret);
        let f4 =
            fixture.binary_input_frame(4, 1, "type_text", json!({"text": half}), &fixture.secret);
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

        // 4. Reset field with Enter, then trigger an OS driver refusal.
        let f6 =
            fixture.binary_input_frame(6, 1, "press_key", json!({"key": "ENTER"}), &fixture.secret);
        fixture.runtime.binary(&f6).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if fixture
                    .runtime
                    .desktop
                    .session
                    .lock()
                    .await
                    .as_ref()
                    .unwrap()
                    .owner_text
                    .is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("enter flushed owner_text");

        fail_mode.store(1, std::sync::atomic::Ordering::Release);
        let f7 = fixture.binary_input_frame(
            7,
            1,
            "type_text",
            json!({"text": "hello"}),
            &fixture.secret,
        );
        fixture.runtime.binary(&f7).await;
        let err4 = fixture.recv_activity_json().await;
        assert_eq!(err4["reason"], "input_refused");
        assert!(!err4.to_string().contains("secret-value-do-not-leak"));

        // 5. Clipboard paste timeout/rejection emits stable metadata-only paste_not_accepted.
        fail_mode.store(2, std::sync::atomic::Ordering::Release);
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
        assert_eq!(err5["reason"], "paste_not_accepted");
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
        let f2 = fixture.binary_input_frame(
            2,
            1,
            "type_text",
            json!({"text": "first"}),
            &fixture.secret,
        );
        let f1 = fixture.binary_input_frame(
            1,
            1,
            "type_text",
            json!({"text": "stale"}),
            &fixture.secret,
        );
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
        *child.desktop.sender.lock().await = Some(child_tx);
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
                .owner_text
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
                .owner_text
                .is_empty()
        );
        assert!(fixture.outbound.try_recv().is_err());

        fixture.runtime.shutdown().await;
    }
}
