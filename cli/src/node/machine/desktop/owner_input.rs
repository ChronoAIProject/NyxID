use super::*;

/// Maximum UTF-8 bytes accepted for a serialized owner-input `arguments` JSON object.
pub(in crate::node::machine) const OWNER_INPUT_ARGS_MAX_BYTES: usize = 16_384;
/// Maximum cumulative UTF-8 bytes accumulated in `owner_text` for one field
/// (matching `Redactor::register`'s `MAX_SECRET_BYTES`).
pub(in crate::node::machine) const OWNER_FIELD_TEXT_MAX_BYTES: usize =
    nyxid_machine::text::MAX_SECRET_BYTES;
/// Maximum raw UTF-8 bytes accepted in a single `type_text` frame.
pub(in crate::node::machine) const OWNER_TYPE_TEXT_CHUNK_MAX_BYTES: usize = 8_192;
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(in crate::node::machine) enum DesktopInputFailure {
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
    pub(in crate::node::machine) fn reason(self) -> &'static str {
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

    pub(in crate::node::machine) fn limit_bytes(self) -> Option<usize> {
        match self {
            Self::InputLimitExceeded => Some(OWNER_INPUT_ARGS_MAX_BYTES),
            Self::TextLimitExceeded => Some(OWNER_TYPE_TEXT_CHUNK_MAX_BYTES),
            Self::FieldLimitExceeded => Some(OWNER_FIELD_TEXT_MAX_BYTES),
            _ => None,
        }
    }

    pub(in crate::node::machine) fn public_message(self) -> &'static str {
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

impl Runtime {
    pub(in crate::node::machine) async fn desktop_input(
        &self,
        parameters: &Value,
    ) -> Result<Value> {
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
        let mut text = None;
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
            text = Some(std::mem::take(&mut active.owner_text));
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
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            self.redactor
                .lock()
                .await
                .register(&text)
                .map_err(|_| DesktopInputFailure::RedactorFull)?;
        }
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
}
