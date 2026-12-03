//! Pure resolution and transaction plans over authoritative caller-supplied
//! snapshots. A plan is not an executed MongoDB fence or a Lago sync proof.
#![cfg_attr(not(test), allow(dead_code))]

use super::policy::{self, PolicyError};
use crate::models::service_billing::BillingMetric;
use crate::models::service_billing::pricing_policy::*;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OverrideError {
    #[error(transparent)]
    Policy(#[from] PolicyError),
    #[error("invalid override target or scope")]
    InvalidTarget,
    #[error("overlapping or shadowing overrides: {0:?}")]
    Conflict(Vec<String>),
    #[error("expired override refuses this admission")]
    Expired,
    #[error("batch revision changed")]
    RevisionConflict,
    #[error("retired batch cannot be extended or superseded")]
    RetiredBatch,
    #[error("installed override charge capacity exhausted")]
    Capacity,
    #[error("batch member writes are refused; use the batch lifecycle")]
    BatchMemberWrite,
    #[error("invalid immutable metric code")]
    InvalidCode,
}

fn millis(t: DateTime<Utc>) -> DateTime<Utc> {
    bson::DateTime::from_chrono(t).to_chrono()
}
fn nonempty(s: &str) -> bool {
    !s.trim().is_empty() && !s.contains('\0')
}
fn segment(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
fn model_component_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 48
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}
fn digest_key(domain: &[u8], parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    hash.update(domain);
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            hash.update(b"\0");
        }
        hash.update(part.as_bytes());
    }
    hex::encode(hash.finalize())
}

impl OverrideTargetKey {
    pub fn target_family_key(&self) -> Result<String, OverrideError> {
        Ok(match self {
            Self::ModelTariff {
                model_id,
                lane,
                variant_key,
                component_key,
            } => {
                if *lane != PolicyLane::PlatformKey
                    || !segment(model_id)
                    || !nonempty(variant_key)
                    || component_key.as_ref().is_some_and(|s| !segment(s))
                {
                    return Err(OverrideError::InvalidTarget);
                }
                format!("model:{model_id}:pk:{variant_key}")
            }
            Self::LegacyServiceSlot {
                service_id,
                lane,
                slot_kind,
            } => {
                if *lane != PolicyLane::PlatformKey || !segment(service_id) {
                    return Err(OverrideError::InvalidTarget);
                }
                let slot = match slot_kind {
                    LegacySlotKind::Primary => "primary".into(),
                    LegacySlotKind::Component(metric) => format!("component:{}", metric.as_str()),
                    LegacySlotKind::Operation(key) if segment(key) => format!("operation:{key}"),
                    _ => return Err(OverrideError::InvalidTarget),
                };
                format!("service:{service_id}:pk:{slot}")
            }
            Self::CmaSandboxCard { .. } => "cma:sandbox_card".into(),
            Self::RemoteMachineProfile { profile_version } if segment(profile_version) => {
                format!("machine:{profile_version}")
            }
            _ => return Err(OverrideError::InvalidTarget),
        })
    }
    pub fn supports_target_all_components(&self) -> bool {
        matches!(self, Self::ModelTariff { .. } | Self::CmaSandboxCard { .. })
    }
    pub fn component_key(&self) -> Option<String> {
        match self {
            Self::ModelTariff { component_key, .. } => component_key.clone(),
            Self::CmaSandboxCard { metric } => metric.map(|m| {
                match m {
                    CmaSandboxMetric::CpuMillisSeconds => "cpu_millis_seconds",
                    CmaSandboxMetric::MemoryMibSeconds => "memory_mib_seconds",
                    CmaSandboxMetric::DiskGibSeconds => "disk_gib_seconds",
                }
                .into()
            }),
            Self::LegacyServiceSlot { slot_kind, .. } => Some(match slot_kind {
                LegacySlotKind::Primary => "primary".into(),
                LegacySlotKind::Component(m) => m.as_str().into(),
                LegacySlotKind::Operation(op) => op.clone(),
            }),
            Self::RemoteMachineProfile { .. } => Some("machine_running_seconds".into()),
        }
    }
    pub fn coverage_key(&self) -> Result<String, OverrideError> {
        Ok(format!(
            "{}:{}",
            self.target_family_key()?,
            self.component_key().unwrap_or_else(|| "*".into())
        ))
    }
}

#[derive(Clone, Debug)]
pub struct ResolutionContext<'a> {
    pub billing_owner_id: &'a str,
    pub actor_user_id: &'a str,
    pub is_org_channel_guest: bool,
    pub target: &'a OverrideTargetKey,
    pub offering_markup: Option<&'a OfferingMarkupRecord>,
    pub admission_utc: DateTime<Utc>,
    pub active_default_bps: u16,
}

fn scope_rank(record: &PricingOverrideRecord, ctx: &ResolutionContext<'_>) -> Option<u8> {
    if record.scope_owner_id.as_deref() != Some(ctx.billing_owner_id) {
        return None;
    }
    match record.scope_kind {
        OverrideScopeKind::UserWithinOrg
            if !ctx.is_org_channel_guest
                && ctx.actor_user_id != ctx.billing_owner_id
                && record.scope_actor_id.as_deref() == Some(ctx.actor_user_id) =>
        {
            Some(0)
        }
        OverrideScopeKind::PersonalUser if record.scope_actor_id.is_none() => Some(2),
        OverrideScopeKind::OrgPolicy if record.scope_actor_id.is_none() => Some(4),
        _ => None,
    }
}

pub fn resolve_component(
    candidates: &[PricingOverrideRecord],
    ctx: &ResolutionContext<'_>,
    governance: &OverrideGovernancePolicy,
) -> Result<ResolvedComponentPricing, OverrideError> {
    governance.validate(ctx.active_default_bps)?;
    let family = ctx.target.target_family_key()?;
    let component = ctx
        .target
        .component_key()
        .ok_or(OverrideError::InvalidTarget)?;
    let now = millis(ctx.admission_utc);
    let mut ranked = Vec::new();
    for record in candidates {
        if record.status != OverrideStatus::Active || record.target.target_family_key()? != family {
            continue;
        }
        if matches!(record.target, OverrideTargetKey::CmaSandboxCard { .. })
            && record.scope_kind != OverrideScopeKind::PersonalUser
        {
            continue;
        }
        if governance.override_vs_explicit_offering
            == OverrideVsExplicitOfferingPolicy::ExplicitOfferingBeatsBatchScopeWideOverride
            && ctx
                .offering_markup
                .is_some_and(|m| matches!(m.markup_source, OfferingMarkupSource::Explicit { .. }))
            && record.batch_id.is_some()
        {
            continue;
        }
        let Some(scope) = scope_rank(record, ctx) else {
            continue;
        };
        let specificity = match record.target.component_key() {
            Some(c) if c == component => 0,
            None if ctx.target.supports_target_all_components() => 1,
            _ => continue,
        };
        if millis(record.effective_from) > now {
            continue;
        }
        let expired = record.expires_at.is_some_and(|end| now >= millis(end));
        if expired && governance.expiry_behavior == OverrideExpiryBehavior::FallbackToParent {
            continue;
        }
        ranked.push((scope + specificity, record, expired));
    }
    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.revision.cmp(&a.1.revision))
            .then_with(|| b.1.override_revision_id.cmp(&a.1.override_revision_id))
    });
    if let Some((_, record, expired)) = ranked.first() {
        if *expired {
            return Err(OverrideError::Expired);
        }
        return Ok(ResolvedComponentPricing {
            published_offering_markup: None,
            directive: Some(record.directive.clone()),
            override_revision_id: Some(record.override_revision_id.clone()),
            revision: Some(record.revision),
            winning_scope: Some(record.scope_kind),
        });
    }
    Ok(ResolvedComponentPricing {
        published_offering_markup: ctx.offering_markup.cloned(),
        directive: None,
        override_revision_id: None,
        revision: None,
        winning_scope: None,
    })
}

fn validate_scope(record: &PricingOverrideRecord) -> Result<(), OverrideError> {
    let owner = record.scope_owner_id.as_deref();
    let actor = record.scope_actor_id.as_deref();
    let valid = match record.scope_kind {
        OverrideScopeKind::PlatformDefault => owner.is_none() && actor.is_none(),
        OverrideScopeKind::OrgPolicy | OverrideScopeKind::PersonalUser => {
            owner.is_some_and(nonempty) && actor.is_none()
        }
        OverrideScopeKind::UserWithinOrg => {
            owner.is_some_and(nonempty) && actor.is_some_and(nonempty) && owner != actor
        }
    };
    if !valid
        || (matches!(record.target, OverrideTargetKey::CmaSandboxCard { .. })
            && matches!(
                record.scope_kind,
                OverrideScopeKind::OrgPolicy | OverrideScopeKind::UserWithinOrg
            ))
    {
        return Err(OverrideError::InvalidTarget);
    }
    Ok(())
}

pub struct WritePolicyContext<'a> {
    pub governance: &'a OverrideGovernancePolicy,
    pub active_default_bps: u16,
    pub acknowledgements: &'a OverrideAcknowledgements,
    /// Exact arithmetic preview supplies these flags, never rounded prices.
    pub below_floor: bool,
    pub below_cost: bool,
}

pub fn validate_override_write(
    candidate: &PricingOverrideRecord,
    existing: &[PricingOverrideRecord],
    ctx: &WritePolicyContext<'_>,
    ack_shadow_override: bool,
) -> Result<(), OverrideError> {
    candidate.target.target_family_key()?;
    validate_scope(candidate)?;
    ctx.governance.validate(ctx.active_default_bps)?;
    if !nonempty(&candidate.override_revision_id)
        || candidate.revision == 0
        || !nonempty(&candidate.basis_id)
        || !nonempty(&candidate.audit_event_id)
        || candidate
            .expires_at
            .is_some_and(|end| millis(end) <= millis(candidate.effective_from))
        || (matches!(
            candidate.directive,
            PricingDirective::NegotiatedUnitRate { .. }
        ) && candidate.target.component_key().is_none())
    {
        return Err(OverrideError::InvalidTarget);
    }
    policy::validate_directive_governance(
        &candidate.directive,
        ctx.governance,
        ctx.below_floor,
        ctx.below_cost,
        ctx.acknowledgements,
    )?;
    match ctx.governance.expiry_requirement {
        ExpiryRequirement::OptionalWithExplicitNoExpiry
            if candidate.expires_at.is_none() && !ctx.acknowledgements.no_expiry =>
        {
            return Err(PolicyError::AcknowledgementRequired.into());
        }
        ExpiryRequirement::MandatoryBelowFloor { max_ttl_seconds } if ctx.below_floor => {
            let end = candidate
                .expires_at
                .ok_or(PolicyError::AcknowledgementRequired)?;
            let elapsed = millis(end)
                .signed_duration_since(millis(candidate.effective_from))
                .num_milliseconds();
            if i128::from(elapsed) > i128::from(max_ttl_seconds) * 1000 {
                return Err(PolicyError::InvalidGovernance.into());
            }
        }
        _ => {}
    }
    let family = candidate.target.target_family_key()?;
    let mut conflicts = Vec::new();
    for old in existing {
        if old.override_revision_id == candidate.override_revision_id
            || old.status == OverrideStatus::Retired
            || old.scope_owner_id != candidate.scope_owner_id
            || old.target.target_family_key()? != family
        {
            continue;
        }
        let overlap = old
            .expires_at
            .is_none_or(|end| millis(candidate.effective_from) < millis(end))
            && candidate
                .expires_at
                .is_none_or(|end| millis(old.effective_from) < millis(end));
        if !overlap {
            continue;
        }
        let same = old.scope_kind == candidate.scope_kind
            && old.scope_actor_id == candidate.scope_actor_id
            && old.target == candidate.target;
        let ancestor = matches!(
            (old.scope_kind, candidate.scope_kind),
            (
                OverrideScopeKind::OrgPolicy,
                OverrideScopeKind::UserWithinOrg
            ) | (
                OverrideScopeKind::UserWithinOrg,
                OverrideScopeKind::OrgPolicy
            )
        );
        let components_overlap = old.target.component_key().is_none()
            || candidate.target.component_key().is_none()
            || old.target.component_key() == candidate.target.component_key();
        let opposite = matches!(old.directive, PricingDirective::MarkupBps { .. })
            != matches!(candidate.directive, PricingDirective::MarkupBps { .. });
        if same || (ancestor && components_overlap && opposite && !ack_shadow_override) {
            conflicts.push(old.override_revision_id.clone());
        }
    }
    conflicts.sort();
    conflicts.dedup();
    if !conflicts.is_empty() {
        return Err(OverrideError::Conflict(conflicts));
    }
    Ok(())
}

pub const GLOBAL_CAP_FENCE_ID: &str = "global_cap_fence";
pub fn override_write_fence_id(owner: &str, family: &str) -> String {
    digest_key(b"nyxid:override-write-fence:v1\0", &[owner, family])
}
pub fn batch_fence_id(batch: &str) -> String {
    digest_key(b"nyxid:override-batch-fence:v1\0", &[batch])
}

pub fn evaluate_installed_charge_headroom(
    active: u64,
    retained: u64,
    newly_required: u64,
    cap: u64,
    warn_pct: u8,
) -> Result<InstalledChargeHeadroom, OverrideError> {
    if cap == 0 || warn_pct > 100 {
        return Err(OverrideError::Capacity);
    }
    let installed_after = active
        .checked_add(retained)
        .and_then(|n| n.checked_add(newly_required))
        .ok_or(OverrideError::Capacity)?;
    Ok(InstalledChargeHeadroom {
        active,
        retained,
        newly_required,
        installed_after,
        remaining: cap.saturating_sub(installed_after),
        warning: u128::from(installed_after) * 100 >= u128::from(cap) * u128::from(warn_pct),
        allowed: installed_after <= cap,
    })
}

#[derive(Clone, Debug)]
pub struct BatchOffering {
    /// Caller-allocated immutable identity and verified evidence for this member.
    pub override_revision_id: String,
    pub basis_id: String,
    pub target: OverrideTargetKey,
    pub lane: PolicyLane,
    pub policy_state: Option<CostBasisPolicyState>,
    pub explicit_markup: bool,
    pub required_charge_count: u64,
    pub existing_same_scope_override: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchPlan {
    /// Fully validated prospective rows; all dates are BSON-millisecond canonical.
    /// Retire plans materialize no new rows.
    pub members: Vec<PricingOverrideRecord>,
    pub expected_revision: u64,
    pub next_revision: u64,
    pub status: OverrideStatus,
    pub directive: PricingDirective,
    pub included: Vec<String>,
    pub skipped: Vec<String>,
    pub fences: Vec<String>,
    pub headroom: InstalledChargeHeadroom,
}

pub struct BatchPlanningContext<'a> {
    pub effective_from: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub ack_shadow_override: bool,
    /// Authoritative non-retired same-owner candidates from the fenced snapshot.
    pub existing_overrides: &'a [PricingOverrideRecord],
    pub offerings: &'a [BatchOffering],
    pub governance: &'a OverrideGovernancePolicy,
    pub active: u64,
    pub retained: u64,
    pub cap: u64,
    pub warn_pct: u8,
    pub skip_existing: bool,
    pub active_default_bps: u16,
    pub acknowledgements: &'a OverrideAcknowledgements,
}

fn batch_plan(
    batch: &OverrideBatchRecord,
    expected: u64,
    ctx: &BatchPlanningContext<'_>,
    operation: &str,
    directive: PricingDirective,
) -> Result<BatchPlan, OverrideError> {
    ctx.governance.validate(ctx.active_default_bps)?;
    let bps = match &directive {
        PricingDirective::MarkupBps { markup_bps, .. } => *markup_bps,
        _ => return Err(OverrideError::InvalidTarget),
    };
    policy::validate_directive_governance(
        &directive,
        ctx.governance,
        bps < ctx.governance.floor_bps(ctx.active_default_bps),
        false,
        ctx.acknowledgements,
    )?;
    if batch.batch_revision != expected {
        return Err(OverrideError::RevisionConflict);
    }
    if operation != "create" && batch.status == OverrideStatus::Retired {
        return Err(OverrideError::RetiredBatch);
    }
    if !nonempty(&batch.batch_id)
        || !nonempty(&batch.scope_owner_id)
        || batch.scope_kind == OverrideScopeKind::PlatformDefault
    {
        return Err(OverrideError::InvalidTarget);
    }
    if (batch.scope_kind == OverrideScopeKind::UserWithinOrg
        && batch
            .scope_actor_id
            .as_deref()
            .is_none_or(|actor| !nonempty(actor) || actor == batch.scope_owner_id))
        || (batch.scope_kind != OverrideScopeKind::UserWithinOrg && batch.scope_actor_id.is_some())
    {
        return Err(OverrideError::InvalidTarget);
    }
    if !matches!(directive, PricingDirective::MarkupBps { .. }) {
        return Err(OverrideError::InvalidTarget);
    }
    let next_revision = expected
        .checked_add(1)
        .ok_or(OverrideError::RevisionConflict)?;
    let mut members = Vec::new();
    let mut included = BTreeSet::new();
    let mut skipped = BTreeSet::new();
    let mut targets = BTreeSet::new();
    let mut newly_required = 0_u64;
    for offering in ctx.offerings {
        let key = offering
            .target
            .coverage_key()
            .unwrap_or_else(|_| "ineligible-target".into());
        let retired = operation == "retire";
        let covered = batch.covered_target_keys.contains(&key);
        if (operation == "extend" || operation == "supersede" || retired)
            && batch.detached_target_keys.contains(&key)
        {
            continue;
        }
        if (operation == "extend" && covered) || ((operation == "supersede" || retired) && !covered)
        {
            continue;
        }
        let eligible = offering.lane == PolicyLane::PlatformKey
            && offering
                .policy_state
                .is_some_and(policy::is_higher_of_state)
            && !(matches!(offering.target, OverrideTargetKey::CmaSandboxCard { .. })
                && batch.scope_kind != OverrideScopeKind::PersonalUser)
            && !(ctx.governance.override_vs_explicit_offering
                == OverrideVsExplicitOfferingPolicy::ExplicitOfferingBeatsBatchScopeWideOverride
                && offering.explicit_markup);
        if !retired && !eligible {
            skipped.insert(key);
            continue;
        }
        if !retired && offering.existing_same_scope_override && !covered {
            if ctx.skip_existing {
                skipped.insert(key);
                continue;
            }
            return Err(OverrideError::Conflict(vec![key]));
        }
        if included.insert(key) {
            targets.insert(override_write_fence_id(
                &batch.scope_owner_id,
                &offering.target.target_family_key()?,
            ));
            if !retired {
                let member = PricingOverrideRecord {
                    override_revision_id: offering.override_revision_id.clone(),
                    revision: next_revision,
                    target: offering.target.clone(),
                    scope_kind: batch.scope_kind,
                    scope_owner_id: Some(batch.scope_owner_id.clone()),
                    scope_actor_id: batch.scope_actor_id.clone(),
                    directive: directive.clone(),
                    status: OverrideStatus::Syncing,
                    basis_id: offering.basis_id.clone(),
                    batch_id: Some(batch.batch_id.clone()),
                    batch_revision: Some(next_revision),
                    audit_event_id: batch.audit_event_id.clone(),
                    effective_from: millis(ctx.effective_from),
                    expires_at: ctx.expires_at.map(millis),
                };
                // A batch creates immutable revisions. Never let the single-write
                // guard's self-update exemption hide an ID collision.
                if ctx
                    .existing_overrides
                    .iter()
                    .any(|old| old.override_revision_id == member.override_revision_id)
                    || members.iter().any(|old: &PricingOverrideRecord| {
                        old.override_revision_id == member.override_revision_id
                    })
                {
                    return Err(OverrideError::Conflict(vec![member.override_revision_id]));
                }
                let existing: Vec<_> = ctx
                    .existing_overrides
                    .iter()
                    .filter(|old| {
                        // Only the exact predecessor being superseded is removed.
                        // Other batches, unlisted rows, scopes and components remain
                        // visible to the same overlap/shadow guard as a direct write.
                        !(operation == "supersede"
                            && old.batch_id.as_deref() == Some(batch.batch_id.as_str())
                            && batch
                                .member_override_ids
                                .contains(&old.override_revision_id)
                            && old.scope_kind == batch.scope_kind
                            && old.scope_owner_id == member.scope_owner_id
                            && old.scope_actor_id == member.scope_actor_id
                            && old.target == member.target)
                    })
                    .cloned()
                    .collect();
                validate_override_write(
                    &member,
                    &existing,
                    &WritePolicyContext {
                        governance: ctx.governance,
                        active_default_bps: ctx.active_default_bps,
                        acknowledgements: ctx.acknowledgements,
                        below_floor: bps < ctx.governance.floor_bps(ctx.active_default_bps),
                        below_cost: false,
                    },
                    ctx.ack_shadow_override,
                )?;
                members.push(member);
                newly_required = newly_required
                    .checked_add(offering.required_charge_count)
                    .ok_or(OverrideError::Capacity)?;
            }
        }
    }
    let headroom = evaluate_installed_charge_headroom(
        ctx.active,
        ctx.retained,
        newly_required,
        ctx.cap,
        ctx.warn_pct,
    )?;
    if !headroom.allowed && operation != "retire" {
        return Err(OverrideError::Capacity);
    }
    let mut fences = Vec::new();
    if newly_required > 0 {
        fences.push(GLOBAL_CAP_FENCE_ID.into());
    }
    fences.push(batch_fence_id(&batch.batch_id));
    fences.extend(targets);
    Ok(BatchPlan {
        members,
        expected_revision: expected,
        next_revision,
        status: if operation == "retire" {
            OverrideStatus::Retired
        } else {
            OverrideStatus::Syncing
        },
        directive,
        included: included.into_iter().collect(),
        skipped: skipped.into_iter().collect(),
        fences,
        headroom,
    })
}

pub fn plan_apply_scope_create(
    batch: &OverrideBatchRecord,
    ctx: &BatchPlanningContext<'_>,
) -> Result<BatchPlan, OverrideError> {
    if batch.batch_revision != 0 || batch.status != OverrideStatus::Draft {
        return Err(OverrideError::RevisionConflict);
    }
    batch_plan(batch, 0, ctx, "create", batch.directive.clone())
}
pub fn plan_apply_scope_extend(
    batch: &OverrideBatchRecord,
    expected: u64,
    ctx: &BatchPlanningContext<'_>,
) -> Result<BatchPlan, OverrideError> {
    batch_plan(batch, expected, ctx, "extend", batch.directive.clone())
}
pub fn plan_apply_scope_supersede(
    batch: &OverrideBatchRecord,
    expected: u64,
    directive: PricingDirective,
    ctx: &BatchPlanningContext<'_>,
) -> Result<BatchPlan, OverrideError> {
    batch_plan(batch, expected, ctx, "supersede", directive)
}
pub fn plan_batch_retire(
    batch: &OverrideBatchRecord,
    expected: u64,
    ctx: &BatchPlanningContext<'_>,
) -> Result<BatchPlan, OverrideError> {
    batch_plan(batch, expected, ctx, "retire", batch.directive.clone())
}

/// Atomic activation is only planned after every current member has verified
/// code readback. The caller must commit under the batch fence and CAS revision.
pub fn plan_batch_activate(
    batch: &OverrideBatchRecord,
    expected: u64,
    synced_member_ids: &BTreeSet<String>,
) -> Result<(String, OverrideStatus), OverrideError> {
    if batch.batch_revision != expected {
        return Err(OverrideError::RevisionConflict);
    }
    if batch.status != OverrideStatus::Syncing {
        return Err(OverrideError::RevisionConflict);
    }
    if batch
        .member_override_ids
        .iter()
        .any(|id| !synced_member_ids.contains(id))
    {
        return Err(OverrideError::RevisionConflict);
    }
    Ok((batch_fence_id(&batch.batch_id), OverrideStatus::Active))
}

pub fn validate_batch_plan_current(
    batch: &OverrideBatchRecord,
    plan: &BatchPlan,
) -> Result<(), OverrideError> {
    if batch.batch_revision != plan.expected_revision {
        return Err(OverrideError::RevisionConflict);
    }
    if batch.status == OverrideStatus::Retired {
        return Err(OverrideError::RetiredBatch);
    }
    Ok(())
}

/// Every individual member update/retire/publish first takes this fence, then
/// refuses. Only the batch lifecycle can mutate members in the v6 slice. Thus
/// --extend cannot resurrect an individually retired member.
pub fn plan_individual_member_write(batch_id: &str) -> (String, Result<(), OverrideError>) {
    (
        batch_fence_id(batch_id),
        Err(OverrideError::BatchMemberWrite),
    )
}

pub fn batch_drift_disposition(
    mode: ApplyScopeCoverageMode,
    uncovered: bool,
) -> Result<(bool, bool), OverrideError> {
    Ok(match mode {
        ApplyScopeCoverageMode::SnapshotWithExplicitExtend => (false, false),
        ApplyScopeCoverageMode::VerifyUncoveredNonzero => (uncovered, false),
        ApplyScopeCoverageMode::BlockUncoveredPublish => (uncovered, uncovered),
        ApplyScopeCoverageMode::UnsupportedAutoInherit => {
            return Err(PolicyError::InvalidGovernance.into());
        }
    })
}

pub fn scoped_override_metric_code(
    target: &OverrideTargetKey,
    slug: &str,
    revision: u64,
    ov_tag: &str,
) -> Result<String, OverrideError> {
    if ov_tag.len() != 12
        || !ov_tag
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || revision == 0
    {
        return Err(OverrideError::InvalidCode);
    }
    target.target_family_key()?;
    let code = match target {
        OverrideTargetKey::ModelTariff {
            model_id,
            component_key: Some(component),
            ..
        } if segment(slug) && model_component_key(component) => {
            let model = uuid::Uuid::parse_str(model_id).map_err(|_| OverrideError::InvalidCode)?;
            format!(
                "platform_svc_{slug}_pk_mdl_{}_t{revision}_ov_{ov_tag}_{component}",
                model.simple()
            )
        }
        OverrideTargetKey::LegacyServiceSlot { slot_kind, .. } if segment(slug) => {
            let root = format!("platform_svc_{slug}_pk_t{revision}_ov_{ov_tag}");
            match slot_kind {
                LegacySlotKind::Primary => root,
                LegacySlotKind::Component(m) => format!("{root}_{}", m.as_str()),
                LegacySlotKind::Operation(op) => {
                    super::operation_metric_code(slug, &format!("pk_t{revision}_ov_{ov_tag}"), op)
                        .map_err(|_| OverrideError::InvalidCode)?
                }
            }
        }
        OverrideTargetKey::CmaSandboxCard {
            metric: Some(metric),
        } => {
            let metric = match metric {
                CmaSandboxMetric::CpuMillisSeconds => BillingMetric::SandboxCpuMillisSeconds,
                CmaSandboxMetric::MemoryMibSeconds => BillingMetric::SandboxMemoryMibSeconds,
                CmaSandboxMetric::DiskGibSeconds => BillingMetric::SandboxDiskGibSeconds,
            };
            format!("cma_{}_v{revision}_ov_{ov_tag}", metric.as_str())
        }
        OverrideTargetKey::RemoteMachineProfile { .. } => {
            format!("remote_machine_running_seconds_ov_{ov_tag}")
        }
        _ => return Err(OverrideError::InvalidCode),
    };
    if code.len() > 255 {
        return Err(OverrideError::InvalidCode);
    }
    Ok(code)
}
