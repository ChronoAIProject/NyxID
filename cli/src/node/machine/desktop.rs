//! Human capture and input are independent of cua agent sessions.
use super::{Runtime, native_desktop, string};
use anyhow::{Context, Result, bail};
#[cfg(test)]
use nyxid_machine::{Operation, Request};
use nyxid_machine::{
    binary::{Frame, Kind},
    desktop::*,
};
use serde_json::{Value, json};
#[cfg(any(target_os = "macos", test))]
use std::time::Duration;
use std::{sync::Arc, time::Instant};
use tokio::sync::Mutex;
use uuid::Uuid;

mod control;
mod input_queue;
mod native_input;
mod owner_field;
mod owner_input;

use owner_field::OwnerField;

use input_queue::QueuedInput;
#[cfg(target_os = "linux")]
pub(super) use native_input::NativeInputError;
pub(super) use owner_input::DesktopInputFailure;
#[cfg(any(target_os = "linux", test))]
pub(super) use owner_input::OWNER_TYPE_TEXT_CHUNK_MAX_BYTES;
#[cfg(test)]
use owner_input::{OWNER_FIELD_TEXT_MAX_BYTES, OWNER_INPUT_ARGS_MAX_BYTES};

#[cfg(test)]
pub(super) type TestInputHook = Arc<dyn Fn(&str, &Value) -> Result<()> + Send + Sync>;

pub struct Session {
    pub id: Uuid,
    pub refreshed: Instant,
    pub controller: Option<String>,
    pub control_revision: u64,
    pub last_input_sequence: u64,
    pub owner_field: OwnerField,
    pub frame_revision: u64,
    coordinates: Option<Coordinates>,
    pub budget: FrameBudget,
    sequence: u64,
    frame_sequence: u64,
    #[cfg(target_os = "macos")]
    last_hotkey_at: Option<Instant>,
}

impl Session {
    fn input_recovery(&self, runtime: &Runtime) -> DesktopInputRecoveryV1 {
        DesktopInputRecoveryV1::new(
            runtime.runtime_id.clone(),
            self.id,
            self.owner_field.delivery_state(),
        )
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
        owner_field: OwnerField::default(),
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
    pub sender: Mutex<Option<crate::node::ws_client::DesktopDelivery>>,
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
            sender.try_activity(frame);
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
        self.open_display_session(id, display, parameters["refresh_frame"] == true)
            .await
    }

    async fn open_display_session(
        &self,
        id: Uuid,
        display: Display,
        refresh_frame: bool,
    ) -> Result<Value> {
        let desktop = self.desktop_for(display);
        let mut session = desktop.session.lock().await;
        if session.as_ref().is_some_and(|s| {
            s.controller.is_none()
                && s.owner_field.can_expire()
                && s.refreshed.elapsed() > IDLE_TIMEOUT
        }) {
            *session = None;
        }
        let active = match session.as_mut() {
            Some(active) => {
                if active.id != id {
                    bail!("desktop session already open");
                }
                active.refreshed = Instant::now();
                if refresh_frame {
                    active.frame_revision += 1;
                    active.budget.reset();
                }
                active
            }
            None => session.insert(Session {
                id,
                refreshed: Instant::now(),
                controller: None,
                control_revision: 0,
                last_input_sequence: 0,
                owner_field: OwnerField::default(),
                frame_revision: 0,
                coordinates: None,
                budget: FrameBudget::default(),
                sequence: 0,
                frame_sequence: 0,
                #[cfg(target_os = "macos")]
                last_hotkey_at: None,
            }),
        };
        Ok(json!({
            "session_id": id, "streaming": true, "input_recovery": active.input_recovery(self),
        }))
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
                && active.owner_field.can_expire()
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
mod tests;
