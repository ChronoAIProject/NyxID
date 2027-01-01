use serde::Deserialize;
use serde_json::Value;

use super::{
    Error,
    contract::{Basis, MINUTE, MeasuredQuantity, Number, Quantity, nullable, require, text, uuid},
};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Resource {
    #[serde(deserialize_with = "nullable")]
    pub(crate) runtime_id: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub(crate) runtime_generation: Option<Number>,
    #[serde(deserialize_with = "nullable")]
    pub(crate) home_id: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub(crate) home_generation: Option<String>,
}

impl Resource {
    fn validate(&self) -> Result<(), Error> {
        require(
            self.runtime_id.is_some() == self.runtime_generation.is_some()
                && self.home_id.is_some() == self.home_generation.is_some()
                && self.runtime_id.as_deref().is_none_or(text)
                && self.home_id.as_deref().is_none_or(text)
                && self.home_generation.as_deref().is_none_or(text),
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Lifecycle {
    Provisioning,
    Active,
    Pausing,
    Paused,
    Reviving,
    Rotating,
    Retiring,
    Failed,
    Retired,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Allocation {
    cpu_millis: Number,
    memory_mib: Number,
    disk_gib: Number,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Quality {
    Observed,
    Partial,
    Missing,
    Estimated,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Coverage {
    covered_binding_ms: Number,
    expected_binding_ms: Number,
    pub(crate) quality: Quality,
    #[serde(deserialize_with = "nullable")]
    missing_reason: Option<String>,
}

impl Coverage {
    fn validate(&self, duration: u64) -> Result<(), Error> {
        require(
            self.covered_binding_ms <= self.expected_binding_ms
                && self.expected_binding_ms.0 <= duration
                && self.missing_reason.as_deref().is_none_or(text)
                && match self.quality {
                    Quality::Observed => {
                        self.covered_binding_ms == self.expected_binding_ms
                            && self.missing_reason.is_none()
                    }
                    Quality::Partial => {
                        self.covered_binding_ms.0 > 0
                            && self.covered_binding_ms < self.expected_binding_ms
                    }
                    Quality::Missing => self.covered_binding_ms.0 == 0,
                    Quality::Estimated => true,
                },
        )
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CoverageSet {
    pub(crate) cpu: Coverage,
    pub(crate) memory: Coverage,
    pub(crate) disk: Coverage,
}

impl CoverageSet {
    pub(crate) fn dimensions(&self) -> [&Coverage; 3] {
        [&self.cpu, &self.memory, &self.disk]
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AuditTime {
    compute_uptime_ms: Number,
    retained_home_ms: Number,
    paused_ms: Option<Number>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AllocatedQuantities {
    sandbox_cpu_millis_seconds: Quantity,
    sandbox_memory_mib_seconds: Quantity,
    sandbox_disk_gib_seconds: Quantity,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MeasuredQuantities {
    #[serde(deserialize_with = "nullable")]
    sandbox_cpu_core_nanoseconds_v1: Option<MeasuredQuantity>,
    #[serde(deserialize_with = "nullable")]
    sandbox_memory_working_set_byte_milliseconds_v1: Option<MeasuredQuantity>,
    #[serde(deserialize_with = "nullable")]
    sandbox_disk_used_byte_milliseconds_v1: Option<MeasuredQuantity>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FactWire<Q> {
    fact_id: String,
    evidence_revision: Number,
    bucket_start_ms: Number,
    start_ms: Number,
    end_ms: Number,
    resource: Resource,
    #[serde(deserialize_with = "nullable")]
    allocation: Option<Allocation>,
    quantities: Q,
    audit_time: AuditTime,
    coverage: CoverageSet,
    lifecycle_state: Option<Lifecycle>,
}

#[derive(Clone, Copy)]
pub(super) struct MeasuredCoverage {
    pub(super) quality: Quality,
    pub(super) quantity: Option<MeasuredQuantity>,
    pub(super) expected_binding_ms: Number,
}

pub(crate) struct Fact {
    pub(crate) fact_id: String,
    pub(crate) evidence_revision: Number,
    pub(crate) start_ms: Number,
    pub(crate) end_ms: Number,
    pub(crate) resource: Resource,
    pub(super) uptime_ms: u64,
    pub(crate) allocated: Option<[u64; 3]>,
    pub(super) measured: Option<[MeasuredCoverage; 3]>,
}

impl Fact {
    pub(crate) fn id(&self) -> &str {
        &self.fact_id
    }
    pub(crate) fn end(&self) -> Number {
        self.end_ms
    }

    pub(crate) fn parse(raw: &Value, basis: Basis, version: u8) -> Result<Self, Error> {
        let shape = raw.as_object().ok_or(Error::Invalid)?;
        let audit = shape
            .get("audit_time")
            .and_then(Value::as_object)
            .ok_or(Error::Invalid)?;
        let v2 = version == 2;
        require(
            v2 == shape.contains_key("lifecycle_state") && v2 == audit.contains_key("paused_ms"),
        )?;
        match basis {
            Basis::Allocated => {
                let fact: FactWire<AllocatedQuantities> =
                    serde_json::from_value(raw.clone()).map_err(|_| Error::Invalid)?;
                let duration = fact.validate_common()?;
                let profile = fact.allocation.as_ref().ok_or(Error::Invalid)?;
                let uptime = fact.audit_time.compute_uptime_ms.0;
                let retained = fact.audit_time.retained_home_ms.0;
                let quantities = [
                    fact.quantities.sandbox_cpu_millis_seconds.0,
                    fact.quantities.sandbox_memory_mib_seconds.0,
                    fact.quantities.sandbox_disk_gib_seconds.0,
                ];
                let allocation = [
                    profile.cpu_millis.0,
                    profile.memory_mib.0,
                    profile.disk_gib.0,
                ];
                // A fact is one allocation slice. A stopped resource has zero
                // allocation throughout the slice, even if its profile is larger.
                require(
                    quantities
                        .iter()
                        .zip(allocation)
                        .all(|(actual, units)| units.checked_mul(duration / 1000) == Some(*actual)),
                )?;
                require(
                    (uptime == duration || (uptime == 0 && allocation[..2] == [0, 0]))
                        && (retained == duration || (retained == 0 && allocation[2] == 0)),
                )?;
                for (coverage, expected) in fact
                    .coverage
                    .dimensions()
                    .into_iter()
                    .zip([uptime, uptime, retained])
                {
                    require(
                        coverage.quality == Quality::Observed
                            && coverage.covered_binding_ms.0 == expected,
                    )?;
                }
                require(
                    (uptime == 0 || fact.resource.runtime_id.is_some())
                        && (quantities[2] == 0 || fact.resource.home_id.is_some()),
                )?;
                if v2 {
                    let state = fact.lifecycle_state.ok_or(Error::Invalid)?;
                    let paused = state == Lifecycle::Paused;
                    require(
                        fact.audit_time.paused_ms
                            == Some(Number(if paused { duration } else { 0 }))
                            && (uptime == 0
                                || !matches!(
                                    state,
                                    Lifecycle::Paused | Lifecycle::Failed | Lifecycle::Retired
                                ))
                            && (!paused
                                || (fact.resource.home_id.is_some()
                                    && profile.disk_gib.0 > 0
                                    && retained == duration)),
                    )?;
                }
                Ok(Self::from_wire(fact, Some(quantities), None))
            }
            Basis::Measured => {
                let fact: FactWire<MeasuredQuantities> =
                    serde_json::from_value(raw.clone()).map_err(|_| Error::Invalid)?;
                fact.validate_common()?;
                require(fact.allocation.is_none())?;
                let quantities = [
                    fact.quantities.sandbox_cpu_core_nanoseconds_v1,
                    fact.quantities
                        .sandbox_memory_working_set_byte_milliseconds_v1,
                    fact.quantities.sandbox_disk_used_byte_milliseconds_v1,
                ];
                require(fact.coverage.dimensions().iter().zip(quantities).all(
                    |(coverage, quantity)| {
                        (coverage.quality == Quality::Missing) == quantity.is_none()
                    },
                ))?;
                let measured = std::array::from_fn(|index| {
                    let coverage = fact.coverage.dimensions()[index];
                    MeasuredCoverage {
                        quality: coverage.quality,
                        quantity: quantities[index],
                        expected_binding_ms: coverage.expected_binding_ms,
                    }
                });
                Ok(Self::from_wire(fact, None, Some(measured)))
            }
        }
    }

    fn from_wire<Q>(
        fact: FactWire<Q>,
        allocated: Option<[u64; 3]>,
        measured: Option<[MeasuredCoverage; 3]>,
    ) -> Self {
        Self {
            fact_id: fact.fact_id,
            evidence_revision: fact.evidence_revision,
            start_ms: fact.start_ms,
            end_ms: fact.end_ms,
            resource: fact.resource,
            uptime_ms: fact.audit_time.compute_uptime_ms.0,
            allocated,
            measured,
        }
    }
}

impl<Q> FactWire<Q> {
    fn validate_common(&self) -> Result<u64, Error> {
        let duration = self
            .end_ms
            .0
            .checked_sub(self.start_ms.0)
            .ok_or(Error::Invalid)?;
        require(
            uuid(&self.fact_id)
                && self.evidence_revision.0 > 0
                && duration > 0
                && self.bucket_start_ms.0.is_multiple_of(MINUTE)
                && self.start_ms >= self.bucket_start_ms
                && self.end_ms.0 <= self.bucket_start_ms.0 + MINUTE
                && [
                    self.start_ms,
                    self.end_ms,
                    self.audit_time.compute_uptime_ms,
                    self.audit_time.retained_home_ms,
                ]
                .iter()
                .all(|n| n.0.is_multiple_of(1000))
                && self.audit_time.compute_uptime_ms.0 <= duration
                && self.audit_time.retained_home_ms.0 <= duration,
        )?;
        self.resource.validate()?;
        for coverage in self.coverage.dimensions() {
            coverage.validate(duration)?;
        }
        Ok(duration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stopped_compute_requires_zero_allocation_for_the_full_slice() {
        let coverage = |duration| {
            json!({
                "covered_binding_ms": duration,
                "expected_binding_ms": duration,
                "quality": "observed",
                "missing_reason": null
            })
        };
        let paused = json!({
            "fact_id": "00000000-0000-4000-8000-000000000001",
            "evidence_revision": "1",
            "bucket_start_ms": "0",
            "start_ms": "0",
            "end_ms": "30000",
            "lifecycle_state": "paused",
            "resource": {
                "runtime_id": null, "runtime_generation": null,
                "home_id": "synthetic-home", "home_generation": "generation-a"
            },
            "allocation": {"cpu_millis": "0", "memory_mib": "0", "disk_gib": "256"},
            "quantities": {
                "sandbox_cpu_millis_seconds": "0",
                "sandbox_memory_mib_seconds": "0",
                "sandbox_disk_gib_seconds": "7680"
            },
            "audit_time": {
                "compute_uptime_ms": "0", "retained_home_ms": "30000", "paused_ms": "30000"
            },
            "coverage": {"cpu": coverage("0"), "memory": coverage("0"), "disk": coverage("30000")}
        });
        for state in ["paused", "failed"] {
            let mut fact = paused.clone();
            fact["lifecycle_state"] = json!(state);
            if state == "failed" {
                fact["audit_time"]["paused_ms"] = json!("0");
            }
            let accepted = Fact::parse(&fact, Basis::Allocated, 2).unwrap();
            assert_eq!(accepted.allocated, Some([0, 0, 7680]));

            for (field, capacity) in [("cpu_millis", "1000"), ("memory_mib", "2048")] {
                let mut invalid = fact.clone();
                invalid["allocation"][field] = json!(capacity);
                assert!(matches!(
                    Fact::parse(&invalid, Basis::Allocated, 2),
                    Err(Error::Invalid)
                ));
            }
        }
    }
}
