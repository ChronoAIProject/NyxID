use nyxid_machine::text::{RedactionReservation, Redactor};
use zeroize::{Zeroize, Zeroizing};

use super::{DesktopInputFailure, owner_input::OWNER_FIELD_TEXT_MAX_BYTES};

#[derive(Default)]
pub(in crate::node::machine) struct OwnerField {
    text: Zeroizing<String>,
    reservation: Option<RedactionReservation>,
    paused: bool,
    suspended: bool,
}

impl OwnerField {
    pub(super) fn admit(&self) -> Result<(), DesktopInputFailure> {
        if self.paused {
            return Err(DesktopInputFailure::RedactionPaused);
        }
        if self.suspended {
            return Err(DesktopInputFailure::ControllerChanged);
        }
        Ok(())
    }

    pub(in crate::node::machine) fn append(
        &mut self,
        registry: &mut Redactor,
        value: &str,
    ) -> Result<(), DesktopInputFailure> {
        self.admit()?;
        if value.len() > OWNER_FIELD_TEXT_MAX_BYTES - self.text.len() {
            return Err(DesktopInputFailure::FieldLimitExceeded);
        }
        if value.is_empty() {
            return Ok(());
        }
        if self.reservation.is_none() {
            match registry.reserve_field(OWNER_FIELD_TEXT_MAX_BYTES) {
                Ok(reservation) => self.reservation = Some(reservation),
                Err(_) => {
                    self.paused = true;
                    return Err(DesktopInputFailure::RedactionCapacity);
                }
            }
        }
        // Keep the attempted value even when native input is interrupted. Native
        // failure cannot prove that none of the value reached the field.
        self.text.push_str(value);
        Ok(())
    }

    pub(super) fn backspace(&mut self) {
        self.text.pop();
    }

    pub(super) fn finish(&mut self, registry: &mut Redactor) -> Result<(), DesktopInputFailure> {
        if self.reservation.is_none() && self.text.is_empty() {
            return Ok(());
        }
        if registry
            .finish_field(&mut self.reservation, &self.text)
            .is_err()
        {
            self.paused = true;
            tracing::error!("desktop field could not commit reserved redaction capacity");
            return Err(DesktopInputFailure::RedactionPaused);
        }
        self.text.zeroize();
        Ok(())
    }

    pub(super) fn clear_pause(&mut self) {
        self.paused = false;
        self.suspended = false;
    }

    pub(super) fn suspend(&mut self) {
        self.suspended = true;
    }

    pub(super) fn can_expire(&self) -> bool {
        self.reservation.is_none() && self.text.is_empty()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}
