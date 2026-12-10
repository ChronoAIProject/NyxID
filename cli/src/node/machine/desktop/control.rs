use super::super::MachineError;
use super::*;

impl Runtime {
    pub(in crate::node::machine) async fn desktop_control(
        &self,
        parameters: &Value,
    ) -> Result<Value> {
        let display = nyxid_machine::desktop::Display::from_parameters(&parameters)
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
            Some(string(&parameters, "viewer_id")?.to_owned())
        } else {
            None
        };
        // Flip admission and cancellation before any work that can wait.
        control.send_modify(|epoch| *epoch = ((*epoch >> 1) + 1) * 2 + 1);
        session.controller = viewer;
        session.control_revision = revision;
        session.last_input_sequence = 0;
        session.budget.reset();
        session.frame_revision += 1;
        let text = std::mem::take(&mut session.owner_text);
        drop(session_guard);
        if owner {
            if (cfg!(target_os = "macos") || display == nyxid_machine::desktop::Display::Secure)
                && let Some(driver) = &self.driver
            {
                driver.stop().await;
            }
            self.jobs.preempt_identity(self.identity.uid).await;
        }
        if !text.is_empty() {
            self.redactor
                .lock()
                .await
                .register(&text)
                .map_err(anyhow::Error::msg)?;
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

    pub(in crate::node::machine) async fn desktop_close(
        &self,
        parameters: &Value,
    ) -> Result<Value> {
        let display = nyxid_machine::desktop::Display::from_parameters(&parameters)
            .map_err(anyhow::Error::msg)?;
        let desktop = self.desktop_for(display);
        if *self.control_for(display).borrow() & 1 != 0 {
            return Err(MachineError::OwnerInControl.into());
        }
        *desktop.session.lock().await = None;
        Ok(json!({"closed":true}))
    }

    pub(in crate::node::machine) async fn release_owner_control(&self) {
        for (desktop, control) in [
            (&self.desktop, &self.owner_control),
            (&self.dev_desktop, &self.dev_owner_control),
        ] {
            let text = {
                let mut session = desktop.session.lock().await;
                session
                    .take()
                    .map(|mut active| std::mem::take(&mut active.owner_text))
            };
            // Advance to an even epoch so owner_in_control() becomes false and
            // any active owner input or drag observing this watch cancels.
            control.send_modify(|epoch| *epoch = ((*epoch >> 1) + 1) * 2);
            drop(text);
        }
    }
}
