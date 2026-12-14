use super::*;
use tokio::sync::watch;

#[derive(Debug, thiserror::Error)]
#[error("{failure}")]
pub(in super::super) struct NativeInputError {
    pub(in super::super) failure: DesktopInputFailure,
    pub(super) not_started: bool,
}

impl NativeInputError {
    pub(in super::super) fn not_started(failure: DesktopInputFailure) -> Self {
        Self {
            failure,
            not_started: true,
        }
    }

    fn uncertain(failure: DesktopInputFailure) -> Self {
        Self {
            failure,
            not_started: false,
        }
    }

    #[cfg(any(target_os = "linux", test))]
    fn from_dispatch(err: anyhow::Error, epoch_changed: bool) -> Self {
        if let Some(proven) = err.downcast_ref::<Self>() {
            return Self {
                failure: proven.failure,
                not_started: proven.not_started,
            };
        }
        let failure = if let Some(failure) = err.downcast_ref::<DesktopInputFailure>() {
            *failure
        } else if epoch_changed || err.to_string().contains("desktop controller changed") {
            DesktopInputFailure::ControllerChanged
        } else {
            DesktopInputFailure::InputRefused
        };
        Self::uncertain(failure)
    }
}

impl Runtime {
    pub(super) async fn send_owner_input(
        &self,
        display: Display,
        tool: &str,
        args: Value,
        control: watch::Receiver<u64>,
        epoch: u64,
        #[cfg(target_os = "macos")] hotkey_settle: Duration,
    ) -> Result<(), NativeInputError> {
        #[cfg(test)]
        {
            let hook = self
                .desktop_for(display)
                .test_input
                .lock()
                .expect("test input lock")
                .clone();
            if let Some(hook) = hook {
                let tool = tool.to_owned();
                let started = control.clone();
                let result = tokio::task::spawn_blocking(move || {
                    if *started.borrow() != epoch {
                        return Err(NativeInputError::not_started(
                            DesktopInputFailure::ControllerChanged,
                        )
                        .into());
                    }
                    hook(&tool, &args)
                })
                .await
                .map_err(|_| NativeInputError::uncertain(DesktopInputFailure::InputRefused))?;
                return result.map_err(|err| {
                    NativeInputError::from_dispatch(err, *control.borrow() != epoch)
                });
            }
        }
        #[cfg(target_os = "linux")]
        {
            let input = self.desktop_for(display).input.clone();
            let endpoint = self.display_endpoint(display);
            let tool = tool.to_owned();
            let current = control.clone();
            let result = tokio::task::spawn_blocking(move || -> Result<()> {
                let unavailable =
                    || NativeInputError::not_started(DesktopInputFailure::InputRefused);
                let mut input = input.lock().map_err(|_| unavailable())?;
                if *control.borrow() != epoch {
                    return Err(NativeInputError::not_started(
                        DesktopInputFailure::ControllerChanged,
                    )
                    .into());
                }
                if input.is_none() {
                    *input = Some(
                        native_desktop::Input::for_display(display, endpoint)
                            .map_err(|_| unavailable())?,
                    );
                }
                input
                    .as_mut()
                    .ok_or_else(unavailable)?
                    .send(&tool, &args, control, epoch)
            })
            .await
            .map_err(|_| NativeInputError::uncertain(DesktopInputFailure::InputRefused))?;
            result.map_err(|err| NativeInputError::from_dispatch(err, *current.borrow() != epoch))
        }
        #[cfg(target_os = "macos")]
        {
            let _ = display;
            let mut control = control;
            if !hotkey_settle.is_zero() {
                tokio::select! {
                    biased;
                    _ = control.changed() => return Err(NativeInputError::not_started(DesktopInputFailure::ControllerChanged)),
                    _ = tokio::time::sleep(hotkey_settle) => {}
                }
            }
            if *control.borrow() != epoch {
                return Err(NativeInputError::not_started(
                    DesktopInputFailure::ControllerChanged,
                ));
            }
            let driver = self
                .owner_driver
                .as_ref()
                .ok_or_else(|| NativeInputError::not_started(DesktopInputFailure::InputRefused))?;
            let mut args = args;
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
                _ = control.changed() => return Err(NativeInputError::uncertain(DesktopInputFailure::ControllerChanged)),
                result = driver.call(tool, args) => result
                    .map_err(|_| NativeInputError::uncertain(if *control.borrow() == epoch {
                        DesktopInputFailure::InputRefused
                    } else {
                        DesktopInputFailure::ControllerChanged
                    }))?,
            };
            if *control.borrow() != epoch {
                return Err(NativeInputError::uncertain(
                    DesktopInputFailure::ControllerChanged,
                ));
            }
            if result["isError"] == true {
                return Err(NativeInputError::uncertain(
                    DesktopInputFailure::InputRefused,
                ));
            }
            Ok(())
        }
    }
}
