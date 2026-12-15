use super::super::MachineError;
use super::owner_field::ControlPreflight;
use super::*;

impl Runtime {
    pub(in super::super) async fn desktop_control(&self, parameters: &Value) -> Result<Value> {
        let display = nyxid_machine::desktop::Display::from_parameters(parameters)
            .map_err(anyhow::Error::msg)?;
        let desktop = self.desktop_for(display);
        let control = self.control_for(display);
        let owner = parameters["owner"]
            .as_bool()
            .context("invalid controller")?;
        #[cfg(target_os = "macos")]
        if owner {
            let other = self.desktop_for(if display == nyxid_machine::desktop::Display::Secure {
                nyxid_machine::desktop::Display::Dev
            } else {
                nyxid_machine::desktop::Display::Secure
            });
            if other
                .session
                .lock()
                .await
                .as_ref()
                .is_some_and(|s| s.controller.is_some())
            {
                return Err(MachineError::OwnerInControl.into());
            }
        }
        let mut session_guard = desktop.session.lock().await;
        let session = session_guard.as_mut().context("desktop session closed")?;
        if parameters["session_id"] != session.id.to_string() {
            bail!("desktop session mismatch");
        }
        let revision = parameters["revision"]
            .as_u64()
            .context("controller revision missing")?;
        if revision <= session.control_revision {
            bail!("stale desktop controller");
        }
        if !owner && session.controller.as_deref() != parameters["viewer_id"].as_str() {
            bail!("desktop controller changed");
        }
        let viewer = if owner {
            Some(string(parameters, "viewer_id")?.to_owned())
        } else {
            None
        };
        match session.owner_field.control_preflight() {
            ControlPreflight::Ready => {}
            ControlPreflight::FinishField => {
                // Keep the old controller and epoch until confirmed text is protected.
                session
                    .owner_field
                    .finish(&mut *self.redactor.lock().await)?;
            }
            ControlPreflight::CancelInFlight => {
                session.owner_field.suspend();
                control.send_modify(|epoch| *epoch = ((*epoch >> 1) + 1) * 2 + 1);
                return Err(MachineError::DesktopDelivery(session.input_recovery(self)).into());
            }
            ControlPreflight::RefuseUncertain => {
                return Err(MachineError::DesktopDelivery(session.input_recovery(self)).into());
            }
        }
        control.send_modify(|epoch| *epoch = ((*epoch >> 1) + 1) * 2 + 1);
        if owner {
            session.owner_field.clear_pause();
        }
        session.controller = viewer;
        session.control_revision = revision;
        session.last_input_sequence = 0;
        session.budget.reset();
        session.frame_revision += 1;
        drop(session_guard);
        if owner {
            if (cfg!(target_os = "macos") || display == nyxid_machine::desktop::Display::Secure)
                && let Some(driver) = &self.driver
            {
                driver.stop().await;
            }
            self.jobs.preempt_identity(self.identity.uid).await;
        }
        if !owner {
            if (cfg!(target_os = "macos") || display == nyxid_machine::desktop::Display::Secure)
                && let Some(driver) = &self.owner_driver
            {
                driver.stop().await;
            }
            let session = desktop.session.lock().await;
            if session.as_ref().is_none_or(|active| {
                active.control_revision != revision || active.controller.is_some()
            }) {
                bail!("desktop controller changed during hand-back");
            }
            control.send_modify(|epoch| *epoch = ((*epoch >> 1) + 1) * 2);
        }
        Ok(json!({"controller":if owner{"owner"}else{"agent"}}))
    }

    pub(in super::super) async fn desktop_close(&self, parameters: &Value) -> Result<Value> {
        let display = nyxid_machine::desktop::Display::from_parameters(parameters)
            .map_err(anyhow::Error::msg)?;
        let desktop = self.desktop_for(display);
        let mut session = desktop.session.lock().await;
        if *self.control_for(display).borrow() & 1 != 0 {
            return Err(MachineError::OwnerInControl.into());
        }
        if let Some(active) = session.as_mut()
            && let Err(error) = active.owner_field.finish(&mut *self.redactor.lock().await)
        {
            self.control_for(display).send_modify(|epoch| *epoch |= 1);
            return Err(error.into());
        }
        *session = None;
        Ok(json!({"closed":true}))
    }

    pub(in super::super) async fn release_owner_control(&self) -> Result<()> {
        self.finish_owner_fields(true).await
    }

    pub(in super::super) async fn suspend_owner_fields(&self) {
        if self.finish_owner_fields(false).await.is_err() {
            tracing::error!("desktop disconnect retained owner exclusion after redaction failure");
        }
    }

    async fn finish_owner_fields(&self, release: bool) -> Result<()> {
        let mut result = Ok(());
        for (desktop, control) in [
            (&self.desktop, &self.owner_control),
            (&self.dev_desktop, &self.dev_owner_control),
        ] {
            let mut session = desktop.session.lock().await;
            let Some(active) = session.as_mut() else {
                if release {
                    control.send_modify(|epoch| *epoch = ((*epoch >> 1) + 1) * 2);
                }
                continue;
            };
            if active.controller.is_some() || !active.owner_field.can_expire() || release {
                // Cancel in-flight input while exclusion still holds.
                control.send_modify(|epoch| *epoch = ((*epoch >> 1) + 1) * 2 + 1);
                active.owner_field.suspend();
                if let Err(error) = active.owner_field.finish(&mut *self.redactor.lock().await) {
                    result = Err(error.into());
                    continue;
                }
                if release {
                    *session = None;
                    control.send_modify(|epoch| *epoch = ((*epoch >> 1) + 1) * 2);
                }
            }
        }
        result
    }
}
