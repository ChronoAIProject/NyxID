use nyxid_machine::{
    desktop::DesktopDeliveryState,
    text::{RedactionReservation, Redactor},
};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use super::{DesktopInputFailure, owner_input::OWNER_FIELD_TEXT_MAX_BYTES};

#[derive(Clone, Copy)]
enum FieldEdit {
    Append { prior_bytes: usize },
    Backspace,
}

#[derive(Default)]
enum NativeDelivery {
    #[default]
    Confirmed,
    InFlight {
        operation: Uuid,
        edit: FieldEdit,
    },
    Uncertain,
}

pub(super) enum DeliveryOutcome {
    Applied,
    NotStarted,
    Uncertain,
}

pub(super) enum ControlPreflight {
    Ready,
    FinishField,
    CancelInFlight,
    RefuseUncertain,
}

#[derive(Default)]
pub(in super::super) struct OwnerField {
    text: Zeroizing<String>,
    reservation: Option<RedactionReservation>,
    delivery: NativeDelivery,
    paused: bool,
    suspended: bool,
}

impl OwnerField {
    pub(super) fn delivery_state(&self) -> DesktopDeliveryState {
        match self.delivery {
            NativeDelivery::Confirmed => DesktopDeliveryState::Confirmed,
            NativeDelivery::InFlight { .. } => DesktopDeliveryState::InFlight,
            NativeDelivery::Uncertain => DesktopDeliveryState::Uncertain,
        }
    }

    pub(super) fn admit(&self) -> Result<(), DesktopInputFailure> {
        self.require_confirmed()?;
        if self.paused {
            return Err(DesktopInputFailure::RedactionPaused);
        }
        if self.suspended {
            return Err(DesktopInputFailure::ControllerChanged);
        }
        Ok(())
    }

    pub(super) fn begin_text(
        &mut self,
        registry: &mut Redactor,
        value: &str,
    ) -> Result<Option<Uuid>, DesktopInputFailure> {
        self.admit()?;
        if value.len() > OWNER_FIELD_TEXT_MAX_BYTES - self.text.len() {
            return Err(DesktopInputFailure::FieldLimitExceeded);
        }
        if value.is_empty() {
            return Ok(None);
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
        let prior_bytes = self.text.len();
        self.text.push_str(value);
        Ok(Some(self.begin_edit(FieldEdit::Append { prior_bytes })))
    }

    pub(super) fn begin_backspace(&mut self) -> Option<Uuid> {
        if self.text.is_empty() {
            return None;
        }
        Some(self.begin_edit(FieldEdit::Backspace))
    }

    fn begin_edit(&mut self, edit: FieldEdit) -> Uuid {
        let operation = Uuid::new_v4();
        self.delivery = NativeDelivery::InFlight { operation, edit };
        operation
    }

    pub(super) fn complete(
        &mut self,
        id: Uuid,
        outcome: DeliveryOutcome,
    ) -> Result<(), DesktopInputFailure> {
        let NativeDelivery::InFlight { operation, edit } = self.delivery else {
            return Err(DesktopInputFailure::DeliveryUncertain);
        };
        if operation != id {
            return Err(DesktopInputFailure::DeliveryUncertain);
        }
        match (outcome, edit) {
            (DeliveryOutcome::Uncertain, _) => {
                self.delivery = NativeDelivery::Uncertain;
                return Err(DesktopInputFailure::DeliveryUncertain);
            }
            (DeliveryOutcome::Applied, FieldEdit::Backspace) => {
                self.text.pop();
            }
            (DeliveryOutcome::NotStarted, FieldEdit::Append { prior_bytes }) => {
                // Replace the buffer so the rejected suffix is zeroized as well.
                self.text = Zeroizing::new(self.text[..prior_bytes].to_owned());
            }
            _ => {}
        }
        self.delivery = NativeDelivery::Confirmed;
        Ok(())
    }

    fn require_confirmed(&self) -> Result<(), DesktopInputFailure> {
        match self.delivery {
            NativeDelivery::Confirmed => Ok(()),
            NativeDelivery::InFlight { .. } | NativeDelivery::Uncertain => {
                Err(DesktopInputFailure::DeliveryUncertain)
            }
        }
    }

    pub(super) fn control_preflight(&self) -> ControlPreflight {
        match self.delivery {
            NativeDelivery::Confirmed if self.can_expire() => ControlPreflight::Ready,
            NativeDelivery::Confirmed => ControlPreflight::FinishField,
            NativeDelivery::InFlight { .. } => ControlPreflight::CancelInFlight,
            NativeDelivery::Uncertain => ControlPreflight::RefuseUncertain,
        }
    }

    pub(super) fn finish(&mut self, registry: &mut Redactor) -> Result<(), DesktopInputFailure> {
        // Exact-pattern redaction cannot cover every possible partially delivered field.
        self.require_confirmed()?;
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
        self.reservation.is_none()
            && self.text.is_empty()
            && matches!(self.delivery, NativeDelivery::Confirmed)
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    #[cfg(test)]
    pub(in super::super) fn append(
        &mut self,
        registry: &mut Redactor,
        value: &str,
    ) -> Result<(), DesktopInputFailure> {
        if let Some(id) = self.begin_text(registry, value)? {
            self.complete(id, DeliveryOutcome::Applied)?;
        }
        Ok(())
    }
}
