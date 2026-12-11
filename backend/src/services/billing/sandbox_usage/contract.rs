use std::collections::BTreeSet;

use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use uuid::{Uuid, Variant};

use super::Error;

pub(crate) const MAX_BODY: usize = 512 * 1024;
pub(crate) const MINUTE: u64 = 60_000;

pub(super) fn parse_json(bytes: &[u8]) -> Result<serde_json::Value, Error> {
    if bytes.len() > MAX_BODY {
        return Err(Error::TooLarge);
    }
    crate::unique_json::from_slice(bytes).map_err(|_| Error::Invalid)
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn uuid(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| {
        id.get_version_num() == 4 && id.get_variant() == Variant::RFC4122 && id.to_string() == value
    })
}

pub(crate) fn text(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

pub(crate) fn require(valid: bool) -> Result<(), Error> {
    valid.then_some(()).ok_or(Error::Invalid)
}

macro_rules! decimal {
    ($name:ident, $integer:ty, $allowed:expr) => {
        #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
        pub(crate) struct $name(pub(crate) $integer);

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = String::deserialize(deserializer)?;
                value
                    .parse::<$integer>()
                    .ok()
                    .filter(|n| $allowed(*n) && n.to_string() == value)
                    .map(Self)
                    .ok_or_else(|| serde::de::Error::custom("invalid decimal counter"))
            }
        }
    };
}
decimal!(Number, u64, |n| i64::try_from(n).is_ok());
decimal!(Quantity, u64, |_| true);
decimal!(MeasuredQuantity, u128, |_| true);

impl Number {
    pub(crate) fn bson(self) -> i64 {
        self.0 as i64
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Basis {
    Allocated,
    Measured,
}

impl Basis {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Allocated => "allocated",
            Self::Measured => "measured",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OwnerKind {
    Unresolved,
    User,
    Organization,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Owner {
    pub(crate) issuer: String,
    pub(crate) subject: String,
    pub(crate) kind: OwnerKind,
}

impl Owner {
    pub(crate) fn valid(&self) -> bool {
        text(&self.issuer) && text(&self.subject)
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Interval {
    pub(crate) start_ms: Number,
    pub(crate) end_ms: Number,
}

pub(crate) fn nullable<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SourceKind {
    Lifecycle,
    MeasuredManifest,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Source {
    pub(crate) kind: SourceKind,
    pub(crate) id: String,
    pub(crate) revision: Number,
    pub(crate) part: Number,
}

impl Source {
    fn valid(&self, basis: Basis) -> bool {
        text(&self.id)
            && self.revision.0 > 0
            && matches!(
                (self.kind, basis),
                (SourceKind::Lifecycle, Basis::Allocated)
                    | (SourceKind::MeasuredManifest, Basis::Measured)
            )
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Opening {
    first_source: Source,
    pub(crate) capture_start_ms: Number,
    tracking_started_at_ms: Number,
    complete_lifecycle: bool,
    historical_missing_ranges: Vec<Interval>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    StreamOpen,
    Usage,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    pub(crate) schema_version: u8,
    pub(crate) basis: Basis,
    metric_definition_version: String,
    algorithm_version: String,
    pub(crate) producer_namespace: String,
    pub(crate) stream_id: String,
    pub(crate) event_id: String,
    pub(crate) sequence: Number,
    #[serde(deserialize_with = "nullable")]
    pub(crate) previous_event_digest: Option<String>,
    pub(crate) owner_ref: Owner,
    pub(crate) sandbox_id: String,
    pub(crate) source_epoch: String,
    pub(crate) source_refs: Vec<Source>,
    pub(crate) source_digest: String,
    observed_at_ms: Number,
    pub(crate) source_cutoff_ms: Number,
    pub(crate) produced_at_ms: Number,
    kind: Kind,
    pub(crate) opening: Option<Opening>,
    facts: Option<Vec<serde_json::Value>>,
}

pub(crate) struct ParsedEvent {
    pub(crate) event: Event,
    pub(crate) facts: Vec<super::facts::Fact>,
}

impl ParsedEvent {
    pub(super) fn is_correction(&self) -> bool {
        self.event.basis == Basis::Allocated
            && !self.facts.is_empty()
            && self.facts.iter().all(|fact| fact.evidence_revision.0 > 1)
    }
}

pub(crate) fn parse_event(bytes: &[u8]) -> Result<ParsedEvent, Error> {
    let shape = parse_json(bytes)?;
    let fields = shape.as_object().ok_or(Error::Invalid)?;
    let versions = match (
        fields.get("schema_version").and_then(|v| v.as_u64()),
        fields.get("basis").and_then(|v| v.as_str()),
    ) {
        (Some(1), Some("allocated")) => ("allocated-v1", "lifecycle-minute-split-v1"),
        (Some(2), Some("allocated")) => ("allocated-v1", "lifecycle-minute-split-v2"),
        (Some(1), Some("measured")) => ("measured-v1", "binding-integral-half-even-v1"),
        (Some(_), Some(_)) => return Err(Error::Unsupported),
        _ => return Err(Error::Invalid),
    };
    let event: Event = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
    if (
        event.metric_definition_version.as_str(),
        event.algorithm_version.as_str(),
    ) != versions
    {
        return Err(Error::Unsupported);
    }
    let first = event.sequence.0 == 1;
    require(
        uuid(&event.event_id)
            && uuid(&event.stream_id)
            && uuid(&event.source_epoch)
            && text(&event.producer_namespace)
            && text(&event.sandbox_id)
            && event.owner_ref.valid()
            && event.sequence.0 > 0
            && valid_digest(&event.source_digest)
            && !event.source_refs.is_empty()
            && event
                .source_refs
                .iter()
                .all(|reference| reference.valid(event.basis))
            && event.source_refs.iter().collect::<BTreeSet<_>>().len() == event.source_refs.len()
            && [
                event.observed_at_ms,
                event.source_cutoff_ms,
                event.produced_at_ms,
            ]
            .iter()
            .all(|n| n.0.is_multiple_of(1000))
            && event.observed_at_ms <= event.produced_at_ms
            && event.source_cutoff_ms <= event.produced_at_ms
            && first == (event.kind == Kind::StreamOpen)
            && first == event.previous_event_digest.is_none()
            && event
                .previous_event_digest
                .as_deref()
                .is_none_or(valid_digest),
    )?;
    let facts = if first {
        require(!fields.contains_key("facts"))?;
        let opening = event.opening.as_ref().ok_or(Error::Invalid)?;
        require(
            opening.first_source == event.source_refs[0]
                && opening.tracking_started_at_ms <= opening.capture_start_ms
                && opening.capture_start_ms <= event.source_cutoff_ms
                && [opening.tracking_started_at_ms, opening.capture_start_ms]
                    .iter()
                    .all(|n| n.0.is_multiple_of(1000))
                && (!opening.complete_lifecycle
                    || (event.basis == Basis::Allocated
                        && opening.tracking_started_at_ms == opening.capture_start_ms
                        && opening.historical_missing_ranges.is_empty())),
        )?;
        let mut next = opening.tracking_started_at_ms;
        for gap in &opening.historical_missing_ranges {
            require(
                gap.start_ms >= next
                    && gap.end_ms > gap.start_ms
                    && gap.end_ms <= opening.capture_start_ms
                    && [gap.start_ms, gap.end_ms]
                        .iter()
                        .all(|n| n.0.is_multiple_of(1000)),
            )?;
            next = gap.end_ms;
        }
        Vec::new()
    } else {
        require(!fields.contains_key("opening"))?;
        let mut facts = Vec::new();
        for raw in event.facts.as_ref().ok_or(Error::Invalid)? {
            let fact = super::facts::Fact::parse(raw, event.basis, event.schema_version)?;
            require(
                fact.end() <= event.source_cutoff_ms
                    && facts
                        .last()
                        .is_none_or(|p: &super::facts::Fact| p.id() < fact.id()),
            )?;
            facts.push(fact);
        }
        require(!facts.is_empty())?;
        facts
    };
    Ok(ParsedEvent { event, facts })
}
