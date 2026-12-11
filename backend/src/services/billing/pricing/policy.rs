//! Pure, unwired policy evaluation. Prices are rounded only after normalization,
//! comparison and the single 15% markup. No request, wallet or provider IO.
#![cfg_attr(not(test), allow(dead_code))]

use std::{cmp::Ordering, collections::BTreeMap};

use chrono::{DateTime, Datelike, NaiveDateTime, TimeZone, Timelike, Utc, Weekday};
use sha2::{Digest, Sha256};

use crate::models::service_billing::pricing_policy::*;

use super::super::amounts::{MAX_PRICE_PICO, PICO_PER_CREDIT, decimal_to_pico};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    #[error("invalid exact decimal")]
    InvalidDecimal,
    #[error("exact rational arithmetic overflow")]
    Overflow,
    #[error("invalid rational denominator")]
    InvalidDenominator,
    #[error("unit price exceeds the supported cap")]
    PriceOutOfRange,
    #[error("missing or non-positive cost evidence")]
    MissingEvidence,
    #[error("stale cost or FX evidence")]
    StaleEvidence,
    #[error("unsupported or mismatched source unit")]
    UnsupportedUnit,
    #[error("supplier and market evidence are not comparable")]
    Incomparable,
    #[error("invalid cost evidence source kind")]
    InvalidSourceKind,
    #[error("invalid evidence metadata")]
    InvalidEvidence,
    #[error("selected route is absent")]
    UnknownRoute,
    #[error("missing or overflowing bracket counters")]
    InvalidCounters,
    #[error("invalid bracket definition or route")]
    InvalidBracket,
    #[error("invalid schedule or calendar")]
    InvalidSchedule,
    #[error("schedule does not cover the supplied instant")]
    UncoveredSchedule,
    #[error("invalid or unapproved override governance")]
    InvalidGovernance,
    #[error("directive is ineligible for this pricing rule or lane")]
    IneligibleOverride,
    #[error("commercial exception acknowledgement is required")]
    AcknowledgementRequired,
    #[error("basis cannot be published")]
    PublicationBlocked,
    #[error("basis or markup carrier is inconsistent")]
    InvalidCarrier,
    #[error("basis serialization failed")]
    DigestEncoding,
}

/// Non-negative, GCD-reduced exact fraction; construction validates invariants.
/// It is a calculation type, never a BSON i128 or a floating-point price.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rational {
    num: i128,
    den: i128,
}

fn gcd(mut a: i128, mut b: i128) -> i128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

impl Rational {
    pub fn new(num: i128, den: i128) -> Result<Self, PolicyError> {
        if num < 0 || den <= 0 {
            return Err(PolicyError::InvalidDenominator);
        }
        let factor = gcd(num, den);
        Ok(Self {
            num: num / factor,
            den: den / factor,
        })
    }

    pub fn decimal(raw: &str) -> Result<Self, PolicyError> {
        let (whole, fraction) = raw.split_once('.').unwrap_or((raw, ""));
        if whole.is_empty()
            || !whole.bytes().all(|c| c.is_ascii_digit())
            || (raw.contains('.') && fraction.is_empty())
            || !fraction.bytes().all(|c| c.is_ascii_digit())
        {
            return Err(PolicyError::InvalidDecimal);
        }
        let fraction = fraction.trim_end_matches('0');
        let den = 10_i128
            .checked_pow(
                fraction
                    .len()
                    .try_into()
                    .map_err(|_| PolicyError::Overflow)?,
            )
            .ok_or(PolicyError::Overflow)?;
        let mut num = 0_i128;
        for c in whole.bytes().chain(fraction.bytes()) {
            num = num
                .checked_mul(10)
                .and_then(|n| n.checked_add(i128::from(c - b'0')))
                .ok_or(PolicyError::Overflow)?;
        }
        Self::new(num, den)
    }

    pub fn checked_mul(self, other: Self) -> Result<Self, PolicyError> {
        // Cross-cancel before multiplication, including native-unit denominators.
        let left = gcd(self.num, other.den);
        let right = gcd(other.num, self.den);
        Self::new(
            (self.num / left)
                .checked_mul(other.num / right)
                .ok_or(PolicyError::Overflow)?,
            (self.den / right)
                .checked_mul(other.den / left)
                .ok_or(PolicyError::Overflow)?,
        )
    }

    pub fn checked_add(self, other: Self) -> Result<Self, PolicyError> {
        let common = gcd(self.den, other.den);
        let num = self
            .num
            .checked_mul(other.den / common)
            .and_then(|a| {
                other
                    .num
                    .checked_mul(self.den / common)
                    .and_then(|b| a.checked_add(b))
            })
            .ok_or(PolicyError::Overflow)?;
        // Cancel the remaining common factor before building the denominator.
        let reduce = gcd(num, common);
        Self::new(
            num / reduce,
            (self.den / common)
                .checked_mul(other.den / reduce)
                .ok_or(PolicyError::Overflow)?,
        )
    }

    pub fn compare(self, other: Self) -> Ordering {
        // Continued-fraction comparison avoids overflowing a cross product.
        let (mut a, mut b, mut c, mut d) = (self.num, self.den, other.num, other.den);
        let mut reverse = false;
        loop {
            let order = (a / b).cmp(&(c / d));
            if order != Ordering::Equal {
                return if reverse { order.reverse() } else { order };
            }
            let (ra, rc) = (a % b, c % d);
            if ra == 0 || rc == 0 {
                let order = ra.cmp(&rc);
                return if reverse { order.reverse() } else { order };
            }
            (a, b, c, d) = (b, ra, d, rc);
            reverse = !reverse;
        }
    }

    /// One round-half-up conversion to 10^-12 credits. A tiny positive unit
    /// rate can round to zero; this creates no per-token or per-event minimum.
    pub fn round_pico(self) -> Result<i64, PolicyError> {
        let whole = self.num / self.den;
        if whole > i128::from(MAX_PRICE_PICO) / PICO_PER_CREDIT {
            return Err(PolicyError::PriceOutOfRange);
        }
        let mut pico = whole * PICO_PER_CREDIT;
        let (mut remainder, denominator) = ((self.num % self.den) as u128, self.den as u128);
        let mut fraction = 0_i128;
        for _ in 0..12 {
            // Each sum is < 2*i128::MAX and fits u128, even when r*10 would not.
            let (mut next, mut digit) = (0_u128, 0_i128);
            for _ in 0..10 {
                next += remainder;
                if next >= denominator {
                    next -= denominator;
                    digit += 1;
                }
            }
            fraction = fraction * 10 + digit;
            remainder = next;
        }
        pico += fraction + i128::from(remainder >= denominator - remainder);
        if pico > i128::from(MAX_PRICE_PICO) {
            return Err(PolicyError::PriceOutOfRange);
        }
        i64::try_from(pico).map_err(|_| PolicyError::PriceOutOfRange)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishDisposition {
    Allowed,
    AllowedWithWarning,
    RequiresAcknowledgement,
    Blocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveDisposition {
    Admit,
    AdmitFlagged,
    /// Coverage/verification only; preserves the existing lane's admission policy.
    SurfaceOnly,
    Block,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyEvaluation {
    pub state: CostBasisPolicyState,
    /// None is unknown/refused; Some(0) occurs only by explicit exemption or
    /// the documented final rounding of a verified positive rate.
    pub retail_unit_rate_pico: Option<i64>,
    pub selected_basis: Option<SelectedBasis>,
    pub publish: PublishDisposition,
    /// Applies to a previously published frozen price, not a newly derived rate.
    pub live: LiveDisposition,
    /// Inclusive last fresh BSON millisecond. Consumers truncate their current
    /// time to milliseconds and treat now > stale_after as stale. Exclusive
    /// validity ends are converted to end minus one millisecond.
    pub stale_after: Option<DateTime<Utc>>,
    /// Enabled routes whose costs the quote covers. Restriction mode includes
    /// every route with the selected route's complete comparability key.
    pub eligible_routes: Vec<String>,
}

fn refused(state: CostBasisPolicyState, basis: &PricingBasis) -> PolicyEvaluation {
    PolicyEvaluation {
        state,
        retail_unit_rate_pico: None,
        selected_basis: None,
        publish: PublishDisposition::Blocked,
        live: match state {
            CostBasisPolicyState::MissingEvidence
            | CostBasisPolicyState::UnsupportedUnit
            | CostBasisPolicyState::UnsupportedLagoAuthored
            | CostBasisPolicyState::BlockedProfileContract => LiveDisposition::SurfaceOnly,
            CostBasisPolicyState::StaleEvidence
                if basis.owner_decisions.stale_live == StaleLivePolicy::FlagAndAdmit =>
            {
                LiveDisposition::AdmitFlagged
            }
            _ => LiveDisposition::Block,
        },
        stale_after: None,
        eligible_routes: Vec::new(),
    }
}

fn positive(raw: &str) -> Result<Rational, PolicyError> {
    if raw.starts_with('-') {
        return Err(PolicyError::MissingEvidence);
    }
    let value = Rational::decimal(raw)?;
    if value.num == 0 {
        return Err(PolicyError::MissingEvidence);
    }
    Ok(value)
}

pub fn normalize_unit(source: &SourceUnit, target: CanonicalUnit) -> Result<Rational, PolicyError> {
    let denominator = match source {
        SourceUnit::Canonical { unit, quantity } if *unit == target && *quantity > 0 => {
            i128::from(*quantity)
        }
        SourceUnit::VcpuHour if target == CanonicalUnit::McpuSecond => 3_600_000,
        SourceUnit::GibHour { target: unit } if *unit == target => match target {
            CanonicalUnit::MibSecond => 3_686_400,
            CanonicalUnit::GibSecond => 3_600,
            _ => return Err(PolicyError::UnsupportedUnit),
        },
        SourceUnit::MachineHour if target == CanonicalUnit::MachineSecond => 3_600,
        _ => return Err(PolicyError::UnsupportedUnit),
    };
    Rational::new(1, denominator)
}

struct NormalizedEvidence {
    rate: Rational,
    stale_after: DateTime<Utc>,
}

fn ttl_end(observed: DateTime<Utc>, ttl_seconds: u64) -> Result<DateTime<Utc>, PolicyError> {
    let seconds = i64::try_from(ttl_seconds).map_err(|_| PolicyError::InvalidEvidence)?;
    let delta = chrono::TimeDelta::try_seconds(seconds).ok_or(PolicyError::InvalidEvidence)?;
    observed
        .checked_add_signed(delta)
        .ok_or(PolicyError::InvalidEvidence)
}

fn bson_millis(instant: DateTime<Utc>) -> Result<DateTime<Utc>, PolicyError> {
    DateTime::from_timestamp_millis(instant.timestamp_millis()).ok_or(PolicyError::InvalidEvidence)
}

fn normalize_evidence(
    input: &EvidenceInput,
    supplier: bool,
    basis: &PricingBasis,
    now: DateTime<Utc>,
) -> Result<Option<NormalizedEvidence>, PolicyError> {
    let EvidenceStatus::Verified { evidence } = &input.evidence else {
        if let EvidenceStatus::Unverified { reason } = &input.evidence
            && reason.trim().is_empty()
        {
            return Err(PolicyError::InvalidEvidence);
        }
        return Ok(None);
    };
    let expected_kind = if supplier {
        EvidenceSourceKind::SupplierInvoiceNormalized
    } else {
        EvidenceSourceKind::OfficialPublicMarketList
    };
    if evidence.source_kind != expected_kind {
        return Err(PolicyError::InvalidSourceKind);
    }
    let observed_at = bson_millis(evidence.observed_at)?;
    let verified_at = bson_millis(evidence.verified_at)?;
    if evidence.source_reference.trim().is_empty()
        || observed_at > now
        || verified_at > now
        || verified_at < observed_at
    {
        return Err(PolicyError::InvalidEvidence);
    }
    let ttl = if supplier {
        basis.freshness.supplier_ttl_seconds
    } else {
        basis.freshness.market_ttl_seconds
    };
    let mut stale_after = ttl_end(observed_at, ttl)?;
    if now > stale_after {
        return Err(PolicyError::StaleEvidence);
    }
    if let Some(end) = evidence.valid_until {
        let end = bson_millis(end)?;
        if end <= observed_at {
            return Err(PolicyError::InvalidEvidence);
        }
        if now >= end {
            return Err(PolicyError::StaleEvidence);
        }
        let last_fresh = end
            .checked_sub_signed(chrono::TimeDelta::milliseconds(1))
            .ok_or(PolicyError::InvalidEvidence)?;
        stale_after = stale_after.min(last_fresh);
    }
    let gross_rate = positive(&evidence.original_unit_rate)?;
    let net_rate = if supplier {
        evidence
            .settled_net_unit_rate
            .as_deref()
            .map(Rational::decimal)
            .transpose()?
    } else {
        None
    };
    if net_rate.is_some_and(|net| net.compare(gross_rate) == Ordering::Greater) {
        return Err(PolicyError::InvalidEvidence);
    }
    let mut rate = if supplier
        && basis.owner_decisions.supplier_credits == SupplierCreditBasis::NetAfterSettledCredits
    {
        net_rate
            .filter(|net| net.num > 0)
            .ok_or(PolicyError::MissingEvidence)?
    } else {
        gross_rate
    };
    if evidence.original_currency == "USD" {
        // USD is already normalized. Reject an FX factor rather than applying it twice.
        if evidence.fx.is_some() {
            return Err(PolicyError::InvalidEvidence);
        }
    } else {
        if evidence.original_currency.len() != 3
            || !evidence
                .original_currency
                .bytes()
                .all(|b| b.is_ascii_uppercase())
        {
            return Err(PolicyError::InvalidEvidence);
        }
        let fx = evidence.fx.as_ref().ok_or(PolicyError::MissingEvidence)?;
        let fx_observed_at = bson_millis(fx.observed_at)?;
        if fx.source.trim().is_empty() || fx_observed_at > now {
            return Err(PolicyError::InvalidEvidence);
        }
        let fx_end = ttl_end(fx_observed_at, basis.freshness.fx_ttl_seconds)?;
        if now > fx_end {
            return Err(PolicyError::StaleEvidence);
        }
        stale_after = stale_after.min(fx_end);
        rate = rate.checked_mul(positive(&fx.rate_to_usd)?)?;
    }
    rate = rate.checked_mul(normalize_unit(
        &evidence.source_unit,
        input.comparability.unit,
    )?)?;
    for (name, multiplier) in &evidence.multipliers {
        if name.trim().is_empty() {
            return Err(PolicyError::InvalidEvidence);
        }
        rate = rate.checked_mul(positive(multiplier)?)?;
    }
    Ok(Some(NormalizedEvidence { rate, stale_after }))
}

fn comparable_across_routes(a: &ComparabilityKey, b: &ComparabilityKey) -> bool {
    // Supplier and market match exactly WITHIN each route. The owner's maximum
    // route option explicitly spans provider products and regional costs.
    a.canonical_model_or_resource == b.canonical_model_or_resource
        && a.unit == b.unit
        && a.processing_tier == b.processing_tier
        && a.context_bracket == b.context_bracket
        && a.cache_retention == b.cache_retention
        && a.modality == b.modality
        && a.schedule_window == b.schedule_window
}

fn validate_key(key: &ComparabilityKey) -> Result<(), PolicyError> {
    if [
        &key.provider_product,
        &key.canonical_model_or_resource,
        &key.processing_tier,
        &key.context_bracket,
        &key.cache_retention,
        &key.modality,
        &key.region_scope,
        &key.schedule_window,
    ]
    .into_iter()
    .any(|s| s.trim().is_empty())
    {
        return Err(PolicyError::Incomparable);
    }
    Ok(())
}

pub fn evaluate(basis: &PricingBasis, now: DateTime<Utc>) -> Result<PolicyEvaluation, PolicyError> {
    let (mut result, base) = evaluate_base(basis, now)?;
    if let Some(chosen) = base {
        result.retail_unit_rate_pico = Some(
            chosen
                .checked_mul(markup_factor(MARKUP_BPS)?)?
                .round_pico()?,
        );
    }
    Ok(result)
}

// Both entry points consume this unrounded normalized base. The overlay never
// derives its price from PR 1's already marked-up retail_unit_rate_pico.
fn evaluate_base(
    basis: &PricingBasis,
    now: DateTime<Utc>,
) -> Result<(PolicyEvaluation, Option<Rational>), PolicyError> {
    // Match the timestamp precision retained by the digest and stored evidence.
    let now = bson_millis(now)?;
    let mut result = refused(CostBasisPolicyState::MissingEvidence, basis);
    let (routes, selected_route) = match &basis.rule {
        PricingRule::HigherOf {
            routes,
            selected_route,
        } => (routes, selected_route),
        PricingRule::ExplicitFixedRetail {
            credits_per_unit,
            reason,
        } => {
            if reason.trim().is_empty() {
                return Err(PolicyError::InvalidEvidence);
            }
            let rate = decimal_to_pico(credits_per_unit).ok_or(PolicyError::InvalidDecimal)?;
            if rate == 0 {
                return Err(PolicyError::MissingEvidence);
            }
            if rate > MAX_PRICE_PICO {
                return Err(PolicyError::PriceOutOfRange);
            }
            result.state = CostBasisPolicyState::ExplicitFixedRetail;
            result.retail_unit_rate_pico = Some(rate);
            result.selected_basis = Some(SelectedBasis::Explicit);
            result.publish = PublishDisposition::Allowed;
            result.live = LiveDisposition::Admit;
            return Ok((result, None));
        }
        PricingRule::ExplicitFreeOrExempt { reason } => {
            if reason.trim().is_empty() {
                return Err(PolicyError::InvalidEvidence);
            }
            result.state = CostBasisPolicyState::ExplicitFreeOrExempt;
            result.retail_unit_rate_pico = Some(0);
            result.selected_basis = Some(SelectedBasis::Explicit);
            result.publish = PublishDisposition::Allowed;
            result.live = LiveDisposition::Admit;
            return Ok((result, None));
        }
        PricingRule::Unsupported { state, reason } => {
            if reason.trim().is_empty() {
                return Err(PolicyError::InvalidEvidence);
            }
            let state = match state {
                UnsupportedPolicyState::UnsupportedUnit => CostBasisPolicyState::UnsupportedUnit,
                UnsupportedPolicyState::UnsupportedLagoAuthored => {
                    CostBasisPolicyState::UnsupportedLagoAuthored
                }
                UnsupportedPolicyState::BlockedProfileContract => {
                    CostBasisPolicyState::BlockedProfileContract
                }
            };
            return Ok((refused(state, basis), None));
        }
    };
    if routes.is_empty() {
        return Ok((result, None));
    }
    let selected = routes
        .get(selected_route)
        .ok_or(PolicyError::UnknownRoute)?;
    let selected_routes: Vec<_> = match basis.owner_decisions.route_basis {
        RouteBasisPolicy::MaximumEnabledRoutes => routes.iter().collect(),
        RouteBasisPolicy::RestrictToMatchingRoute => routes
            .iter()
            .filter(|(_, route)| route.supplier.comparability == selected.supplier.comparability)
            .collect(),
    };
    let (mut supplier_max, mut market_max): (Option<Rational>, Option<Rational>) = (None, None);
    let (mut supplier_unverified, mut market_unverified) = (false, false);
    let mut stale_after: Option<DateTime<Utc>> = None;
    for (route_id, route) in selected_routes {
        if route_id.trim().is_empty() {
            return Err(PolicyError::UnknownRoute);
        }
        if route.supplier.comparability.unit != route.market.comparability.unit
            || route.supplier.comparability.unit != selected.supplier.comparability.unit
        {
            return Ok((refused(CostBasisPolicyState::UnsupportedUnit, basis), None));
        }
        validate_key(&route.supplier.comparability)?;
        validate_key(&route.market.comparability)?;
        if route.supplier.comparability != route.market.comparability
            || !comparable_across_routes(
                &selected.supplier.comparability,
                &route.supplier.comparability,
            )
        {
            return Err(PolicyError::Incomparable);
        }
        for (input, is_supplier) in [(&route.supplier, true), (&route.market, false)] {
            let normalized = match normalize_evidence(input, is_supplier, basis, now) {
                Ok(evidence) => evidence,
                Err(error) => {
                    let state = match error {
                        PolicyError::MissingEvidence => CostBasisPolicyState::MissingEvidence,
                        PolicyError::StaleEvidence => CostBasisPolicyState::StaleEvidence,
                        PolicyError::UnsupportedUnit => CostBasisPolicyState::UnsupportedUnit,
                        other => return Err(other),
                    };
                    return Ok((refused(state, basis), None));
                }
            };
            let (maximum, unverified) = if is_supplier {
                (&mut supplier_max, &mut supplier_unverified)
            } else {
                (&mut market_max, &mut market_unverified)
            };
            if let Some(evidence) = normalized {
                if maximum.is_none_or(|old| evidence.rate.compare(old) == Ordering::Greater) {
                    *maximum = Some(evidence.rate);
                }
                stale_after = Some(
                    stale_after.map_or(evidence.stale_after, |old| old.min(evidence.stale_after)),
                );
            } else {
                *unverified = true;
            }
        }
        result.eligible_routes.push(route_id.clone());
    }
    // If both sides are incomplete across routes, no verified comparable basis
    // exists for the entire enabled set. Never fill its gaps with zero.
    if (supplier_unverified && market_unverified)
        || (supplier_max.is_none() && market_max.is_none())
    {
        return Ok((refused(CostBasisPolicyState::MissingEvidence, basis), None));
    }
    let (chosen, selected_basis) = match (supplier_max, market_max) {
        (Some(supplier), Some(market)) => match supplier.compare(market) {
            Ordering::Greater => (supplier, SelectedBasis::Supplier),
            Ordering::Less => (market, SelectedBasis::Market),
            Ordering::Equal => (supplier, SelectedBasis::Equal),
        },
        (Some(supplier), None) => (supplier, SelectedBasis::Supplier),
        (None, Some(market)) => (market, SelectedBasis::Market),
        (None, None) => return Ok((refused(CostBasisPolicyState::MissingEvidence, basis), None)),
    };
    result.state = if supplier_unverified {
        CostBasisPolicyState::MarketOnlySupplierUnverified
    } else if market_unverified {
        CostBasisPolicyState::SupplierOnlyMarketUnverified
    } else {
        match selected_basis {
            SelectedBasis::Supplier => CostBasisPolicyState::VerifiedHigherSupplier,
            SelectedBasis::Market => CostBasisPolicyState::VerifiedHigherMarket,
            _ => CostBasisPolicyState::VerifiedEqual,
        }
    };
    result.selected_basis = Some(selected_basis);
    result.stale_after = stale_after;
    if supplier_unverified || market_unverified {
        let acknowledged = (!supplier_unverified || basis.acknowledgements.supplier)
            && (!market_unverified || basis.acknowledgements.market);
        result.publish = match basis.owner_decisions.unverified_publish {
            UnverifiedPublishPolicy::Block => PublishDisposition::Blocked,
            UnverifiedPublishPolicy::AllowWithAcknowledgement if acknowledged => {
                PublishDisposition::AllowedWithWarning
            }
            UnverifiedPublishPolicy::AllowWithAcknowledgement => {
                PublishDisposition::RequiresAcknowledgement
            }
        };
        result.live = LiveDisposition::AdmitFlagged;
    } else {
        result.publish = PublishDisposition::Allowed;
        result.live = LiveDisposition::Admit;
    }
    Ok((result, Some(chosen)))
}

/// Evaluate a quoted basis and construct its metadata. The
/// higher-of markup and its persisted reference share the same policy constant.
pub fn basis_digest_ref(
    basis: &PricingBasis,
    now: DateTime<Utc>,
    basis_id: String,
    verified_at: DateTime<Utc>,
    components_digest: String,
) -> Result<BasisDigestRef, PolicyError> {
    let evaluation = evaluate(basis, now)?;
    let selected_basis = evaluation
        .selected_basis
        .ok_or(PolicyError::InvalidEvidence)?;
    let markup_bps = match &basis.rule {
        PricingRule::HigherOf { .. } => MARKUP_BPS,
        PricingRule::ExplicitFixedRetail { .. } | PricingRule::ExplicitFreeOrExempt { .. } => 0,
        PricingRule::Unsupported { .. } => return Err(PolicyError::InvalidEvidence),
    };
    Ok(BasisDigestRef {
        basis_id,
        basis_sha256: basis_sha256(basis)?,
        policy_state: evaluation.state,
        selected_basis,
        markup_bps,
        verified_at: bson_millis(verified_at)?,
        stale_after: evaluation.stale_after,
        components_digest,
    })
}

/// Versioned deterministic BSON encoding: struct field order is fixed, maps and
/// sets are sorted, and timestamps use BSON milliseconds on both sides of a
/// round trip. The full authored evidence and mandatory owner choices are bound.
pub fn basis_sha256(basis: &PricingBasis) -> Result<String, PolicyError> {
    let encoded = bson::to_vec(basis).map_err(|_| PolicyError::DigestEncoding)?;
    let mut digest = Sha256::new();
    digest.update(b"nyxid:pricing-basis:v1\0");
    digest.update(encoded);
    Ok(hex::encode(digest.finalize()))
}

pub fn bracket_matches(
    bracket: &ContextBracketDef,
    route: &str,
    counters: &BTreeMap<TokenCounter, u64>,
) -> Result<bool, PolicyError> {
    if bracket.bracket_id.trim().is_empty()
        || bracket.provider_route_scope != route
        || route.trim().is_empty()
        || bracket.counter_expr.is_empty()
    {
        return Err(PolicyError::InvalidBracket);
    }
    let tokens = bracket
        .counter_expr
        .iter()
        .try_fold(0_u64, |sum, counter| {
            sum.checked_add(*counters.get(counter).ok_or(PolicyError::InvalidCounters)?)
                .ok_or(PolicyError::InvalidCounters)
        })?;
    Ok(match bracket.operator {
        BracketOperator::Gt => tokens > bracket.threshold_tokens,
        BracketOperator::Gte => tokens >= bracket.threshold_tokens,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeepSeekWindow {
    Peak,
    OffPeak,
}

pub fn deepseek_window(
    calendar: &DeepSeekCalendar,
    now: DateTime<Utc>,
) -> Result<DeepSeekWindow, PolicyError> {
    if calendar.timezone != "UTC"
        || calendar.holiday_calendar_id.trim().is_empty()
        || calendar.valid_from >= calendar.valid_through
        || calendar.weekday_peak_windows.is_empty()
    {
        return Err(PolicyError::InvalidSchedule);
    }
    if now < calendar.valid_from || now >= calendar.valid_through {
        return Err(PolicyError::UncoveredSchedule);
    }
    let mut previous_end = 0;
    for window in &calendar.weekday_peak_windows {
        if window.start_minute >= window.end_minute_exclusive
            || window.end_minute_exclusive > 1440
            || window.start_minute < previous_end
        {
            return Err(PolicyError::InvalidSchedule);
        }
        previous_end = window.end_minute_exclusive;
    }
    if matches!(now.weekday(), Weekday::Sat | Weekday::Sun)
        || calendar.public_holidays.contains(&now.date_naive())
    {
        return Ok(DeepSeekWindow::OffPeak);
    }
    let minute = (now.hour() * 60 + now.minute()) as u16;
    Ok(
        if calendar
            .weekday_peak_windows
            .iter()
            .any(|w| minute >= w.start_minute && minute < w.end_minute_exclusive)
        {
            DeepSeekWindow::Peak
        } else {
            DeepSeekWindow::OffPeak
        },
    )
}

/// The caller supplies a verified local cutover and IANA timezone; ambiguous or
/// nonexistent civil instants refuse instead of choosing an offset silently.
pub fn utc_cutover(local: NaiveDateTime, timezone: &str) -> Result<DateTime<Utc>, PolicyError> {
    let tz: chrono_tz::Tz = timezone.parse().map_err(|_| PolicyError::InvalidSchedule)?;
    tz.from_local_datetime(&local)
        .single()
        .map(|t| t.with_timezone(&Utc))
        .ok_or(PolicyError::InvalidSchedule)
}

pub fn effective_window(
    windows: &[EffectiveWindow],
    now: DateTime<Utc>,
) -> Result<&str, PolicyError> {
    let mut previous_end = None;
    let mut selected = None;
    for window in windows {
        if window.selector.trim().is_empty()
            || window.start_at >= window.end_at_exclusive
            || previous_end.is_some_and(|end| window.start_at < end)
        {
            return Err(PolicyError::InvalidSchedule);
        }
        previous_end = Some(window.end_at_exclusive);
        if now >= window.start_at && now < window.end_at_exclusive {
            selected = Some(window.selector.as_str());
        }
    }
    selected.ok_or(PolicyError::UncoveredSchedule)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveredTierRelation {
    Matched,
    VerifiedDowngrade,
    Upgrade,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TierSettlement {
    AdmittedRate,
    CoFrozenLowerRate(i64),
    PendingReview,
}

pub fn delivered_tier_settlement(
    policy: DeliveredTierPolicy,
    relation: DeliveredTierRelation,
    admitted_rate_pico: i64,
    co_frozen_lower_rate_pico: Option<i64>,
) -> TierSettlement {
    if !(0..=MAX_PRICE_PICO).contains(&admitted_rate_pico) {
        return TierSettlement::PendingReview;
    }
    match (policy, relation) {
        (_, DeliveredTierRelation::Matched) => TierSettlement::AdmittedRate,
        (
            DeliveredTierPolicy::SettleVerifiedDowngrade,
            DeliveredTierRelation::VerifiedDowngrade,
        ) => match co_frozen_lower_rate_pico {
            Some(rate) if (0..=admitted_rate_pico).contains(&rate) => {
                TierSettlement::CoFrozenLowerRate(rate)
            }
            _ => TierSettlement::PendingReview,
        },
        _ => TierSettlement::PendingReview,
    }
}

fn markup_factor(bps: u16) -> Result<Rational, PolicyError> {
    Rational::new(10_000 + i128::from(bps), 10_000)
}

pub(crate) trait GovernanceValidation {
    fn validate(&self, active_default_bps: u16) -> Result<(), PolicyError>;
    fn validate_live(&self, active_default_bps: u16) -> Result<(), PolicyError>;
    fn floor_bps(&self, active_default_bps: u16) -> u16;
}

impl GovernanceValidation for OverrideGovernancePolicy {
    /// Pure structural validation, including preview-only approval modes.
    fn validate(&self, active_default_bps: u16) -> Result<(), PolicyError> {
        let within = |bps| (self.min_markup_bps..=self.max_markup_bps).contains(&bps);
        if self.min_markup_bps > self.max_markup_bps
            || !within(active_default_bps)
            || matches!(self.policy_floor_mode, PolicyFloorMode::FixedBaseline { markup_bps } if !within(markup_bps))
            || matches!(
                self.expiry_requirement,
                ExpiryRequirement::MandatoryBelowFloor { max_ttl_seconds: 0 }
            )
            || self.apply_scope_coverage_mode == ApplyScopeCoverageMode::UnsupportedAutoInherit
        {
            return Err(PolicyError::InvalidGovernance);
        }
        Ok(())
    }

    /// A reference is not verified approval. Live configuration must refuse
    /// either presence-only variant until an approval protocol is reviewed.
    fn validate_live(&self, active_default_bps: u16) -> Result<(), PolicyError> {
        self.validate(active_default_bps)?;
        if self.default_markup_governance == DefaultMarkupGovernance::RequiresApprovalReference
            || self.below_floor_governance == BelowFloorGovernance::RequiresApprovalReference
        {
            return Err(PolicyError::InvalidGovernance);
        }
        Ok(())
    }

    fn floor_bps(&self, active_default_bps: u16) -> u16 {
        match self.policy_floor_mode {
            PolicyFloorMode::TracksPlatformDefault => active_default_bps,
            PolicyFloorMode::FixedBaseline { markup_bps } => markup_bps,
        }
    }
}

pub fn validate_default_markup_change(
    governance: &OverrideGovernancePolicy,
    new_bps: u16,
    reason: &str,
    approval_ref: Option<&str>,
) -> Result<(), PolicyError> {
    governance.validate(new_bps)?;
    if reason.trim().is_empty() {
        return Err(PolicyError::InvalidEvidence);
    }
    if governance.default_markup_governance == DefaultMarkupGovernance::RequiresApprovalReference
        && approval_ref.is_none_or(|r| r.trim().is_empty())
    {
        return Err(PolicyError::AcknowledgementRequired);
    }
    Ok(())
}

pub fn validate_directive_governance(
    directive: &PricingDirective,
    governance: &OverrideGovernancePolicy,
    below_floor: bool,
    below_cost: bool,
    acknowledgements: &OverrideAcknowledgements,
) -> Result<(), PolicyError> {
    let (reason, approval_ref) = match directive {
        PricingDirective::MarkupBps {
            markup_bps,
            reason,
            approval_ref,
        } => {
            if !(governance.min_markup_bps..=governance.max_markup_bps).contains(markup_bps) {
                return Err(PolicyError::InvalidGovernance);
            }
            (reason, approval_ref)
        }
        PricingDirective::NegotiatedUnitRate {
            credits_per_unit,
            reason,
            approval_ref,
        } => {
            let pico = decimal_to_pico(credits_per_unit).ok_or(PolicyError::InvalidDecimal)?;
            if !(1..=MAX_PRICE_PICO).contains(&pico) {
                return Err(PolicyError::PriceOutOfRange);
            }
            (reason, approval_ref)
        }
    };
    if reason.trim().is_empty() {
        return Err(PolicyError::InvalidEvidence);
    }
    if below_floor || below_cost || matches!(directive, PricingDirective::NegotiatedUnitRate { .. })
    {
        match governance.below_floor_governance {
            BelowFloorGovernance::AdminWithAckAndBelowCostAck => {
                if (below_floor && !acknowledgements.below_policy)
                    || (below_cost && !acknowledgements.below_cost)
                {
                    return Err(PolicyError::AcknowledgementRequired);
                }
            }
            BelowFloorGovernance::AdminHardBlockBelowCost if below_cost => {
                return Err(PolicyError::InvalidGovernance);
            }
            BelowFloorGovernance::RequiresApprovalReference
                if approval_ref.as_ref().is_none_or(|r| r.trim().is_empty()) =>
            {
                return Err(PolicyError::AcknowledgementRequired);
            }
            _ => {}
        }
    }
    Ok(())
}

fn signed_difference_pico(a: Rational, b: Rational) -> Result<i64, PolicyError> {
    let (high, low, negative) = if a.compare(b) == Ordering::Less {
        (b, a, true)
    } else {
        (a, b, false)
    };
    let common = gcd(high.den, low.den);
    let num = high
        .num
        .checked_mul(low.den / common)
        .and_then(|x| {
            low.num
                .checked_mul(high.den / common)
                .and_then(|y| x.checked_sub(y))
        })
        .ok_or(PolicyError::Overflow)?;
    let den = (high.den / common)
        .checked_mul(low.den)
        .ok_or(PolicyError::Overflow)?;
    let pico = Rational::new(num, den)?.round_pico()?;
    Ok(if negative { -pico } else { pico })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverlayEvaluation {
    /// PR 1 state, selection, bounds and dispositions; the retail field is the
    /// final overlay price, derived directly from the shared unrounded base.
    pub policy: PolicyEvaluation,
    pub pricing: Option<EffectivePricingEvaluation>,
}

pub fn overlay_sha256(
    basis_digest: &str,
    overlay: &PricingPolicyOverlay,
) -> Result<String, PolicyError> {
    if basis_digest.len() != 64
        || !basis_digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(PolicyError::InvalidCarrier);
    }
    let mut digest = Sha256::new();
    digest.update(b"nyxid:pricing-overlay:v1\0");
    digest.update(basis_digest.as_bytes());
    digest.update(b"\0");
    digest.update(bson::to_vec(overlay).map_err(|_| PolicyError::DigestEncoding)?);
    Ok(hex::encode(digest.finalize()))
}

pub fn evaluate_with_overlay(
    basis: &PricingBasis,
    overlay: &PricingPolicyOverlay,
    governance: &OverrideGovernancePolicy,
    now: DateTime<Utc>,
) -> Result<OverlayEvaluation, PolicyError> {
    governance.validate(overlay.platform_default_bps)?;
    if overlay.policy_floor_bps != governance.floor_bps(overlay.platform_default_bps) {
        return Err(PolicyError::InvalidGovernance);
    }
    if (!matches!(basis.rule, PricingRule::HigherOf { .. })
        || overlay.lane != PolicyLane::PlatformKey)
        && overlay.directive.is_some()
    {
        return Err(PolicyError::IneligibleOverride);
    }
    let (mut policy, base) = evaluate_base(basis, now)?;
    let Some(base) = base else {
        return Ok(OverlayEvaluation {
            policy,
            pricing: None,
        });
    };
    if overlay.lane == PolicyLane::Byok {
        policy.retail_unit_rate_pico =
            Some(base.checked_mul(markup_factor(MARKUP_BPS)?)?.round_pico()?);
        return Ok(OverlayEvaluation {
            policy,
            pricing: None,
        });
    }
    let floor = base.checked_mul(markup_factor(overlay.policy_floor_bps)?)?;
    let (effective, effective_directive) = match &overlay.directive {
        None => (
            base.checked_mul(markup_factor(overlay.platform_default_bps)?)?,
            ResolvedDirective::DefaultMarkup(overlay.platform_default_bps),
        ),
        Some(PricingDirective::MarkupBps { markup_bps, .. }) => (
            base.checked_mul(markup_factor(*markup_bps)?)?,
            ResolvedDirective::OverrideMarkup(*markup_bps),
        ),
        Some(PricingDirective::NegotiatedUnitRate {
            credits_per_unit, ..
        }) => {
            if overlay
                .component_key
                .as_ref()
                .is_none_or(|key| key.trim().is_empty())
            {
                return Err(PolicyError::IneligibleOverride);
            }
            let pico = decimal_to_pico(credits_per_unit)
                .filter(|n| (1..=MAX_PRICE_PICO).contains(n))
                .ok_or(PolicyError::InvalidDecimal)?;
            (
                Rational::new(i128::from(pico), PICO_PER_CREDIT)?,
                ResolvedDirective::NegotiatedUnitRate,
            )
        }
    };
    let below_policy_floor = effective.compare(floor) == Ordering::Less;
    let below_verified_cost = effective.compare(base) == Ordering::Less;
    if let Some(directive) = &overlay.directive {
        validate_directive_governance(
            directive,
            governance,
            below_policy_floor,
            below_verified_cost,
            &overlay.acknowledgements,
        )?;
    }
    let pricing = EffectivePricingEvaluation {
        effective_directive,
        effective_unit_price_pico: effective.round_pico()?,
        verified_base_unit_price_pico: base.round_pico()?,
        policy_floor_unit_price_pico: floor.round_pico()?,
        margin_vs_verified_base_pico: signed_difference_pico(effective, base)?,
        policy_floor_variance_pico: signed_difference_pico(effective, floor)?,
        below_policy_floor,
        below_verified_cost,
        overlay_digest_sha256: overlay_sha256(&basis_sha256(basis)?, overlay)?,
    };
    policy.retail_unit_rate_pico = Some(pricing.effective_unit_price_pico);
    Ok(OverlayEvaluation {
        policy,
        pricing: Some(pricing),
    })
}

pub fn is_higher_of_state(state: CostBasisPolicyState) -> bool {
    matches!(
        state,
        CostBasisPolicyState::VerifiedHigherSupplier
            | CostBasisPolicyState::VerifiedHigherMarket
            | CostBasisPolicyState::VerifiedEqual
            | CostBasisPolicyState::MarketOnlySupplierUnverified
            | CostBasisPolicyState::SupplierOnlyMarketUnverified
            | CostBasisPolicyState::StaleEvidence
    )
}

fn valid_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// In-document validation only. Full verify separately recomputes the digest
/// against its authoritative stored basis and overlay.
pub fn validate_carrier_offering_markup(
    lane: PolicyLane,
    basis_ref: Option<&BasisDigestRef>,
    offering_markup: Option<&OfferingMarkupRecord>,
) -> Result<(), PolicyError> {
    let Some(reference) = basis_ref else {
        return if offering_markup.is_none() {
            Ok(())
        } else {
            Err(PolicyError::InvalidCarrier)
        };
    };
    if lane == PolicyLane::Byok {
        if offering_markup.is_some()
            || (is_higher_of_state(reference.policy_state) && reference.markup_bps != MARKUP_BPS)
            || (matches!(
                reference.policy_state,
                CostBasisPolicyState::ExplicitFixedRetail
                    | CostBasisPolicyState::ExplicitFreeOrExempt
            ) && reference.markup_bps != 0)
        {
            return Err(PolicyError::InvalidCarrier);
        }
        return Ok(());
    }
    if is_higher_of_state(reference.policy_state) {
        if let Some(markup) = offering_markup {
            if markup.basis_id != reference.basis_id
                || markup.markup_bps != reference.markup_bps
                || !valid_sha(&markup.overlay_digest_sha256)
                || matches!(&markup.markup_source, OfferingMarkupSource::Explicit { audit_event_id } if audit_event_id.trim().is_empty())
            {
                return Err(PolicyError::InvalidCarrier);
            }
        } else if reference.markup_bps != MARKUP_BPS {
            return Err(PolicyError::InvalidCarrier);
        }
    } else if offering_markup.is_some()
        || (matches!(
            reference.policy_state,
            CostBasisPolicyState::ExplicitFixedRetail | CostBasisPolicyState::ExplicitFreeOrExempt
        ) && reference.markup_bps != 0)
    {
        return Err(PolicyError::InvalidCarrier);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn resolve_republish_offering_markup(
    lane: PolicyLane,
    state: CostBasisPolicyState,
    prior: Option<&OfferingMarkupRecord>,
    requested_markup_bps: Option<u16>,
    inherit_default_markup: bool,
    active_default_revision: u64,
    active_default_bps: u16,
    audit_event_id: &str,
) -> Result<OfferingMarkupRecord, PolicyError> {
    if lane != PolicyLane::PlatformKey || !is_higher_of_state(state) {
        return Err(PolicyError::IneligibleOverride);
    }
    if requested_markup_bps.is_some() && inherit_default_markup {
        return Err(PolicyError::InvalidGovernance);
    }
    let (markup_bps, markup_source) = if let Some(bps) = requested_markup_bps {
        if audit_event_id.trim().is_empty() {
            return Err(PolicyError::InvalidEvidence);
        }
        (
            bps,
            OfferingMarkupSource::Explicit {
                audit_event_id: audit_event_id.into(),
            },
        )
    } else if !inherit_default_markup && let Some(prior) = prior {
        return Ok(prior.clone());
    } else {
        (
            active_default_bps,
            OfferingMarkupSource::PlatformDefault {
                revision: active_default_revision,
            },
        )
    };
    // A draft selection only: the builder below binds basis_id and overlay digest
    // once it has evaluated the new evidence. Empty binding cannot validate live.
    Ok(OfferingMarkupRecord {
        markup_bps,
        markup_source,
        basis_id: String::new(),
        overlay_digest_sha256: String::new(),
    })
}

pub fn is_superseded_by_default_markup(
    lane: PolicyLane,
    reference: Option<&BasisDigestRef>,
    markup: Option<&OfferingMarkupRecord>,
    active_revision: u64,
) -> Result<bool, PolicyError> {
    validate_carrier_offering_markup(lane, reference, markup)?;
    if lane != PolicyLane::PlatformKey
        || reference.is_none_or(|r| !is_higher_of_state(r.policy_state))
    {
        return Ok(false);
    }
    Ok(match markup.map(|m| &m.markup_source) {
        None => active_revision > 0,
        Some(OfferingMarkupSource::PlatformDefault { revision }) => *revision < active_revision,
        Some(OfferingMarkupSource::Explicit { .. }) => false,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn basis_digest_ref_with_overlay(
    basis: &PricingBasis,
    overlay: &PricingPolicyOverlay,
    governance: &OverrideGovernancePolicy,
    now: DateTime<Utc>,
    basis_id: String,
    verified_at: DateTime<Utc>,
    components_digest: String,
    markup_source: OfferingMarkupSource,
) -> Result<(BasisDigestRef, OfferingMarkupRecord), PolicyError> {
    if overlay.lane != PolicyLane::PlatformKey
        || !matches!(basis.rule, PricingRule::HigherOf { .. })
    {
        return Err(PolicyError::IneligibleOverride);
    }
    if !matches!(
        (&overlay.directive, &markup_source),
        (None, OfferingMarkupSource::PlatformDefault { .. })
            | (
                Some(PricingDirective::MarkupBps { .. }),
                OfferingMarkupSource::Explicit { .. }
            )
    ) {
        return Err(PolicyError::InvalidCarrier);
    }
    let evaluation = evaluate_with_overlay(basis, overlay, governance, now)?;
    if !matches!(
        evaluation.policy.publish,
        PublishDisposition::Allowed | PublishDisposition::AllowedWithWarning
    ) {
        return Err(PolicyError::PublicationBlocked);
    }
    let pricing = evaluation.pricing.ok_or(PolicyError::PublicationBlocked)?;
    let markup_bps = match pricing.effective_directive {
        ResolvedDirective::DefaultMarkup(bps) | ResolvedDirective::OverrideMarkup(bps) => bps,
        ResolvedDirective::NegotiatedUnitRate => return Err(PolicyError::IneligibleOverride),
    };
    if components_digest != overlay_component_digest(overlay, pricing.effective_unit_price_pico)? {
        return Err(PolicyError::InvalidCarrier);
    }
    let reference = BasisDigestRef {
        basis_id: basis_id.clone(),
        basis_sha256: basis_sha256(basis)?,
        policy_state: evaluation.policy.state,
        selected_basis: evaluation
            .policy
            .selected_basis
            .ok_or(PolicyError::PublicationBlocked)?,
        markup_bps,
        verified_at: bson_millis(verified_at)?,
        stale_after: evaluation.policy.stale_after,
        components_digest,
    };
    let markup = offering_markup_record(
        basis_id,
        markup_bps,
        markup_source,
        pricing.overlay_digest_sha256,
    )?;
    validate_carrier_offering_markup(overlay.lane, Some(&reference), Some(&markup))?;
    Ok((reference, markup))
}

pub fn verify_offering_markup_digest(
    basis: &PricingBasis,
    overlay: &PricingPolicyOverlay,
    record: &OfferingMarkupRecord,
) -> Result<(), PolicyError> {
    let bps = match &overlay.directive {
        None => overlay.platform_default_bps,
        Some(PricingDirective::MarkupBps { markup_bps, .. }) => *markup_bps,
        Some(PricingDirective::NegotiatedUnitRate { .. }) => {
            return Err(PolicyError::InvalidCarrier);
        }
    };
    if bps != record.markup_bps
        || overlay_sha256(&basis_sha256(basis)?, overlay)? != record.overlay_digest_sha256
    {
        return Err(PolicyError::InvalidCarrier);
    }
    Ok(())
}

/// Digest of this pure single-component authoring result. Multi-component
/// callers combine their complete vector before runtime integration in PR 3b.
pub fn overlay_component_digest(
    overlay: &PricingPolicyOverlay,
    rate_pico: i64,
) -> Result<String, PolicyError> {
    let rates = BTreeMap::from([(
        overlay.component_key.as_deref().unwrap_or("primary"),
        rate_pico,
    )]);
    let mut digest = Sha256::new();
    digest.update(b"nyxid:pricing-overlay-components:v1\0");
    digest.update(bson::to_vec(&rates).map_err(|_| PolicyError::DigestEncoding)?);
    Ok(hex::encode(digest.finalize()))
}

pub fn offering_markup_record(
    basis_id: String,
    markup_bps: u16,
    markup_source: OfferingMarkupSource,
    overlay_digest_sha256: String,
) -> Result<OfferingMarkupRecord, PolicyError> {
    if basis_id.trim().is_empty()
        || !valid_sha(&overlay_digest_sha256)
        || matches!(&markup_source, OfferingMarkupSource::Explicit { audit_event_id } if audit_event_id.trim().is_empty())
    {
        return Err(PolicyError::InvalidCarrier);
    }
    Ok(OfferingMarkupRecord {
        basis_id,
        markup_bps,
        markup_source,
        overlay_digest_sha256,
    })
}
