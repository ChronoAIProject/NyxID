//! Price conserved whole-second slices with the Sandbox tariff and tax snapshot.
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_tax_profile::BillingTaxProfile,
        credits::Credits,
        sandbox_rate_card::SandboxRateCard,
        sandbox_usage::{PriceSegment, PricedQuantity},
        service_billing::BillingMetric,
    },
    services::billing::taxes::{self, tax_half_up},
};

use super::{Error, contract::Event, facts::Fact, fingerprint, sandbox_runtime::METRICS};

pub(super) fn segments_for<'a>(
    fact: &Fact,
    start: i64,
    cards: impl Iterator<Item = &'a SandboxRateCard> + Clone,
    profile: Option<&BillingTaxProfile>,
) -> Result<[Vec<PriceSegment>; METRICS.len()], Error> {
    let mut prices = METRICS.map(|_| Vec::new());
    let Some(profile) = profile else {
        return Ok(prices);
    };
    for (metric, segments) in METRICS.into_iter().zip(&mut prices) {
        let mut cards = cards.clone().peekable();
        while let Some(card) = cards.next() {
            let price = card
                .prices
                .iter()
                .find(|price| price.metric == metric)
                .ok_or(Error::Unavailable)?;
            segments.push(PriceSegment {
                start_ms: start.max(card.effective_from.timestamp_millis()),
                end_ms: cards.peek().map_or(fact.end_ms.bson(), |next| {
                    next.effective_from.timestamp_millis()
                }),
                rate_card_id: card.id.clone(),
                rate_card_version: card.version,
                lago_metric_code: price.lago_metric_code.clone(),
                rate: price.credits_per_unit,
                tax: Some(taxes::snapshot(profile, &price.lago_metric_code)?),
            });
        }
    }
    Ok(prices)
}

pub(super) fn quantity(fact: &Fact, metric: BillingMetric) -> AppResult<i64> {
    let offset = METRICS
        .iter()
        .position(|candidate| *candidate == metric)
        .ok_or_else(invalid_price)?;
    fact.allocated.ok_or_else(invalid_price)?[offset]
        .try_into()
        .map_err(|_| invalid_price())
}

pub(super) fn price(
    fact_start_ms: i64,
    fact_end_ms: i64,
    quantity: i64,
    segments: Vec<PriceSegment>,
) -> AppResult<Vec<PricedQuantity>> {
    let seconds = duration_seconds(fact_start_ms, fact_end_ms)?;
    if quantity < 0 || quantity % seconds != 0 {
        return Err(invalid_price());
    }
    if segments.is_empty() {
        return Ok(Vec::new());
    }
    let per_second = quantity / seconds;
    let mut cursor = segments[0].start_ms;
    if cursor < fact_start_ms {
        return Err(invalid_price());
    }
    let mut priced = Vec::with_capacity(segments.len());
    for segment in segments {
        if segment.start_ms != cursor
            || segment.end_ms > fact_end_ms
            || segment.rate <= Credits::ZERO
        {
            return Err(invalid_price());
        }
        cursor = segment.end_ms;
        let seconds = duration_seconds(segment.start_ms, segment.end_ms)?;
        let quantity = per_second.checked_mul(seconds).ok_or_else(invalid_price)?;
        let base = segment.rate.checked_mul(quantity)?;
        let tax = match &segment.tax {
            Some(tax) => tax_half_up(base, tax.rate_percent)?,
            None if quantity == 0 => Credits::ZERO,
            None => return Err(invalid_price()),
        };
        priced.push(PricedQuantity {
            price: segment,
            grants: Vec::new(),
            wallet_base: None,
            gross_waived_base: None,
            gross_waived_tax: None,
            waived_reason: None,
            quantity,
            base,
            tax,
        });
    }
    if cursor != fact_end_ms {
        return Err(invalid_price());
    }
    Ok(priced)
}

pub(super) fn duration_seconds(start_ms: i64, end_ms: i64) -> AppResult<i64> {
    if start_ms < 0 || start_ms % 1000 != 0 || end_ms % 1000 != 0 || end_ms <= start_ms {
        return Err(invalid_price());
    }
    Ok((end_ms - start_ms) / 1000)
}

pub(super) fn invalid_price() -> AppError {
    AppError::BillingProviderUnavailable("Sandbox usage pricing could not be verified".into())
}

/// Exclude transport and fact IDs so replay under a different UUID cannot claim
/// the same resource interval. Keep the source commitment for each source ref.
pub(super) fn source_keys(
    event: &Event,
    fact: &Fact,
    metric: BillingMetric,
) -> Result<Vec<String>, super::Error> {
    let binding = match metric {
        BillingMetric::SandboxDiskGibSeconds => (
            fact.resource.home_id.clone(),
            fact.resource.home_generation.clone(),
        ),
        _ => (
            fact.resource.runtime_id.clone(),
            fact.resource
                .runtime_generation
                .map(|generation| generation.0.to_string()),
        ),
    };
    let mut keys = event
        .source_refs
        .iter()
        .map(|reference| {
            fingerprint(&(
                &event.producer_namespace,
                &event.source_epoch,
                &event.sandbox_id,
                reference,
                fact.start_ms,
                fact.end_ms,
                &binding,
                metric.as_str(),
            ))
            .map_err(|_| super::Error::Invalid)
        })
        .collect::<Result<Vec<_>, _>>()?;
    keys.sort_unstable();
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(start_ms: i64, end_ms: i64, cents: i128) -> PriceSegment {
        PriceSegment {
            start_ms,
            end_ms,
            rate_card_id: "rate-fixture".into(),
            rate_card_version: 1,
            lago_metric_code: "metric-fixture".into(),
            rate: Credits::from_pico(cents).unwrap(),
            tax: Some(crate::services::billing::taxes::zero_snapshot()),
        }
    }

    #[test]
    fn straddling_fence_and_rate_change_conserve_allocated_quantity() {
        let prices = vec![segment(10_000, 15_000, 2), segment(15_000, 20_000, 3)];
        let priced = price(0, 20_000, 20_000, prices).unwrap();
        assert_eq!(priced.iter().map(|row| row.quantity).sum::<i64>(), 10_000);
        assert_eq!(priced[0].base.pico(), 10_000);
        assert_eq!(priced[1].base.pico(), 15_000);
        let original = &priced[0].price;
        assert!(price(0, 20_000, 20_000, vec![original.clone()]).is_err());
    }

    #[test]
    fn pricing_rejects_fractional_boundaries_gaps_and_uneven_allocations() {
        let cases = [
            (10, vec![segment(1, 10_000, 1)]),
            (10, vec![segment(0, 4_000, 1), segment(5_000, 10_000, 1)]),
            (11, vec![segment(0, 10_000, 1)]),
        ];
        for (quantity, segments) in cases {
            assert!(price(0, 10_000, quantity, segments).is_err());
        }
        assert!(price(0, 10_000, 10, Vec::new()).unwrap().is_empty());
    }
}
