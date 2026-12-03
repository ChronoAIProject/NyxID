#![cfg_attr(not(test), allow(dead_code))]

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, TimeDelta, Utc};

use crate::models::service_billing::pricing_policy::*;

use super::policy::*;

fn at(raw: &str) -> DateTime<Utc> {
    raw.parse().unwrap()
}
fn now() -> DateTime<Utc> {
    at("2026-12-03T02:00:00Z")
}

fn key() -> ComparabilityKey {
    ComparabilityKey {
        provider_product: "direct".into(),
        canonical_model_or_resource: "model-a".into(),
        unit: CanonicalUnit::Token,
        processing_tier: "standard".into(),
        context_bracket: "short".into(),
        cache_retention: "none".into(),
        modality: "text_input".into(),
        region_scope: "global".into(),
        schedule_window: "flat".into(),
    }
}

fn evidence(supplier: bool, rate: &str) -> EvidenceInput {
    EvidenceInput {
        comparability: key(),
        evidence: EvidenceStatus::Verified {
            evidence: Box::new(VerifiedEvidence {
                source_kind: if supplier {
                    EvidenceSourceKind::SupplierInvoiceNormalized
                } else {
                    EvidenceSourceKind::OfficialPublicMarketList
                },
                source_reference: if supplier {
                    "invoice:verified-sku"
                } else {
                    "official:list"
                }
                .into(),
                original_currency: "USD".into(),
                original_unit_rate: rate.into(),
                settled_net_unit_rate: None,
                source_unit: SourceUnit::Canonical {
                    unit: CanonicalUnit::Token,
                    quantity: 1_000_000,
                },
                fx: None,
                multipliers: BTreeMap::new(),
                observed_at: now(),
                verified_at: now(),
                valid_until: None,
            }),
        },
    }
}

fn basis(supplier: &str, market: &str) -> PricingBasis {
    PricingBasis {
        rule: PricingRule::HigherOf {
            routes: BTreeMap::from([(
                "r1".into(),
                RouteBasis {
                    supplier: evidence(true, supplier),
                    market: evidence(false, market),
                },
            )]),
            selected_route: "r1".into(),
        },
        // These are test case choices, not product defaults.
        owner_decisions: OwnerDecisions {
            unverified_publish: UnverifiedPublishPolicy::Block,
            stale_live: StaleLivePolicy::Block,
            supplier_credits: SupplierCreditBasis::GrossPreCreditSku,
            route_basis: RouteBasisPolicy::RestrictToMatchingRoute,
            delivered_tier: DeliveredTierPolicy::PendingReview,
        },
        freshness: FreshnessPolicy {
            supplier_ttl_seconds: 120,
            market_ttl_seconds: 60,
            fx_ttl_seconds: 30,
        },
        acknowledgements: UnverifiedAcknowledgements {
            supplier: false,
            market: false,
        },
    }
}

fn routes_mut(basis: &mut PricingBasis) -> &mut BTreeMap<String, RouteBasis> {
    let PricingRule::HigherOf { routes, .. } = &mut basis.rule else {
        panic!("higher-of fixture")
    };
    routes
}

fn route_mut(basis: &mut PricingBasis) -> &mut RouteBasis {
    routes_mut(basis).get_mut("r1").unwrap()
}
fn verified(input: &mut EvidenceInput) -> &mut VerifiedEvidence {
    let EvidenceStatus::Verified { evidence } = &mut input.evidence else {
        panic!("verified fixture")
    };
    evidence
}
fn unverify(input: &mut EvidenceInput) {
    input.evidence = EvidenceStatus::Unverified {
        reason: "invoice not supplied".into(),
    };
}

#[test]
fn higher_of_has_one_markup_and_exact_selected_state() {
    for (supplier, market, state, selected, expected) in [
        (
            "3",
            "2",
            CostBasisPolicyState::VerifiedHigherSupplier,
            SelectedBasis::Supplier,
            3_450_000,
        ),
        (
            "2",
            "3",
            CostBasisPolicyState::VerifiedHigherMarket,
            SelectedBasis::Market,
            3_450_000,
        ),
        (
            "2.000",
            "2",
            CostBasisPolicyState::VerifiedEqual,
            SelectedBasis::Equal,
            2_300_000,
        ),
    ] {
        // max(3,2)/1M * 23/20 * 10^12 = 3,450,000 pico/token;
        // equal 2/1M similarly gives 2,300,000. There is exactly one 23/20.
        let result = evaluate(&basis(supplier, market), now()).unwrap();
        assert_eq!(result.state, state);
        assert_eq!(result.selected_basis, Some(selected));
        assert_eq!(result.retail_unit_rate_pico, Some(expected));
        assert_eq!(result.publish, PublishDisposition::Allowed);
        assert_eq!(result.live, LiveDisposition::Admit);
        assert_eq!(result.stale_after, Some(now() + TimeDelta::seconds(60)));
    }
}

#[test]
fn native_per_token_and_per_million_prices_compare_after_normalization() {
    let mut input = basis("0.000002", "2");
    verified(&mut route_mut(&mut input).supplier).source_unit = SourceUnit::Canonical {
        unit: CanonicalUnit::Token,
        quantity: 1,
    };
    // 0.000002/token = 2/1M tokens. Both produce 2.3/1M after one markup.
    let result = evaluate(&input, now()).unwrap();
    assert_eq!(result.state, CostBasisPolicyState::VerifiedEqual);
    assert_eq!(result.retail_unit_rate_pico, Some(2_300_000));
}

#[test]
fn exact_fx_and_all_stacked_factors_precede_comparison_and_rounding() {
    let mut input = basis("2", "2");
    let supplier = verified(&mut route_mut(&mut input).supplier);
    supplier.original_currency = "EUR".into();
    supplier.fx = Some(FxEvidence {
        rate_to_usd: "1.1".into(),
        source: "verified-fx".into(),
        observed_at: now(),
    });
    supplier.multipliers = BTreeMap::from([
        ("tier".into(), "2".into()),
        ("context".into(), "1.5".into()),
        ("region".into(), "1.1".into()),
        ("cache".into(), "0.05".into()),
    ]);
    // Supplier = 2 * 1.1 * 2 * 1.5 * 1.1 * .05 = .363 EUR-adjusted USD/1M;
    // market 2 wins, so retail = 2.3/1M despite equal native source numbers.
    assert_eq!(
        evaluate(&input, now()).unwrap().retail_unit_rate_pico,
        Some(2_300_000)
    );
    verified(&mut route_mut(&mut input).market).original_unit_rate = "0.1".into();
    // .363 * 1.15 / 1M = .00000041745 = 417,450 pico/token.
    let result = evaluate(&input, now()).unwrap();
    assert_eq!(result.retail_unit_rate_pico, Some(417_450));
    assert_eq!(result.stale_after, Some(now() + TimeDelta::seconds(30)));
}

#[test]
fn hourly_compute_normalization_and_bundle_addition_are_exact() {
    for (source, unit, supplier, expected) in [
        (
            SourceUnit::VcpuHour,
            CanonicalUnit::McpuSecond,
            "0.0445",
            14_215,
        ),
        (
            SourceUnit::GibHour {
                target: CanonicalUnit::MibSecond,
            },
            CanonicalUnit::MibSecond,
            "0.0049225",
            1_536,
        ),
        (
            SourceUnit::GibHour {
                target: CanonicalUnit::GibSecond,
            },
            CanonicalUnit::GibSecond,
            "0.0001389",
            44_371,
        ),
        (
            SourceUnit::MachineHour,
            CanonicalUnit::MachineSecond,
            "0.144",
            46_000_000,
        ),
    ] {
        let mut input = basis(supplier, supplier);
        let route = route_mut(&mut input);
        for item in [&mut route.supplier, &mut route.market] {
            item.comparability.unit = unit;
            verified(item).source_unit = source.clone();
        }
        // .0445/3,600,000*1.15*1e12 = 14,215.277... -> 14,215;
        // .0049225/3,686,400*1.15*1e12 = 1,535.61062... -> 1,536;
        // .0001389/3,600*1.15*1e12 = 44,370.833... -> 44,371;
        // .144/3,600*1.15*1e12 = 46,000,000.
        assert_eq!(
            evaluate(&input, now()).unwrap().retail_unit_rate_pico,
            Some(expected)
        );
    }
    // 2 vCPU, 2 GiB RAM, 20 GiB disk: (.089 + .009845 + .002778)/3600
    // = .101623/3600; markup once gives 292,166,125/9 pico/s
    // = 32,462,902.777... pico/s, rounded half-up to 32,462,903.
    let hourly = Rational::decimal("0.0445")
        .unwrap()
        .checked_mul(Rational::new(2, 1).unwrap())
        .unwrap()
        .checked_add(
            Rational::decimal("0.0049225")
                .unwrap()
                .checked_mul(Rational::new(2, 1).unwrap())
                .unwrap(),
        )
        .unwrap()
        .checked_add(
            Rational::decimal("0.0001389")
                .unwrap()
                .checked_mul(Rational::new(20, 1).unwrap())
                .unwrap(),
        )
        .unwrap();
    assert_eq!(
        hourly
            .checked_mul(Rational::new(23, 72_000).unwrap())
            .unwrap()
            .round_pico(),
        Ok(32_462_903)
    );
}

#[test]
fn rounding_is_half_up_once_and_has_no_event_minimum() {
    for (raw, expected) in [
        ("0.00000000000049", 0),
        ("0.0000000000005", 1),
        ("0.0000000000015", 2),
        ("0.9999999999995", 1_000_000_000_000),
        ("1000000", 1_000_000_000_000_000_000),
    ] {
        assert_eq!(Rational::decimal(raw).unwrap().round_pico(), Ok(expected));
    }
    assert_eq!(
        Rational::decimal("1000000.0000000000005")
            .unwrap()
            .round_pico(),
        Err(PolicyError::PriceOutOfRange)
    );
    let mut input = basis(
        "0.000000434782608695652173913043",
        "0.000000434782608695652173913043",
    );
    // Just below 10/23 microcredits per million: after /1M and *23/20
    // the exact retail is just below .5 pico, so it rounds to 0, never a minimum 1.
    assert_eq!(
        evaluate(&input, now()).unwrap().retail_unit_rate_pico,
        Some(0)
    );
    verified(&mut route_mut(&mut input).supplier).original_unit_rate = "0.00000045".into();
    // .45 pico *1.15 = .5175 pico -> 1. Rounding source first gives 0 incorrectly.
    assert_eq!(
        evaluate(&input, now()).unwrap().retail_unit_rate_pico,
        Some(1)
    );
    // An exact half-up tie AFTER markup: (10/23 pico)*23/20 = .5 pico.
    assert_eq!(
        Rational::new(10, 23_000_000_000_000)
            .unwrap()
            .checked_mul(Rational::new(23, 20).unwrap())
            .unwrap()
            .round_pico(),
        Ok(1)
    );
}

#[test]
fn rational_validation_overflow_cross_cancellation_and_large_comparison() {
    for raw in [
        "", ".1", "1.", "1..2", " 1", "+1", "-1", "1e-3", "NaN", "inf",
    ] {
        assert_eq!(
            Rational::decimal(raw),
            Err(PolicyError::InvalidDecimal),
            "{raw}"
        );
    }
    assert_eq!(Rational::decimal("0002.5000"), Rational::new(5, 2));
    assert_eq!(Rational::new(1, 0), Err(PolicyError::InvalidDenominator));
    assert_eq!(Rational::new(-1, 1), Err(PolicyError::InvalidDenominator));
    assert_eq!(
        Rational::decimal("999999999999999999999999999999999999999"),
        Err(PolicyError::Overflow)
    );
    let large = Rational::new(i128::MAX, 2).unwrap();
    assert_eq!(
        large.checked_mul(Rational::new(2, i128::MAX).unwrap()),
        Rational::new(1, 1)
    );
    assert_eq!(
        large.checked_mul(Rational::new(3, 1).unwrap()),
        Err(PolicyError::Overflow)
    );
    assert_eq!(
        Rational::new(i128::MAX, 1)
            .unwrap()
            .checked_add(Rational::new(1, 1).unwrap()),
        Err(PolicyError::Overflow)
    );
    // Both cross products overflow i128, but (M-1)/M > (M-2)/(M-1).
    let a = Rational::new(i128::MAX - 1, i128::MAX).unwrap();
    let b = Rational::new(i128::MAX - 2, i128::MAX - 1).unwrap();
    assert_eq!(a.compare(b), std::cmp::Ordering::Greater);
    assert_eq!(b.compare(a), std::cmp::Ordering::Less);
    assert_eq!(a.compare(a), std::cmp::Ordering::Equal);
    assert_eq!(a.round_pico(), Ok(1_000_000_000_000));
    // A denominator near M also permits a tiny positive fraction to round to zero.
    assert_eq!(Rational::new(1, i128::MAX).unwrap().round_pico(), Ok(0));
    assert_eq!(
        Rational::new(1, 2)
            .unwrap()
            .compare(Rational::new(1, 3).unwrap()),
        std::cmp::Ordering::Greater
    );
}

#[test]
fn unverified_publication_requires_the_explicit_owner_option_and_matching_ack() {
    for supplier_missing in [true, false] {
        let mut input = basis("2", "3");
        if supplier_missing {
            unverify(&mut route_mut(&mut input).supplier);
        } else {
            unverify(&mut route_mut(&mut input).market);
        }
        let result = evaluate(&input, now()).unwrap();
        assert_eq!(
            result.state,
            if supplier_missing {
                CostBasisPolicyState::MarketOnlySupplierUnverified
            } else {
                CostBasisPolicyState::SupplierOnlyMarketUnverified
            }
        );
        assert_eq!(result.publish, PublishDisposition::Blocked);
        assert_eq!(result.live, LiveDisposition::AdmitFlagged);
        input.owner_decisions.unverified_publish =
            UnverifiedPublishPolicy::AllowWithAcknowledgement;
        assert_eq!(
            evaluate(&input, now()).unwrap().publish,
            PublishDisposition::RequiresAcknowledgement
        );
        // Acknowledging the OTHER missing side must not authorize this publish.
        input.acknowledgements.supplier = !supplier_missing;
        input.acknowledgements.market = supplier_missing;
        assert_eq!(
            evaluate(&input, now()).unwrap().publish,
            PublishDisposition::RequiresAcknowledgement
        );
        input.acknowledgements.supplier = supplier_missing;
        input.acknowledgements.market = !supplier_missing;
        assert_eq!(
            evaluate(&input, now()).unwrap().publish,
            PublishDisposition::AllowedWithWarning
        );
    }
    let mut input = basis("2", "3");
    unverify(&mut route_mut(&mut input).supplier);
    unverify(&mut route_mut(&mut input).market);
    let result = evaluate(&input, now()).unwrap();
    assert_eq!(result.state, CostBasisPolicyState::MissingEvidence);
    assert_eq!(result.retail_unit_rate_pico, None);
    assert_eq!(result.live, LiveDisposition::SurfaceOnly);
}

#[test]
fn zero_negative_and_missing_fx_are_never_invented_costs() {
    for bad in ["0", "0.000", "-1"] {
        let result = evaluate(&basis(bad, "2"), now()).unwrap();
        assert_eq!(result.state, CostBasisPolicyState::MissingEvidence);
        assert_eq!(result.retail_unit_rate_pico, None);
        assert_eq!(result.publish, PublishDisposition::Blocked);
    }
    let mut input = basis("2", "3");
    verified(&mut route_mut(&mut input).supplier).original_currency = "SGD".into();
    assert_eq!(
        evaluate(&input, now()).unwrap().state,
        CostBasisPolicyState::MissingEvidence
    );
    input.owner_decisions.supplier_credits = SupplierCreditBasis::NetAfterSettledCredits;
    verified(&mut route_mut(&mut input).supplier).original_currency = "USD".into();
    assert_eq!(
        evaluate(&input, now()).unwrap().state,
        CostBasisPolicyState::MissingEvidence
    );
}

#[test]
fn caller_ttls_have_strict_stale_boundary_and_promo_has_exclusive_end() {
    let mut input = basis("2", "3");
    let boundary = now() + TimeDelta::seconds(60);
    assert_eq!(
        evaluate(&input, boundary).unwrap().publish,
        PublishDisposition::Allowed
    );
    assert_eq!(
        evaluate(&input, boundary).unwrap().stale_after,
        Some(boundary)
    );
    let result = evaluate(&input, boundary + TimeDelta::milliseconds(1)).unwrap();
    assert_eq!(result.state, CostBasisPolicyState::StaleEvidence);
    assert_eq!(result.publish, PublishDisposition::Blocked);
    assert_eq!(result.live, LiveDisposition::Block);
    assert_eq!(result.retail_unit_rate_pico, None);
    input.owner_decisions.stale_live = StaleLivePolicy::FlagAndAdmit;
    assert_eq!(
        evaluate(&input, boundary + TimeDelta::seconds(1))
            .unwrap()
            .live,
        LiveDisposition::AdmitFlagged
    );
    input.freshness.market_ttl_seconds = 100;
    assert_eq!(
        evaluate(&input, boundary + TimeDelta::seconds(1))
            .unwrap()
            .state,
        CostBasisPolicyState::VerifiedHigherMarket
    );
    verified(&mut route_mut(&mut input).market).valid_until = Some(boundary);
    assert_eq!(
        evaluate(&input, boundary - TimeDelta::milliseconds(1))
            .unwrap()
            .publish,
        PublishDisposition::Allowed
    );
    assert_eq!(
        evaluate(&input, boundary - TimeDelta::milliseconds(1))
            .unwrap()
            .stale_after,
        Some(boundary - TimeDelta::milliseconds(1))
    );
    assert_eq!(
        evaluate(&input, boundary).unwrap().state,
        CostBasisPolicyState::StaleEvidence
    );
    // A separate FX TTL must not inherit the longer market/supplier TTL.
    let supplier = verified(&mut route_mut(&mut input).supplier);
    supplier.original_currency = "EUR".into();
    supplier.fx = Some(FxEvidence {
        source: "fx".into(),
        rate_to_usd: "1.1".into(),
        observed_at: now(),
    });
    assert_eq!(
        evaluate(&input, now() + TimeDelta::seconds(30))
            .unwrap()
            .publish,
        PublishDisposition::Allowed
    );
    assert_eq!(
        evaluate(&input, now() + TimeDelta::seconds(30))
            .unwrap()
            .stale_after,
        Some(now() + TimeDelta::seconds(30))
    );
    assert_eq!(
        evaluate(&input, now() + TimeDelta::seconds(31))
            .unwrap()
            .state,
        CostBasisPolicyState::StaleEvidence
    );
    input.freshness.fx_ttl_seconds = u64::MAX;
    assert_eq!(evaluate(&input, now()), Err(PolicyError::InvalidEvidence));
}

#[test]
fn gross_and_net_are_distinct_explicit_supplier_inputs() {
    let mut input = basis("4", "3");
    verified(&mut route_mut(&mut input).supplier).settled_net_unit_rate = Some("2".into());
    // Gross: max(4,3)*1.15 = 4.6/1M; net: max(2,3)*1.15 = 3.45/1M.
    assert_eq!(
        evaluate(&input, now()).unwrap().retail_unit_rate_pico,
        Some(4_600_000)
    );
    input.owner_decisions.supplier_credits = SupplierCreditBasis::NetAfterSettledCredits;
    assert_eq!(
        evaluate(&input, now()).unwrap().retail_unit_rate_pico,
        Some(3_450_000)
    );
    verified(&mut route_mut(&mut input).supplier).settled_net_unit_rate = Some("0".into());
    assert_eq!(
        evaluate(&input, now()).unwrap().state,
        CostBasisPolicyState::MissingEvidence
    );
}

#[test]
fn net_supplier_rate_above_gross_is_invalid_evidence() {
    for choice in [
        SupplierCreditBasis::GrossPreCreditSku,
        SupplierCreditBasis::NetAfterSettledCredits,
    ] {
        let mut input = basis("4", "3");
        input.owner_decisions.supplier_credits = choice;
        verified(&mut route_mut(&mut input).supplier).settled_net_unit_rate =
            Some("4.0000000000001".into());
        assert_eq!(evaluate(&input, now()), Err(PolicyError::InvalidEvidence));
        // An equal net rate is valid: max(4, 3) * 23/20 / 1M = 4,600,000 pico.
        verified(&mut route_mut(&mut input).supplier).settled_net_unit_rate = Some("4".into());
        assert_eq!(
            evaluate(&input, now()).unwrap().retail_unit_rate_pico,
            Some(4_600_000)
        );
    }
}

#[test]
fn all_comparability_dimensions_and_invalid_units_refuse() {
    for index in 0..9 {
        let mut input = basis("2", "3");
        let market = &mut route_mut(&mut input).market.comparability;
        match index {
            0 => market.provider_product = "other".into(),
            1 => market.canonical_model_or_resource = "other".into(),
            2 => market.unit = CanonicalUnit::Request,
            3 => market.processing_tier = "fast".into(),
            4 => market.context_bracket = "long".into(),
            5 => market.cache_retention = "1h".into(),
            6 => market.modality = "audio".into(),
            7 => market.region_scope = "us".into(),
            _ => market.schedule_window = "promo".into(),
        }
        if index == 2 {
            let result = evaluate(&input, now()).unwrap();
            assert_eq!(result.state, CostBasisPolicyState::UnsupportedUnit);
            assert_eq!(result.retail_unit_rate_pico, None);
            assert_eq!(result.publish, PublishDisposition::Blocked);
        } else {
            assert_eq!(evaluate(&input, now()), Err(PolicyError::Incomparable));
        }
    }
    for source in [
        SourceUnit::Unsupported {
            description: "SMS segment".into(),
        },
        SourceUnit::VcpuHour,
        SourceUnit::Canonical {
            unit: CanonicalUnit::Token,
            quantity: 0,
        },
        SourceUnit::Canonical {
            unit: CanonicalUnit::Request,
            quantity: 1,
        },
        SourceUnit::GibHour {
            target: CanonicalUnit::Token,
        },
    ] {
        let mut input = basis("2", "3");
        verified(&mut route_mut(&mut input).supplier).source_unit = source;
        let result = evaluate(&input, now()).unwrap();
        assert_eq!(result.state, CostBasisPolicyState::UnsupportedUnit);
        assert_eq!(result.retail_unit_rate_pico, None);
        assert_eq!(result.publish, PublishDisposition::Blocked);
    }
}

#[test]
fn prior_retail_task_totals_and_wrong_side_sources_cannot_compound_markup() {
    for source in [
        EvidenceSourceKind::PriorNyxidRetail,
        EvidenceSourceKind::HistoricTaskTotal,
        EvidenceSourceKind::OfficialPublicMarketList,
    ] {
        let mut input = basis("2", "3");
        verified(&mut route_mut(&mut input).supplier).source_kind = source;
        assert_eq!(evaluate(&input, now()), Err(PolicyError::InvalidSourceKind));
    }
    let mut input = basis("2", "3");
    verified(&mut route_mut(&mut input).market).source_kind =
        EvidenceSourceKind::SupplierInvoiceNormalized;
    assert_eq!(evaluate(&input, now()), Err(PolicyError::InvalidSourceKind));
    verified(&mut route_mut(&mut input).market).source_kind =
        EvidenceSourceKind::OfficialPublicMarketList;
    verified(&mut route_mut(&mut input).market).verified_at = now() + TimeDelta::seconds(1);
    assert_eq!(evaluate(&input, now()), Err(PolicyError::InvalidEvidence));
}

#[test]
fn explicit_route_choice_controls_maximum_and_fallback_eligibility() {
    let mut input = basis("2", "3");
    let mut regional = RouteBasis {
        supplier: evidence(true, "4"),
        market: evidence(false, "3.3"),
    };
    regional.supplier.comparability.region_scope = "us".into();
    regional.market.comparability.region_scope = "us".into();
    routes_mut(&mut input).insert("r2".into(), regional);
    let restricted = evaluate(&input, now()).unwrap();
    assert_eq!(restricted.retail_unit_rate_pico, Some(3_450_000));
    assert_eq!(restricted.eligible_routes, vec!["r1"]);
    input.owner_decisions.route_basis = RouteBasisPolicy::MaximumEnabledRoutes;
    let maximum = evaluate(&input, now()).unwrap();
    // Route r2 supplier 4 is the largest comparable native rate: 4*1.15/1M.
    assert_eq!(maximum.retail_unit_rate_pico, Some(4_600_000));
    assert_eq!(maximum.eligible_routes, vec!["r1", "r2"]);
    routes_mut(&mut input)
        .get_mut("r2")
        .unwrap()
        .market
        .comparability
        .processing_tier = "fast".into();
    assert_eq!(evaluate(&input, now()), Err(PolicyError::Incomparable));
    let regional = routes_mut(&mut input).get_mut("r2").unwrap();
    regional.market.comparability.processing_tier = "standard".into();
    regional.market.comparability.unit = CanonicalUnit::Request;
    regional.supplier.comparability.unit = CanonicalUnit::Request;
    let result = evaluate(&input, now()).unwrap();
    assert_eq!(result.state, CostBasisPolicyState::UnsupportedUnit);
    assert_eq!(result.retail_unit_rate_pico, None);
    routes_mut(&mut input).clear();
    assert_eq!(
        evaluate(&input, now()).unwrap().state,
        CostBasisPolicyState::MissingEvidence
    );
}

#[test]
fn restricted_routes_include_all_matching_fallbacks_and_price_their_maximum() {
    for different_dimension in ["provider", "region", "tier"] {
        let mut input = basis("2", "3");
        routes_mut(&mut input).insert(
            "r2".into(),
            RouteBasis {
                supplier: evidence(true, "4"),
                market: evidence(false, "3"),
            },
        );
        let mut different = RouteBasis {
            supplier: evidence(true, "100"),
            market: evidence(false, "100"),
        };
        for item in [&mut different.supplier, &mut different.market] {
            match different_dimension {
                "provider" => item.comparability.provider_product = "other-provider".into(),
                "region" => item.comparability.region_scope = "us".into(),
                _ => item.comparability.processing_tier = "fast".into(),
            }
        }
        routes_mut(&mut input).insert("r3".into(), different);
        let result = evaluate(&input, now()).unwrap();
        // Matching r2 costs 4/1M: 4 * 23/20 / 1M = 4,600,000 pico.
        // r3 costs 100/1M but cannot serve this provider/region/tier contract.
        assert_eq!(result.retail_unit_rate_pico, Some(4_600_000));
        assert_eq!(result.eligible_routes, vec!["r1", "r2"]);
    }
}

#[test]
fn maximum_route_basis_cannot_hide_an_unverified_or_stale_fallback() {
    let mut input = basis("2", "3");
    input.owner_decisions.route_basis = RouteBasisPolicy::MaximumEnabledRoutes;
    let mut fallback = RouteBasis {
        supplier: evidence(true, "4"),
        market: evidence(false, "3"),
    };
    unverify(&mut fallback.supplier);
    routes_mut(&mut input).insert("r2".into(), fallback);
    assert_eq!(
        evaluate(&input, now()).unwrap().publish,
        PublishDisposition::Blocked
    );
    assert_eq!(
        evaluate(&input, now()).unwrap().state,
        CostBasisPolicyState::MarketOnlySupplierUnverified
    );
    unverify(&mut routes_mut(&mut input).get_mut("r2").unwrap().market);
    assert_eq!(
        evaluate(&input, now()).unwrap().state,
        CostBasisPolicyState::MissingEvidence
    );
    routes_mut(&mut input).get_mut("r2").unwrap().supplier = evidence(true, "4");
    routes_mut(&mut input).get_mut("r2").unwrap().market = evidence(false, "3");
    verified(&mut routes_mut(&mut input).get_mut("r2").unwrap().supplier).observed_at -=
        TimeDelta::seconds(121);
    assert_eq!(
        evaluate(&input, now()).unwrap().state,
        CostBasisPolicyState::StaleEvidence
    );
    // A matching fallback remains eligible and must retain its stale refusal.
    input.owner_decisions.route_basis = RouteBasisPolicy::RestrictToMatchingRoute;
    assert_eq!(
        evaluate(&input, now()).unwrap().state,
        CostBasisPolicyState::StaleEvidence
    );
    // A different region excludes the route from this restricted contract.
    let fallback = routes_mut(&mut input).get_mut("r2").unwrap();
    fallback.supplier.comparability.region_scope = "us".into();
    fallback.market.comparability.region_scope = "us".into();
    assert_eq!(
        evaluate(&input, now()).unwrap().publish,
        PublishDisposition::Allowed
    );
}

#[test]
fn fixed_free_and_unsupported_are_explicit_policies() {
    let mut input = basis("2", "3");
    input.rule = PricingRule::ExplicitFixedRetail {
        credits_per_unit: "0.25".into(),
        reason: "documented flat fee".into(),
    };
    let result = evaluate(&input, now()).unwrap();
    assert_eq!(result.state, CostBasisPolicyState::ExplicitFixedRetail);
    assert_eq!(result.retail_unit_rate_pico, Some(250_000_000_000)); // no 15% on fixed retail
    input.rule = PricingRule::ExplicitFreeOrExempt {
        reason: "orchestration wrapper".into(),
    };
    let result = evaluate(&input, now()).unwrap();
    assert_eq!(result.state, CostBasisPolicyState::ExplicitFreeOrExempt);
    assert_eq!(result.retail_unit_rate_pico, Some(0));
    for (state, expected) in [
        (
            UnsupportedPolicyState::UnsupportedUnit,
            CostBasisPolicyState::UnsupportedUnit,
        ),
        (
            UnsupportedPolicyState::UnsupportedLagoAuthored,
            CostBasisPolicyState::UnsupportedLagoAuthored,
        ),
        (
            UnsupportedPolicyState::BlockedProfileContract,
            CostBasisPolicyState::BlockedProfileContract,
        ),
    ] {
        input.rule = PricingRule::Unsupported {
            state,
            reason: "documented refusal".into(),
        };
        let result = evaluate(&input, now()).unwrap();
        assert_eq!(result.state, expected);
        assert_eq!(result.retail_unit_rate_pico, None);
        assert_eq!(result.live, LiveDisposition::SurfaceOnly);
    }
    input.rule = PricingRule::ExplicitFreeOrExempt { reason: "".into() };
    assert_eq!(evaluate(&input, now()), Err(PolicyError::InvalidEvidence));
}

fn assert_surface_only(result: PolicyEvaluation, state: CostBasisPolicyState) {
    assert_eq!(result.state, state);
    assert_eq!(result.publish, PublishDisposition::Blocked);
    assert_eq!(result.live, LiveDisposition::SurfaceOnly);
    assert_eq!(result.retail_unit_rate_pico, None);
}

#[test]
fn missing_evidence_surfaces_existing_legacy_lanes() {
    let mut input = basis("2", "3");
    unverify(&mut route_mut(&mut input).supplier);
    unverify(&mut route_mut(&mut input).market);
    assert_surface_only(
        evaluate(&input, now()).unwrap(),
        CostBasisPolicyState::MissingEvidence,
    );
}

#[test]
fn unsupported_units_surface_existing_legacy_lanes() {
    let mut input = basis("2", "3");
    verified(&mut route_mut(&mut input).supplier).source_unit = SourceUnit::Unsupported {
        description: "unadapted supplier unit".into(),
    };
    assert_surface_only(
        evaluate(&input, now()).unwrap(),
        CostBasisPolicyState::UnsupportedUnit,
    );
}

#[test]
fn unsupported_lago_prices_surface_existing_legacy_lanes() {
    let mut input = basis("2", "3");
    input.rule = PricingRule::Unsupported {
        state: UnsupportedPolicyState::UnsupportedLagoAuthored,
        reason: "legacy price authored in Lago".into(),
    };
    assert_surface_only(
        evaluate(&input, now()).unwrap(),
        CostBasisPolicyState::UnsupportedLagoAuthored,
    );
}

#[test]
fn blocked_profile_contracts_surface_existing_legacy_lanes() {
    let mut input = basis("2", "3");
    input.rule = PricingRule::Unsupported {
        state: UnsupportedPolicyState::BlockedProfileContract,
        reason: "profile has no cost-based authoring contract".into(),
    };
    assert_surface_only(
        evaluate(&input, now()).unwrap(),
        CostBasisPolicyState::BlockedProfileContract,
    );
}

#[test]
fn fixed_retail_requires_a_positive_exact_price_at_existing_precision() {
    let mut input = basis("2", "3");
    for raw in [
        "0.0000000000004",
        "0.0000000000015",
        "0.2500000000000",
        "1.0000000000001",
        "",
        "not-a-price",
    ] {
        input.rule = PricingRule::ExplicitFixedRetail {
            credits_per_unit: raw.into(),
            reason: "documented fixed fee".into(),
        };
        assert_eq!(
            evaluate(&input, now()),
            Err(PolicyError::InvalidDecimal),
            "{raw}"
        );
    }
    for (raw, error) in [
        ("0", PolicyError::MissingEvidence),
        ("1000000.000000000001", PolicyError::PriceOutOfRange),
    ] {
        input.rule = PricingRule::ExplicitFixedRetail {
            credits_per_unit: raw.into(),
            reason: "documented fixed fee".into(),
        };
        assert_eq!(evaluate(&input, now()), Err(error), "{raw}");
    }
    for (raw, pico) in [
        ("0.000000000001", 1),
        ("1000000", 1_000_000_000_000_000_000),
    ] {
        input.rule = PricingRule::ExplicitFixedRetail {
            credits_per_unit: raw.into(),
            reason: "documented fixed fee".into(),
        };
        assert_eq!(
            evaluate(&input, now()).unwrap().retail_unit_rate_pico,
            Some(pico)
        );
    }
}

#[test]
fn evaluation_and_bson_copy_share_millisecond_freshness_boundaries() {
    for bound_kind in ["ttl", "promo", "fx"] {
        let mut input = basis("2", "3");
        let route = route_mut(&mut input);
        for item in [&mut route.supplier, &mut route.market] {
            let metadata = verified(item);
            metadata.observed_at += TimeDelta::microseconds(900);
            metadata.verified_at += TimeDelta::microseconds(900);
        }
        let bound = match bound_kind {
            "promo" => {
                verified(&mut route_mut(&mut input).market).valid_until =
                    Some(now() + TimeDelta::seconds(2) + TimeDelta::microseconds(900));
                now() + TimeDelta::seconds(2) - TimeDelta::milliseconds(1)
            }
            "fx" => {
                let metadata = verified(&mut route_mut(&mut input).supplier);
                metadata.original_currency = "EUR".into();
                metadata.fx = Some(FxEvidence {
                    rate_to_usd: "1.1".into(),
                    source: "verified-fx".into(),
                    observed_at: now() + TimeDelta::microseconds(900),
                });
                now() + TimeDelta::seconds(30)
            }
            _ => now() + TimeDelta::seconds(60),
        };
        let stored: PricingBasis = bson::from_slice(&bson::to_vec(&input).unwrap()).unwrap();
        assert_eq!(basis_sha256(&input), basis_sha256(&stored));
        for instant in [
            now() + TimeDelta::microseconds(100),
            bound,
            bound + TimeDelta::microseconds(500),
        ] {
            let result = evaluate(&input, instant).unwrap();
            assert_eq!(result, evaluate(&stored, instant).unwrap(), "{bound_kind}");
            assert_eq!(result.publish, PublishDisposition::Allowed);
            assert_eq!(result.stale_after, Some(bound));
        }
        let expired = bound + TimeDelta::milliseconds(1);
        assert_eq!(evaluate(&input, expired), evaluate(&stored, expired));
        assert_eq!(
            evaluate(&input, expired).unwrap().state,
            CostBasisPolicyState::StaleEvidence
        );
    }
}

#[test]
fn quoted_basis_references_use_the_shared_markup() {
    let input = basis("2", "3");
    let reference =
        basis_digest_ref(&input, now(), "basis-1".into(), now(), "a".repeat(64)).unwrap();
    assert_eq!(reference.markup_bps, MARKUP_BPS);
    // max(2,3) / 1M * (1 + 1500/10000) = 3,450,000 pico/token.
    assert_eq!(
        evaluate(&input, now()).unwrap().retail_unit_rate_pico,
        Some(3_450_000)
    );
    assert_eq!(reference.basis_sha256, basis_sha256(&input).unwrap());
}

#[test]
fn delivered_tier_choices_never_silently_upgrade_or_fetch_a_new_rate() {
    use DeliveredTierRelation::*;
    for policy in [
        DeliveredTierPolicy::PendingReview,
        DeliveredTierPolicy::SettleVerifiedDowngrade,
    ] {
        assert_eq!(
            delivered_tier_settlement(policy, Matched, 100, None),
            TierSettlement::AdmittedRate
        );
        for relation in [Upgrade, Unknown] {
            assert_eq!(
                delivered_tier_settlement(policy, relation, 100, Some(50)),
                TierSettlement::PendingReview
            );
        }
    }
    assert_eq!(
        delivered_tier_settlement(
            DeliveredTierPolicy::PendingReview,
            VerifiedDowngrade,
            100,
            Some(50)
        ),
        TierSettlement::PendingReview
    );
    assert_eq!(
        delivered_tier_settlement(
            DeliveredTierPolicy::SettleVerifiedDowngrade,
            VerifiedDowngrade,
            100,
            Some(50)
        ),
        TierSettlement::CoFrozenLowerRate(50)
    );
    for lower in [None, Some(-1), Some(101)] {
        assert_eq!(
            delivered_tier_settlement(
                DeliveredTierPolicy::SettleVerifiedDowngrade,
                VerifiedDowngrade,
                100,
                lower
            ),
            TierSettlement::PendingReview
        );
    }
}

#[test]
fn brackets_use_route_scoped_gt_gte_and_exact_counter_expression() {
    let mut bracket = ContextBracketDef {
        bracket_id: "long".into(),
        provider_route_scope: "anthropic-direct".into(),
        counter_expr: BTreeSet::from([
            TokenCounter::Input,
            TokenCounter::CacheRead,
            TokenCounter::CacheWrite,
        ]),
        operator: BracketOperator::Gt,
        threshold_tokens: 100_000,
    };
    let mut counts = BTreeMap::from([
        (TokenCounter::Input, 70_000),
        (TokenCounter::CacheRead, 20_000),
        (TokenCounter::CacheWrite, 10_000),
    ]);
    assert_eq!(
        bracket_matches(&bracket, "anthropic-direct", &counts),
        Ok(false)
    );
    bracket.operator = BracketOperator::Gte;
    assert_eq!(
        bracket_matches(&bracket, "anthropic-direct", &counts),
        Ok(true)
    );
    bracket.operator = BracketOperator::Gt;
    counts.insert(TokenCounter::Input, 70_001);
    assert_eq!(
        bracket_matches(&bracket, "anthropic-direct", &counts),
        Ok(true)
    );
    counts.insert(TokenCounter::Input, 69_999);
    assert_eq!(
        bracket_matches(&bracket, "anthropic-direct", &counts),
        Ok(false)
    );
    assert_eq!(
        bracket_matches(&bracket, "vertex-partner", &counts),
        Err(PolicyError::InvalidBracket)
    );
    counts.remove(&TokenCounter::CacheRead);
    assert_eq!(
        bracket_matches(&bracket, "anthropic-direct", &counts),
        Err(PolicyError::InvalidCounters)
    );
    counts.insert(TokenCounter::CacheRead, u64::MAX);
    assert_eq!(
        bracket_matches(&bracket, "anthropic-direct", &counts),
        Err(PolicyError::InvalidCounters)
    );
    // The Gemini route counts only promptTokenCount; other counters cannot leak in.
    bracket.provider_route_scope = "vertex-gemini".into();
    bracket.counter_expr = BTreeSet::from([TokenCounter::PromptTokenCount]);
    bracket.threshold_tokens = 200_000;
    for (count, expected) in [(199_999, false), (200_000, false), (200_001, true)] {
        counts.insert(TokenCounter::PromptTokenCount, count);
        assert_eq!(
            bracket_matches(&bracket, "vertex-gemini", &counts),
            Ok(expected)
        );
    }
}

fn calendar() -> DeepSeekCalendar {
    DeepSeekCalendar {
        timezone: "UTC".into(),
        holiday_calendar_id: "caller-supplied-cn-calendar".into(),
        weekday_peak_windows: vec![
            UtcMinuteWindow {
                start_minute: 60,
                end_minute_exclusive: 240,
            },
            UtcMinuteWindow {
                start_minute: 360,
                end_minute_exclusive: 600,
            },
        ],
        public_holidays: BTreeSet::from(["2026-10-01".parse().unwrap()]),
        valid_from: at("2026-01-01T00:00:00Z"),
        valid_through: at("2027-01-01T00:00:00Z"),
    }
}

#[test]
fn deepseek_utc_windows_weekends_holidays_and_calendar_expiry() {
    use DeepSeekWindow::*;
    let mut calendar = calendar();
    for (clock, expected) in [
        ("00:59:59", OffPeak),
        ("01:00:00", Peak),
        ("03:59:59", Peak),
        ("04:00:00", OffPeak),
        ("05:59:59", OffPeak),
        ("06:00:00", Peak),
        ("09:59:59", Peak),
        ("10:00:00", OffPeak),
    ] {
        assert_eq!(
            deepseek_window(&calendar, at(&format!("2026-12-03T{clock}Z"))),
            Ok(expected)
        );
    }
    assert_eq!(
        deepseek_window(&calendar, at("2026-12-05T02:00:00Z")),
        Ok(OffPeak)
    ); // Saturday
    assert_eq!(
        deepseek_window(&calendar, at("2026-12-06T07:00:00Z")),
        Ok(OffPeak)
    ); // Sunday
    assert_eq!(
        deepseek_window(&calendar, at("2026-10-01T02:00:00Z")),
        Ok(OffPeak)
    ); // supplied holiday
    assert_eq!(
        deepseek_window(&calendar, at("2026-12-31T23:59:59Z")),
        Ok(OffPeak)
    );
    assert_eq!(
        deepseek_window(&calendar, at("2027-01-01T00:00:00Z")),
        Err(PolicyError::UncoveredSchedule)
    );
    assert_eq!(
        deepseek_window(&calendar, calendar.valid_from - TimeDelta::seconds(1)),
        Err(PolicyError::UncoveredSchedule)
    );
    calendar.timezone = "Asia/Shanghai".into();
    assert_eq!(
        deepseek_window(&calendar, now()),
        Err(PolicyError::InvalidSchedule)
    );
    calendar.timezone = "UTC".into();
    calendar.weekday_peak_windows[1].start_minute = 120;
    assert_eq!(
        deepseek_window(&calendar, now()),
        Err(PolicyError::InvalidSchedule)
    );
}

#[test]
fn dated_promos_switch_at_the_utc_instant_and_refuse_gaps_overlap_and_dst_ambiguity() {
    // 2027-03-01 00:00 in Los Angeles is 08:00 UTC (PST, before DST).
    let cutover = utc_cutover(
        "2027-03-01T00:00:00".parse().unwrap(),
        "America/Los_Angeles",
    )
    .unwrap();
    assert_eq!(cutover, at("2027-03-01T08:00:00Z"));
    let mut windows = vec![
        EffectiveWindow {
            selector: "promo".into(),
            start_at: at("2026-12-01T00:00:00Z"),
            end_at_exclusive: cutover,
        },
        EffectiveWindow {
            selector: "standard".into(),
            start_at: cutover,
            end_at_exclusive: at("2028-01-01T00:00:00Z"),
        },
    ];
    for (instant, expected) in [
        (cutover - TimeDelta::seconds(1), "promo"),
        (cutover, "standard"),
        (cutover + TimeDelta::seconds(1), "standard"),
    ] {
        assert_eq!(effective_window(&windows, instant), Ok(expected));
    }
    // Additional supplied UTC promo dates: no embedded product cutover constants.
    for raw in ["2027-01-01T00:00:00Z", "2027-01-12T00:00:00Z"] {
        let date = at(raw);
        windows[0].end_at_exclusive = date;
        windows[1].start_at = date;
        assert_eq!(
            effective_window(&windows, date - TimeDelta::milliseconds(1)),
            Ok("promo")
        );
        assert_eq!(effective_window(&windows, date), Ok("standard"));
    }
    windows[1].start_at += TimeDelta::seconds(1);
    assert_eq!(
        effective_window(&windows, windows[0].end_at_exclusive),
        Err(PolicyError::UncoveredSchedule)
    );
    windows[1].start_at = windows[0].end_at_exclusive - TimeDelta::seconds(1);
    assert_eq!(
        effective_window(&windows, now()),
        Err(PolicyError::InvalidSchedule)
    );
    assert_eq!(
        utc_cutover(
            "2027-03-14T02:30:00".parse().unwrap(),
            "America/Los_Angeles"
        ),
        Err(PolicyError::InvalidSchedule)
    );
    assert_eq!(
        utc_cutover(
            "2027-11-07T01:30:00".parse().unwrap(),
            "America/Los_Angeles"
        ),
        Err(PolicyError::InvalidSchedule)
    );
}

#[test]
fn basis_digest_is_stable_sorted_and_binds_evidence_and_owner_choices() {
    let original = basis("2", "3");
    let digest = basis_sha256(&original).unwrap();
    // Independent BSON fixture encoding (1,697 bytes), hashed with Python's
    // hashlib plus the v1 domain separator, pins field order and BSON types.
    assert_eq!(
        digest,
        "8e673c069ce24a332940719ce7beee843911107d6e93bc692e0028c78a1cade6"
    );
    assert_eq!(digest.len(), 64);
    assert!(
        digest
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
    assert_eq!(digest, basis_sha256(&original.clone()).unwrap());
    let restored: PricingBasis = bson::from_slice(&bson::to_vec(&original).unwrap()).unwrap();
    assert_eq!(digest, basis_sha256(&restored).unwrap());
    let mut first = original.clone();
    let mut second = original.clone();
    verified(&mut route_mut(&mut first).supplier).multipliers =
        BTreeMap::from([("tier".into(), "2".into()), ("cache".into(), "0.1".into())]);
    verified(&mut route_mut(&mut second).supplier).multipliers =
        BTreeMap::from([("cache".into(), "0.1".into()), ("tier".into(), "2".into())]);
    assert_eq!(basis_sha256(&first), basis_sha256(&second));
    for change in 0..10 {
        let mut altered = original.clone();
        match change {
            0 => verified(&mut route_mut(&mut altered).supplier).original_unit_rate = "2.1".into(),
            1 => {
                altered.owner_decisions.unverified_publish =
                    UnverifiedPublishPolicy::AllowWithAcknowledgement
            }
            2 => altered.owner_decisions.stale_live = StaleLivePolicy::FlagAndAdmit,
            3 => {
                altered.owner_decisions.supplier_credits =
                    SupplierCreditBasis::NetAfterSettledCredits
            }
            4 => altered.owner_decisions.route_basis = RouteBasisPolicy::MaximumEnabledRoutes,
            5 => {
                altered.owner_decisions.delivered_tier =
                    DeliveredTierPolicy::SettleVerifiedDowngrade
            }
            6 => altered.freshness.supplier_ttl_seconds += 1,
            7 => altered.acknowledgements.supplier = true,
            8 => {
                verified(&mut route_mut(&mut altered).market).source_reference =
                    "other-source".into()
            }
            _ => verified(&mut route_mut(&mut altered).market).observed_at -= TimeDelta::seconds(1),
        }
        assert_ne!(digest, basis_sha256(&altered).unwrap(), "change {change}");
    }
}

#[test]
fn bson_round_trips_preserve_native_dates_optional_dates_records_and_enums() {
    let mut input = basis("2", "3");
    verified(&mut route_mut(&mut input).supplier).valid_until =
        Some(now() + TimeDelta::seconds(30));
    let record = PricingBasisRecord {
        basis_id: "basis-1".into(),
        target_kind: "model_tariff".into(),
        target_id: "tariff-1".into(),
        revision: 1,
        lago_metric_codes: vec!["immutable-code".into()],
        basis_sha256: basis_sha256(&input).unwrap(),
        pricing_basis: input,
        created_at: now(),
        audit_event_id: "audit-1".into(),
    };
    let document = bson::to_document(&record).unwrap();
    assert_eq!(document.get_str("_id").unwrap(), "basis-1");
    assert!(document.get_datetime("created_at").is_ok());
    let supplier = document
        .get_document("pricing_basis")
        .unwrap()
        .get_document("rule")
        .unwrap()
        .get_document("routes")
        .unwrap()
        .get_document("r1")
        .unwrap()
        .get_document("supplier")
        .unwrap()
        .get_document("evidence")
        .unwrap()
        .get_document("evidence")
        .unwrap();
    for field in ["observed_at", "verified_at", "valid_until"] {
        assert!(supplier.get_datetime(field).is_ok());
    }
    assert_eq!(
        bson::from_document::<PricingBasisRecord>(document).unwrap(),
        record
    );
    for stale_after in [
        None,
        Some(now() + TimeDelta::seconds(30) - TimeDelta::milliseconds(1)),
    ] {
        let mut input = record.pricing_basis.clone();
        if stale_after.is_none() {
            input.rule = PricingRule::ExplicitFreeOrExempt {
                reason: "documented exemption".into(),
            };
        }
        let reference =
            basis_digest_ref(&input, now(), "basis-1".into(), now(), "a".repeat(64)).unwrap();
        assert_eq!(reference.stale_after, stale_after);
        assert_eq!(
            reference.markup_bps,
            if stale_after.is_some() { MARKUP_BPS } else { 0 }
        );
        assert_eq!(
            bson::from_slice::<BasisDigestRef>(&bson::to_vec(&reference).unwrap()).unwrap(),
            reference
        );
    }
    let calendar = calendar();
    let document = bson::to_document(&calendar).unwrap();
    assert!(document.get_datetime("valid_through").is_ok());
    assert_eq!(
        bson::from_document::<DeepSeekCalendar>(document).unwrap(),
        calendar
    );
    // Missing owner decisions may never acquire serde defaults on a stored basis.
    let mut document = bson::to_document(&record.pricing_basis).unwrap();
    document
        .get_document_mut("owner_decisions")
        .unwrap()
        .remove("stale_live");
    assert!(bson::from_document::<PricingBasis>(document).is_err());
}

#[test]
fn overlay_matches_pr1_for_default_fixture() {
    let input = basis("2", "3");
    let governance = fixture_local_governance_overlay();
    let overlay = PricingPolicyOverlay {
        lane: PolicyLane::PlatformKey,
        component_key: None,
        directive: None,
        platform_default_bps: MARKUP_BPS,
        policy_floor_bps: MARKUP_BPS,
        acknowledgements: OverrideAcknowledgements {
            below_policy: false,
            below_cost: false,
            no_expiry: true,
        },
    };
    assert_eq!(
        evaluate_with_overlay(&input, &overlay, &governance, now())
            .unwrap()
            .policy,
        evaluate(&input, now()).unwrap()
    );
    // Independently encoded BSON: 165 bytes, u16 fields are Int32. Python
    // hashlib hashes the new domain, original 8e673c06... basis hex, NUL,
    // and this overlay document. Procurement evidence encoding is unchanged.
    assert_eq!(
        overlay_sha256(&basis_sha256(&input).unwrap(), &overlay).unwrap(),
        "09f7306a098df26c9c031611e16caf3f36b38c547240ec13569ac4f95f28d575"
    );
}

// Non-production local fixture: the bounds exercise a local policy case only.
fn fixture_local_governance_overlay() -> OverrideGovernancePolicy {
    OverrideGovernancePolicy {
        min_markup_bps: 0,
        max_markup_bps: 5000,
        default_markup_governance: DefaultMarkupGovernance::SinglePlatformAdmin,
        policy_floor_mode: PolicyFloorMode::TracksPlatformDefault,
        below_floor_governance: BelowFloorGovernance::AdminWithAckAndBelowCostAck,
        expiry_requirement: ExpiryRequirement::OptionalWithExplicitNoExpiry,
        expiry_behavior: OverrideExpiryBehavior::FallbackToParent,
        override_vs_explicit_offering:
            OverrideVsExplicitOfferingPolicy::OverrideReplacesExplicitOffering,
        apply_scope_coverage_mode: ApplyScopeCoverageMode::SnapshotWithExplicitExtend,
    }
}

#[test]
fn overlay_fails_closed_for_fixed_free_and_unsupported_rules() {
    let mut input = basis("2", "3");
    let g = fixture_local_governance_overlay();
    for rule in [
        PricingRule::ExplicitFixedRetail {
            credits_per_unit: "1".into(),
            reason: "fixed".into(),
        },
        PricingRule::ExplicitFreeOrExempt {
            reason: "free".into(),
        },
        PricingRule::Unsupported {
            state: UnsupportedPolicyState::UnsupportedUnit,
            reason: "unsupported".into(),
        },
    ] {
        input.rule = rule;
        let overlay = PricingPolicyOverlay {
            lane: PolicyLane::PlatformKey,
            component_key: None,
            directive: Some(PricingDirective::MarkupBps {
                markup_bps: 1200,
                reason: "r".into(),
                approval_ref: None,
            }),
            platform_default_bps: 1500,
            policy_floor_bps: 1500,
            acknowledgements: OverrideAcknowledgements {
                below_policy: true,
                below_cost: true,
                no_expiry: true,
            },
        };
        assert!(matches!(
            evaluate_with_overlay(&input, &overlay, &g, now()),
            Err(PolicyError::IneligibleOverride)
        ));
    }
}

#[test]
fn overlay_equivalence_matrix_preserves_pr1_states_errors_and_normalization() {
    let governance = fixture_local_governance_overlay();
    let overlay = PricingPolicyOverlay {
        lane: PolicyLane::PlatformKey,
        component_key: None,
        directive: None,
        platform_default_bps: MARKUP_BPS,
        policy_floor_bps: MARKUP_BPS,
        acknowledgements: OverrideAcknowledgements {
            below_policy: true,
            below_cost: true,
            no_expiry: true,
        },
    };
    for case in 0..24 {
        let mut input = basis("2", "3");
        let mut instant = now();
        match case {
            0 => input = basis("3", "2"),
            1 => input = basis("2", "2"),
            2 => unverify(&mut route_mut(&mut input).supplier),
            3 => unverify(&mut route_mut(&mut input).market),
            4 => {
                unverify(&mut route_mut(&mut input).supplier);
                unverify(&mut route_mut(&mut input).market);
            }
            5 => verified(&mut route_mut(&mut input).supplier).original_unit_rate = "0".into(),
            6 => {
                verified(&mut route_mut(&mut input).supplier).source_kind =
                    EvidenceSourceKind::PriorNyxidRetail
            }
            7 => instant += TimeDelta::seconds(61),
            8 => {
                verified(&mut route_mut(&mut input).market).valid_until =
                    Some(now() + TimeDelta::seconds(1));
                instant += TimeDelta::seconds(1);
            }
            9 => {
                verified(&mut route_mut(&mut input).supplier).source_unit =
                    SourceUnit::Unsupported {
                        description: "unit".into(),
                    }
            }
            10 => {
                input.rule = PricingRule::ExplicitFixedRetail {
                    credits_per_unit: "0.25".into(),
                    reason: "fixed".into(),
                }
            }
            11 => {
                input.rule = PricingRule::ExplicitFreeOrExempt {
                    reason: "free".into(),
                }
            }
            12 => {
                input.rule = PricingRule::Unsupported {
                    state: UnsupportedPolicyState::UnsupportedLagoAuthored,
                    reason: "legacy".into(),
                }
            }
            13 => {
                input.rule = PricingRule::Unsupported {
                    state: UnsupportedPolicyState::BlockedProfileContract,
                    reason: "profile".into(),
                }
            }
            14 => {
                let supplier = verified(&mut route_mut(&mut input).supplier);
                supplier.original_currency = "EUR".into();
                supplier.fx = Some(FxEvidence {
                    rate_to_usd: "1.1".into(),
                    source: "fx".into(),
                    observed_at: now(),
                });
            }
            15 => {
                let route = route_mut(&mut input);
                for item in [&mut route.supplier, &mut route.market] {
                    verified(item).multipliers.insert("tier".into(), "2".into());
                }
            }
            16 => {
                let route = route_mut(&mut input);
                for item in [&mut route.supplier, &mut route.market] {
                    item.comparability.unit = CanonicalUnit::McpuSecond;
                    verified(item).source_unit = SourceUnit::VcpuHour;
                }
            }
            17 => {
                let route = route_mut(&mut input);
                for item in [&mut route.supplier, &mut route.market] {
                    item.comparability.unit = CanonicalUnit::MibSecond;
                    verified(item).source_unit = SourceUnit::GibHour {
                        target: CanonicalUnit::MibSecond,
                    };
                }
            }
            18 => {
                input.owner_decisions.unverified_publish =
                    UnverifiedPublishPolicy::AllowWithAcknowledgement;
                input.acknowledgements.supplier = true;
                unverify(&mut route_mut(&mut input).supplier);
            }
            19 => {
                input.owner_decisions.stale_live = StaleLivePolicy::FlagAndAdmit;
                instant += TimeDelta::seconds(121);
            }
            20 => {
                input.owner_decisions.supplier_credits =
                    SupplierCreditBasis::NetAfterSettledCredits;
                verified(&mut route_mut(&mut input).supplier).settled_net_unit_rate =
                    Some("1".into());
            }
            21 => input = basis("0.00000045", "0.0000004"),
            22 => input = basis("1000000000000", "2"),
            _ => route_mut(&mut input).market.comparability.modality = "audio".into(),
        }
        assert_eq!(
            evaluate_with_overlay(&input, &overlay, &governance, instant).map(|r| r.policy),
            evaluate(&input, instant),
            "fixture case {case}"
        );
    }
}
