//! Pure, unwired policy evaluation. Prices are rounded only after normalization,
//! comparison and the single 15% markup. No request, wallet or provider IO.
#![cfg_attr(not(test), allow(dead_code))]

use std::{cmp::Ordering, collections::BTreeMap};

use chrono::{DateTime, Datelike, NaiveDateTime, TimeZone, Timelike, Utc, Weekday};
use sha2::{Digest, Sha256};

use crate::models::service_billing::pricing_policy::*;

use super::super::amounts::{MAX_PRICE_PICO, PICO_PER_CREDIT};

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
    pub stale_after: Option<DateTime<Utc>>,
    /// Restriction mode returns only the admitted route; no fallback is implied.
    pub eligible_routes: Vec<String>,
}

fn refused(state: CostBasisPolicyState, basis: &PricingBasis) -> PolicyEvaluation {
    PolicyEvaluation {
        state,
        retail_unit_rate_pico: None,
        selected_basis: None,
        publish: PublishDisposition::Blocked,
        live: if state == CostBasisPolicyState::StaleEvidence
            && basis.owner_decisions.stale_live == StaleLivePolicy::FlagAndAdmit
        {
            LiveDisposition::AdmitFlagged
        } else {
            LiveDisposition::Block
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
    if evidence.source_reference.trim().is_empty()
        || evidence.observed_at > now
        || evidence.verified_at > now
        || evidence.verified_at < evidence.observed_at
    {
        return Err(PolicyError::InvalidEvidence);
    }
    let ttl = if supplier {
        basis.freshness.supplier_ttl_seconds
    } else {
        basis.freshness.market_ttl_seconds
    };
    let mut stale_after = ttl_end(evidence.observed_at, ttl)?;
    if now > stale_after {
        return Err(PolicyError::StaleEvidence);
    }
    if let Some(end) = evidence.valid_until {
        if end <= evidence.observed_at {
            return Err(PolicyError::InvalidEvidence);
        }
        if now >= end {
            return Err(PolicyError::StaleEvidence);
        }
        stale_after = stale_after.min(end);
    }
    let mut rate = positive(&evidence.original_unit_rate)?;
    if supplier
        && basis.owner_decisions.supplier_credits == SupplierCreditBasis::NetAfterSettledCredits
    {
        rate = positive(
            evidence
                .settled_net_unit_rate
                .as_deref()
                .ok_or(PolicyError::MissingEvidence)?,
        )?;
    }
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
        if fx.source.trim().is_empty() || fx.observed_at > now {
            return Err(PolicyError::InvalidEvidence);
        }
        let fx_end = ttl_end(fx.observed_at, basis.freshness.fx_ttl_seconds)?;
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
            result.state = CostBasisPolicyState::ExplicitFixedRetail;
            result.retail_unit_rate_pico = Some(positive(credits_per_unit)?.round_pico()?);
            result.selected_basis = Some(SelectedBasis::Explicit);
            result.publish = PublishDisposition::Allowed;
            result.live = LiveDisposition::Admit;
            return Ok(result);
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
            return Ok(result);
        }
        PricingRule::Unsupported { state, reason } => {
            if reason.trim().is_empty() {
                return Err(PolicyError::InvalidEvidence);
            }
            result.state = match state {
                UnsupportedPolicyState::UnsupportedUnit => CostBasisPolicyState::UnsupportedUnit,
                UnsupportedPolicyState::UnsupportedLagoAuthored => {
                    CostBasisPolicyState::UnsupportedLagoAuthored
                }
                UnsupportedPolicyState::BlockedProfileContract => {
                    CostBasisPolicyState::BlockedProfileContract
                }
            };
            return Ok(result);
        }
    };
    if routes.is_empty() {
        return Ok(result);
    }
    let selected = routes
        .get(selected_route)
        .ok_or(PolicyError::UnknownRoute)?;
    let selected_routes: Vec<_> = match basis.owner_decisions.route_basis {
        RouteBasisPolicy::MaximumEnabledRoutes => routes.iter().collect(),
        RouteBasisPolicy::RestrictToMatchingRoute => vec![(selected_route, selected)],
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
            return Ok(refused(CostBasisPolicyState::UnsupportedUnit, basis));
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
                    return Ok(refused(state, basis));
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
        return Ok(refused(CostBasisPolicyState::MissingEvidence, basis));
    }
    let (chosen, selected_basis) = match (supplier_max, market_max) {
        (Some(supplier), Some(market)) => match supplier.compare(market) {
            Ordering::Greater => (supplier, SelectedBasis::Supplier),
            Ordering::Less => (market, SelectedBasis::Market),
            Ordering::Equal => (supplier, SelectedBasis::Equal),
        },
        (Some(supplier), None) => (supplier, SelectedBasis::Supplier),
        (None, Some(market)) => (market, SelectedBasis::Market),
        (None, None) => return Ok(refused(CostBasisPolicyState::MissingEvidence, basis)),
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
    // The sole markup application, after all native-unit, FX and stacked factors.
    result.retail_unit_rate_pico = Some(
        chosen
            .checked_mul(Rational::new(11_500, 10_000)?)?
            .round_pico()?,
    );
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
    Ok(result)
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
