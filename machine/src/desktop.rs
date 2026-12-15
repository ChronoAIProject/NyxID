//! Bounds shared by capture, relay and browser input admission.
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopDeliveryState {
    Confirmed,
    InFlight,
    Uncertain,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct DesktopInputRecoveryV1 {
    #[serde(deserialize_with = "deserialize_recovery_version")]
    version: u8,
    pub runtime_id: String,
    pub session_id: uuid::Uuid,
    pub delivery_state: DesktopDeliveryState,
}

impl DesktopInputRecoveryV1 {
    pub fn new(
        runtime_id: String,
        session_id: uuid::Uuid,
        delivery_state: DesktopDeliveryState,
    ) -> Self {
        Self {
            version: 1,
            runtime_id,
            session_id,
            delivery_state,
        }
    }
}

fn deserialize_recovery_version<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u8, D::Error> {
    use serde::Deserialize;

    match u8::deserialize(deserializer)? {
        1 => Ok(1),
        _ => Err(serde::de::Error::custom(
            "unsupported desktop recovery version",
        )),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DesktopControlWait {
    LeaseActive { retry_after_ms: u64 },
    None,
    Unavailable,
}

/// A viewer's request ID is distinct from the signed machine envelope ID.
pub fn takeover_id(value: &serde_json::Value) -> Option<&str> {
    let id = value.as_str().filter(|id| id.len() == 36)?;
    let parsed = uuid::Uuid::try_parse(id).ok()?;
    (parsed.get_version_num() == 4 && parsed.get_variant() == uuid::Variant::RFC4122).then_some(id)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Display {
    #[default]
    Secure,
    Dev,
}
impl Display {
    pub fn from_parameters(value: &serde_json::Value) -> Result<Self, &'static str> {
        match value
            .get("display")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("secure")
        {
            "secure" => Ok(Self::Secure),
            "dev" => Ok(Self::Dev),
            _ => Err("Unknown machine display"),
        }
    }
    pub fn key(self, node: &str) -> String {
        match self {
            Self::Secure => node.into(),
            Self::Dev => format!("{node}:dev"),
        }
    }
}

pub const MAX_WIDTH: u32 = 1920;
pub const MAX_HEIGHT: u32 = 1200;
pub const FRAME_INTERVAL: Duration = Duration::from_millis(33);
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
pub const BYTES_PER_SECOND: usize = 2 * 1024 * 1024;

pub struct FrameBudget {
    digest: Option<[u8; 32]>,
    window: Instant,
    available: usize,
}
impl Default for FrameBudget {
    fn default() -> Self {
        Self {
            digest: None,
            window: Instant::now(),
            available: BYTES_PER_SECOND,
        }
    }
}
impl FrameBudget {
    /// Hash decoded pixels, so encoder metadata cannot turn idle captures into traffic.
    pub fn changed(&self, pixels: &[u8]) -> bool {
        self.digest != Some(Sha256::digest(pixels).into())
    }
    pub fn admit(&mut self, pixels: &[u8], bytes: usize, now: Instant) -> bool {
        // Refill continuously instead of waiting for a whole second to roll
        // over. A busy scrolling page must not block the next owner input's
        // frame behind a depleted fixed window. The rate and maximum burst
        // remain bounded by BYTES_PER_SECOND.
        let elapsed = now.saturating_duration_since(self.window);
        let replenished = (elapsed.as_nanos() * BYTES_PER_SECOND as u128
            / Duration::from_secs(1).as_nanos())
        .min(BYTES_PER_SECOND as u128) as usize;
        self.available = self
            .available
            .saturating_add(replenished)
            .min(BYTES_PER_SECOND);
        self.window = now;
        if !self.changed(pixels) || bytes > crate::MAX_FRAME_BYTES || bytes > self.available {
            return false;
        }
        self.available -= bytes;
        self.digest = Some(Sha256::digest(pixels).into());
        true
    }
    pub fn reset(&mut self) {
        self.digest = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn input_recovery_round_trips_only_metadata() {
        use DesktopDeliveryState::*;
        let session_id = uuid::Uuid::nil();
        for (state, wire) in [
            (Confirmed, "confirmed"),
            (InFlight, "in_flight"),
            (Uncertain, "uncertain"),
        ] {
            let snapshot = DesktopInputRecoveryV1::new("runtime".into(), session_id, state);
            let expected = json!({
                "version": 1,
                "runtime_id": "runtime",
                "session_id": session_id,
                "delivery_state": wire,
            });
            assert_eq!(serde_json::to_value(&snapshot).unwrap(), expected);
            assert_eq!(
                serde_json::from_value::<DesktopInputRecoveryV1>(expected).unwrap(),
                snapshot,
            );
        }
    }

    #[test]
    fn input_recovery_rejects_unknown_or_incomplete_data() {
        let valid = json!({
            "version": 1,
            "runtime_id": "runtime",
            "session_id": uuid::Uuid::nil(),
            "delivery_state": "confirmed",
        });
        for (field, invalid) in [
            ("version", json!(2)),
            ("session_id", json!("invalid")),
            ("delivery_state", json!("unknown")),
        ] {
            let mut value = valid.clone();
            value[field] = invalid;
            assert!(serde_json::from_value::<DesktopInputRecoveryV1>(value).is_err());
        }
        for field in valid.as_object().unwrap().keys() {
            let mut value = valid.clone();
            value.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<DesktopInputRecoveryV1>(value).is_err());
        }
    }

    #[test]
    fn control_wait_round_trips_tagged_states() {
        use DesktopControlWait::*;
        for (wait, wire) in [
            (
                LeaseActive {
                    retry_after_ms: 541,
                },
                json!({"kind": "lease_active", "retry_after_ms": 541}),
            ),
            (None, json!({"kind": "none"})),
            (Unavailable, json!({"kind": "unavailable"})),
        ] {
            assert_eq!(serde_json::to_value(wait).unwrap(), wire);
            assert_eq!(
                serde_json::from_value::<DesktopControlWait>(wire).unwrap(),
                wait
            );
        }
    }

    #[test]
    fn idle_screens_have_zero_payload_and_bandwidth_is_bounded() {
        let mut budget = FrameBudget::default();
        let now = Instant::now();
        assert!(budget.admit(b"frame", 120_000, now));
        for _ in 0..1000 {
            assert!(!budget.admit(b"frame", 120_000, now));
        }
        assert!(!budget.admit(b"changed", BYTES_PER_SECOND, now));
        assert!(budget.admit(b"changed", BYTES_PER_SECOND, now + Duration::from_secs(1)));
        assert!(!budget.admit(b"more", 1, now + Duration::from_secs(1)));
        budget.reset();
        assert!(budget.changed(b"changed"));
    }

    #[test]
    fn a_busy_desktop_replenishes_the_next_frame_without_a_one_second_stall() {
        let mut budget = FrameBudget::default();
        let now = Instant::now();
        assert!(budget.admit(b"burst", BYTES_PER_SECOND, now));
        assert!(!budget.admit(b"input", 60_000, now));
        assert!(budget.admit(b"input", 60_000, now + FRAME_INTERVAL));
        assert!(!budget.admit(b"another", 60_000, now + FRAME_INTERVAL));
        assert!(budget.admit(b"another", 60_000, now + FRAME_INTERVAL * 2));
    }
}
