#![cfg_attr(not(test), allow(dead_code))]

use super::{override_resolver::*, policy::*};
use crate::models::service_billing::pricing_policy::*;
use chrono::{DateTime, TimeDelta, Utc};
use std::collections::{BTreeMap, BTreeSet};

fn now() -> DateTime<Utc> {
    "2026-12-03T02:00:00Z".parse().unwrap()
}
fn key() -> ComparabilityKey {
    ComparabilityKey {
        provider_product: "direct".into(),
        canonical_model_or_resource: "m".into(),
        unit: CanonicalUnit::Token,
        processing_tier: "standard".into(),
        context_bracket: "short".into(),
        cache_retention: "none".into(),
        modality: "text".into(),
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
                source_reference: "source".into(),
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
fn basis() -> PricingBasis {
    PricingBasis {
        rule: PricingRule::HigherOf {
            routes: BTreeMap::from([(
                "r".into(),
                RouteBasis {
                    supplier: evidence(true, "2"),
                    market: evidence(false, "3"),
                },
            )]),
            selected_route: "r".into(),
        },
        owner_decisions: OwnerDecisions {
            unverified_publish: UnverifiedPublishPolicy::Block,
            stale_live: StaleLivePolicy::Block,
            supplier_credits: SupplierCreditBasis::GrossPreCreditSku,
            route_basis: RouteBasisPolicy::RestrictToMatchingRoute,
            delivered_tier: DeliveredTierPolicy::PendingReview,
        },
        freshness: FreshnessPolicy {
            supplier_ttl_seconds: 60,
            market_ttl_seconds: 60,
            fx_ttl_seconds: 60,
        },
        acknowledgements: UnverifiedAcknowledgements {
            supplier: false,
            market: false,
        },
    }
}
// Non-production local governance fixture; no production policy is selected.
fn fixture_local_governance() -> OverrideGovernancePolicy {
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
fn ack() -> OverrideAcknowledgements {
    OverrideAcknowledgements {
        below_policy: true,
        below_cost: true,
        no_expiry: true,
    }
}
fn overlay(directive: Option<PricingDirective>) -> PricingPolicyOverlay {
    PricingPolicyOverlay {
        lane: PolicyLane::PlatformKey,
        component_key: None,
        directive,
        platform_default_bps: 1500,
        policy_floor_bps: 1500,
        acknowledgements: ack(),
    }
}
fn target() -> OverrideTargetKey {
    OverrideTargetKey::ModelTariff {
        model_id: "12345678-1234-4234-8234-123456789abc".into(),
        lane: PolicyLane::PlatformKey,
        variant_key: "v".into(),
        component_key: None,
    }
}
fn rec(
    id: &str,
    scope: OverrideScopeKind,
    directive: PricingDirective,
    actor: Option<&str>,
    revision: u64,
    effective: DateTime<Utc>,
) -> PricingOverrideRecord {
    PricingOverrideRecord {
        override_revision_id: id.into(),
        revision,
        target: target(),
        scope_kind: scope,
        scope_owner_id: Some("org".into()),
        scope_actor_id: actor.map(str::to_owned),
        directive,
        status: OverrideStatus::Active,
        basis_id: "b".into(),
        batch_id: None,
        batch_revision: None,
        audit_event_id: "a".into(),
        effective_from: effective,
        expires_at: None,
    }
}

#[test]
fn overlay_equivalence_and_single_markup() {
    let b = basis();
    let g = fixture_local_governance();
    let plain = evaluate(&b, now()).unwrap();
    let over = evaluate_with_overlay(&b, &overlay(None), &g, now()).unwrap();
    assert_eq!(over.policy, plain);
    assert_eq!(over.pricing.unwrap().effective_unit_price_pico, 3_450_000);
}
#[test]
fn overlay_directives_and_negotiated_do_not_double_markup() {
    let b = basis();
    let g = fixture_local_governance();
    for (d, e) in [
        (
            Some(PricingDirective::MarkupBps {
                markup_bps: 1200,
                reason: "r".into(),
                approval_ref: None,
            }),
            3_360_000,
        ),
        (
            Some(PricingDirective::MarkupBps {
                markup_bps: 2000,
                reason: "r".into(),
                approval_ref: None,
            }),
            3_600_000,
        ),
        (
            Some(PricingDirective::MarkupBps {
                markup_bps: 0,
                reason: "r".into(),
                approval_ref: None,
            }),
            3_000_000,
        ),
        (
            Some(PricingDirective::NegotiatedUnitRate {
                credits_per_unit: "0.000002".into(),
                reason: "r".into(),
                approval_ref: None,
            }),
            2_000_000,
        ),
    ] {
        let mut selected = overlay(d);
        selected.component_key = Some("input".into());
        let o = evaluate_with_overlay(&b, &selected, &g, now()).unwrap();
        assert_eq!(o.pricing.unwrap().effective_unit_price_pico, e);
    }
}
#[test]
fn overlay_rejects_ineligible_and_below_cost_without_ack() {
    let b = basis();
    let mut g = fixture_local_governance();
    let mut o = overlay(Some(PricingDirective::NegotiatedUnitRate {
        credits_per_unit: "0.000001".into(),
        reason: "r".into(),
        approval_ref: None,
    }));
    o.component_key = Some("input".into());
    o.acknowledgements.below_cost = false;
    assert_eq!(
        evaluate_with_overlay(&b, &o, &g, now()),
        Err(PolicyError::AcknowledgementRequired)
    );
    o.directive = Some(PricingDirective::MarkupBps {
        markup_bps: 5001,
        reason: "r".into(),
        approval_ref: None,
    });
    assert_eq!(
        evaluate_with_overlay(&b, &o, &g, now()),
        Err(PolicyError::InvalidGovernance)
    );
    o.lane = PolicyLane::Byok;
    o.directive = None;
    assert!(evaluate_with_overlay(&b, &o, &g, now()).is_ok());
    g.default_markup_governance = DefaultMarkupGovernance::RequiresApprovalReference;
    assert_eq!(g.validate_live(1500), Err(PolicyError::InvalidGovernance));
}
#[test]
fn overlay_digest_and_carrier_rules() {
    let b = basis();
    let g = fixture_local_governance();
    let o = overlay(None);
    let (r, m) = basis_digest_ref_with_overlay(
        &b,
        &o,
        &g,
        now(),
        "b".into(),
        now(),
        overlay_component_digest(&o, 3_450_000).unwrap(),
        OfferingMarkupSource::PlatformDefault { revision: 0 },
    )
    .unwrap();
    assert_eq!(r.markup_bps, MARKUP_BPS);
    validate_carrier_offering_markup(PolicyLane::PlatformKey, Some(&r), Some(&m)).unwrap();
    verify_offering_markup_digest(&b, &o, &m).unwrap();
    let fixed = BasisDigestRef {
        policy_state: CostBasisPolicyState::ExplicitFixedRetail,
        markup_bps: 0,
        basis_id: "b".into(),
        basis_sha256: "a".repeat(64),
        selected_basis: SelectedBasis::Explicit,
        verified_at: now(),
        stale_after: None,
        components_digest: "a".repeat(64),
    };
    validate_carrier_offering_markup(PolicyLane::PlatformKey, Some(&fixed), None).unwrap();
    assert!(
        validate_carrier_offering_markup(
            PolicyLane::PlatformKey,
            Some(&BasisDigestRef {
                markup_bps: 1200,
                ..r
            }),
            None
        )
        .is_err()
    );
}
#[test]
fn republish_and_superseded_default_rules() {
    let prior = OfferingMarkupRecord {
        markup_bps: 1200,
        markup_source: OfferingMarkupSource::Explicit {
            audit_event_id: "a".into(),
        },
        overlay_digest_sha256: "a".repeat(64),
        basis_id: "b".into(),
    };
    let keep = resolve_republish_offering_markup(
        PolicyLane::PlatformKey,
        CostBasisPolicyState::VerifiedEqual,
        Some(&prior),
        None,
        false,
        2,
        1500,
        "a",
    )
    .unwrap();
    assert_eq!(keep, prior);
    let mut inherit = resolve_republish_offering_markup(
        PolicyLane::PlatformKey,
        CostBasisPolicyState::VerifiedEqual,
        Some(&prior),
        None,
        true,
        2,
        1500,
        "a",
    )
    .unwrap();
    assert!(matches!(
        inherit.markup_source,
        OfferingMarkupSource::PlatformDefault { revision: 2 }
    ));
    inherit.basis_id = "b".into();
    inherit.overlay_digest_sha256 = "a".repeat(64);
    assert!(
        is_superseded_by_default_markup(
            PolicyLane::PlatformKey,
            Some(&BasisDigestRef {
                markup_bps: 1500,
                ..BasisDigestRef {
                    basis_id: "b".into(),
                    basis_sha256: "a".repeat(64),
                    policy_state: CostBasisPolicyState::VerifiedEqual,
                    selected_basis: SelectedBasis::Equal,
                    markup_bps: 1500,
                    verified_at: now(),
                    stale_after: None,
                    components_digest: "a".repeat(64)
                }
            }),
            Some(&inherit),
            3
        )
        .unwrap()
    );
}
#[test]
fn target_key_and_code_are_canonical_dedicated_and_bounded() {
    let t = target();
    assert_eq!(
        t.target_family_key().unwrap(),
        "model:12345678-1234-4234-8234-123456789abc:pk:v"
    );
    assert_eq!(
        t.coverage_key().unwrap(),
        "model:12345678-1234-4234-8234-123456789abc:pk:v:*"
    );
    let code = scoped_override_metric_code(
        &OverrideTargetKey::LegacyServiceSlot {
            service_id: "svc".into(),
            lane: PolicyLane::PlatformKey,
            slot_kind: LegacySlotKind::Operation("foo".into()),
        },
        "slug",
        2,
        "abcdef012345",
    )
    .unwrap();
    assert_eq!(code, "platform_svc_slug_pk_t2_ov_abcdef012345_op_foo");
    assert!(
        scoped_override_metric_code(
            &OverrideTargetKey::LegacyServiceSlot {
                service_id: "svc".into(),
                lane: PolicyLane::Byok,
                slot_kind: LegacySlotKind::Primary
            },
            "slug",
            1,
            "abcdef012345"
        )
        .is_err()
    );
}
#[test]
fn resolver_orders_scopes_ties_zero_and_payer_isolation() {
    let g = fixture_local_governance();
    let t = component_target();
    let mut ctx = ResolutionContext {
        billing_owner_id: "org",
        actor_user_id: "user",
        is_org_channel_guest: false,
        target: &t,
        offering_markup: None,
        admission_utc: now(),
        active_default_bps: 1500,
    };
    let child = rec(
        "child",
        OverrideScopeKind::UserWithinOrg,
        PricingDirective::MarkupBps {
            markup_bps: 0,
            reason: "r".into(),
            approval_ref: None,
        },
        Some("user"),
        1,
        now(),
    );
    let parent = rec(
        "parent",
        OverrideScopeKind::OrgPolicy,
        PricingDirective::MarkupBps {
            markup_bps: 2000,
            reason: "r".into(),
            approval_ref: None,
        },
        None,
        2,
        now(),
    );
    let r = resolve_component(&[parent.clone(), child.clone()], &ctx, &g).unwrap();
    assert_eq!(r.override_revision_id.as_deref(), Some("child"));
    ctx.actor_user_id = "other";
    assert_eq!(
        resolve_component(&[parent], &ctx, &g)
            .unwrap()
            .override_revision_id
            .as_deref(),
        Some("parent")
    );
    ctx.is_org_channel_guest = true;
    assert_eq!(
        resolve_component(&[child], &ctx, &g)
            .unwrap()
            .override_revision_id,
        None
    );
}
#[test]
fn resolver_expiry_fallback_and_fail_closed() {
    let mut g = fixture_local_governance();
    let t = component_target();
    let expired = rec(
        "e",
        OverrideScopeKind::OrgPolicy,
        PricingDirective::MarkupBps {
            markup_bps: 1200,
            reason: "r".into(),
            approval_ref: None,
        },
        None,
        1,
        now() - TimeDelta::seconds(2),
    );
    let mut c = expired.clone();
    c.expires_at = Some(now() - TimeDelta::milliseconds(1));
    let ctx = ResolutionContext {
        billing_owner_id: "org",
        actor_user_id: "org",
        is_org_channel_guest: false,
        target: &t,
        offering_markup: None,
        admission_utc: now(),
        active_default_bps: 1500,
    };
    assert_eq!(
        resolve_component(&[c.clone()], &ctx, &g)
            .unwrap()
            .override_revision_id,
        None
    );
    g.expiry_behavior = OverrideExpiryBehavior::FailClosed;
    assert_eq!(
        resolve_component(&[c], &ctx, &g),
        Err(OverrideError::Expired)
    );
}
#[test]
fn write_guard_checks_overlap_shadow_cma_and_policy_ack() {
    let g = fixture_local_governance();
    let ack = ack();
    let base = rec(
        "x",
        OverrideScopeKind::OrgPolicy,
        PricingDirective::NegotiatedUnitRate {
            credits_per_unit: "0.000002".into(),
            reason: "r".into(),
            approval_ref: None,
        },
        None,
        1,
        now(),
    );
    let child = rec(
        "y",
        OverrideScopeKind::UserWithinOrg,
        PricingDirective::MarkupBps {
            markup_bps: 1200,
            reason: "r".into(),
            approval_ref: None,
        },
        Some("user"),
        1,
        now(),
    );
    let ctx = WritePolicyContext {
        governance: &g,
        active_default_bps: 1500,
        acknowledgements: &ack,
        below_floor: false,
        below_cost: false,
    };
    assert!(matches!(
        validate_override_write(&child, &[base], &ctx, false),
        Err(OverrideError::Conflict(_))
    ));
    let mut c = child.clone();
    c.target = OverrideTargetKey::CmaSandboxCard { metric: None };
    assert!(validate_override_write(&c, &[], &ctx, false).is_err());
}
#[test]
fn fence_ids_are_one_way_and_batch_headroom_boundaries_are_cumulative() {
    assert_ne!(override_write_fence_id("org", "model"), "org");
    assert_eq!(batch_fence_id("b"), batch_fence_id("b"));
    let x = evaluate_installed_charge_headroom(3, 1, 1, 5, 80).unwrap();
    assert!(x.warning && x.allowed && x.remaining == 0);
    assert!(
        !evaluate_installed_charge_headroom(4, 1, 1, 5, 80)
            .unwrap()
            .allowed
    );
}
#[test]
fn batch_plans_share_fence_revisions_and_skip_ineligible() {
    let b = OverrideBatchRecord {
        batch_id: "b".into(),
        batch_revision: 0,
        status: OverrideStatus::Draft,
        scope_kind: OverrideScopeKind::OrgPolicy,
        scope_owner_id: "org".into(),
        scope_actor_id: None,
        directive: PricingDirective::MarkupBps {
            markup_bps: 1200,
            reason: "r".into(),
            approval_ref: None,
        },
        member_override_ids: vec![],
        covered_target_keys: BTreeSet::new(),
        detached_override_ids: vec![],
        detached_target_keys: BTreeSet::new(),
        audit_event_id: "a".into(),
    };
    let offerings = vec![
        BatchOffering {
            override_revision_id: "prospective-1".into(),
            basis_id: "b".into(),
            target: target(),
            lane: PolicyLane::PlatformKey,
            policy_state: Some(CostBasisPolicyState::VerifiedEqual),
            explicit_markup: false,
            required_charge_count: 1,
            existing_same_scope_override: false,
        },
        BatchOffering {
            override_revision_id: "prospective-2".into(),
            basis_id: "b".into(),
            target: OverrideTargetKey::LegacyServiceSlot {
                service_id: "s".into(),
                lane: PolicyLane::Byok,
                slot_kind: LegacySlotKind::Primary,
            },
            lane: PolicyLane::Byok,
            policy_state: Some(CostBasisPolicyState::VerifiedEqual),
            explicit_markup: false,
            required_charge_count: 1,
            existing_same_scope_override: false,
        },
    ];
    let g = fixture_local_governance();
    let a = ack();
    let ctx = BatchPlanningContext {
        effective_from: now(),
        expires_at: None,
        ack_shadow_override: false,
        existing_overrides: &[],
        offerings: &offerings,
        governance: &g,
        active: 3,
        retained: 1,
        cap: 5,
        warn_pct: 80,
        skip_existing: false,
        active_default_bps: 1500,
        acknowledgements: &a,
    };
    let p = plan_apply_scope_create(&b, &ctx).unwrap();
    assert_eq!(p.included.len(), 1);
    assert_eq!(p.skipped.len(), 1);
    assert_eq!(p.fences[0], GLOBAL_CAP_FENCE_ID);
    assert!(p.fences.iter().any(|x| x == &batch_fence_id("b")));
    assert_eq!(plan_individual_member_write("b").0, batch_fence_id("b"));
    assert!(plan_individual_member_write("b").1.is_err());
}
#[test]
fn batch_retired_extend_and_detached_members_refuse() {
    let b = OverrideBatchRecord {
        batch_id: "b".into(),
        batch_revision: 2,
        status: OverrideStatus::Retired,
        scope_kind: OverrideScopeKind::OrgPolicy,
        scope_owner_id: "org".into(),
        scope_actor_id: None,
        directive: PricingDirective::MarkupBps {
            markup_bps: 1200,
            reason: "r".into(),
            approval_ref: None,
        },
        member_override_ids: vec![],
        covered_target_keys: BTreeSet::from([target().coverage_key().unwrap()]),
        detached_override_ids: vec![],
        detached_target_keys: BTreeSet::from([target().coverage_key().unwrap()]),
        audit_event_id: "a".into(),
    };
    let g = fixture_local_governance();
    let a = ack();
    let os = vec![BatchOffering {
        override_revision_id: "prospective-3".into(),
        basis_id: "b".into(),
        target: target(),
        lane: PolicyLane::PlatformKey,
        policy_state: Some(CostBasisPolicyState::VerifiedEqual),
        explicit_markup: false,
        required_charge_count: 1,
        existing_same_scope_override: false,
    }];
    let ctx = BatchPlanningContext {
        effective_from: now(),
        expires_at: None,
        ack_shadow_override: false,
        existing_overrides: &[],
        offerings: &os,
        governance: &g,
        active: 0,
        retained: 0,
        cap: 5,
        warn_pct: 80,
        skip_existing: false,
        active_default_bps: 1500,
        acknowledgements: &a,
    };
    assert_eq!(
        plan_apply_scope_extend(&b, 2, &ctx),
        Err(OverrideError::RetiredBatch)
    );
}
#[test]
fn all_new_serde_types_round_trip_bson() {
    let t = target();
    let record = rec(
        "x",
        OverrideScopeKind::OrgPolicy,
        PricingDirective::MarkupBps {
            markup_bps: 1200,
            reason: "r".into(),
            approval_ref: Some("ref".into()),
        },
        None,
        1,
        now(),
    );
    let bytes = bson::to_vec(&record).unwrap();
    assert_eq!(
        bson::from_slice::<PricingOverrideRecord>(&bytes).unwrap(),
        record
    );
    let batch = OverrideBatchRecord {
        batch_id: "b".into(),
        batch_revision: 1,
        status: OverrideStatus::Active,
        scope_kind: OverrideScopeKind::OrgPolicy,
        scope_owner_id: "org".into(),
        scope_actor_id: None,
        directive: record.directive.clone(),
        member_override_ids: vec!["x".into()],
        covered_target_keys: BTreeSet::from([t.coverage_key().unwrap()]),
        detached_override_ids: vec![],
        detached_target_keys: BTreeSet::new(),
        audit_event_id: "a".into(),
    };
    assert_eq!(
        bson::from_slice::<OverrideBatchRecord>(&bson::to_vec(&batch).unwrap()).unwrap(),
        batch
    );
}

fn component_target() -> OverrideTargetKey {
    OverrideTargetKey::ModelTariff {
        model_id: "12345678-1234-4234-8234-123456789abc".into(),
        lane: PolicyLane::PlatformKey,
        variant_key: "v".into(),
        component_key: Some("input".into()),
    }
}

#[test]
fn governance_options_are_explicit_validated_and_approval_is_presence_only() {
    for max in [1500, 5000, 10000] {
        let mut g = fixture_local_governance();
        g.max_markup_bps = max;
        g.validate(1500).unwrap();
        g.min_markup_bps = 1501;
        assert_eq!(g.validate(1500), Err(PolicyError::InvalidGovernance));
    }
    let mut g = fixture_local_governance();
    g.policy_floor_mode = PolicyFloorMode::FixedBaseline { markup_bps: 1500 };
    assert_eq!(g.floor_bps(2000), 1500);
    g.validate(2000).unwrap();
    g.policy_floor_mode = PolicyFloorMode::FixedBaseline { markup_bps: 6000 };
    assert!(g.validate(1500).is_err());
    g.policy_floor_mode = PolicyFloorMode::TracksPlatformDefault;
    g.expiry_requirement = ExpiryRequirement::MandatoryBelowFloor { max_ttl_seconds: 0 };
    assert!(g.validate(1500).is_err());
    g.expiry_requirement = ExpiryRequirement::OptionalWithExplicitNoExpiry;
    for below in [
        BelowFloorGovernance::AdminWithAckAndBelowCostAck,
        BelowFloorGovernance::AdminHardBlockBelowCost,
        BelowFloorGovernance::RequiresApprovalReference,
    ] {
        g.below_floor_governance = below;
        let mut d = PricingDirective::NegotiatedUnitRate {
            credits_per_unit: "0.000002".into(),
            reason: "documented".into(),
            approval_ref: None,
        };
        let result = validate_directive_governance(&d, &g, true, true, &ack());
        match below {
            BelowFloorGovernance::AdminWithAckAndBelowCostAck => result.unwrap(),
            _ => assert!(result.is_err()),
        }
        if let PricingDirective::NegotiatedUnitRate { approval_ref, .. } = &mut d {
            *approval_ref = Some("presence-only-reference".into());
        }
        if below == BelowFloorGovernance::RequiresApprovalReference {
            validate_directive_governance(&d, &g, true, true, &ack()).unwrap();
            assert!(g.validate_live(1500).is_err());
        }
    }
    g = fixture_local_governance();
    for authority in [
        DefaultMarkupGovernance::SinglePlatformAdmin,
        DefaultMarkupGovernance::RequiresApprovalReference,
    ] {
        g.default_markup_governance = authority;
        assert_eq!(
            validate_default_markup_change(&g, 2000, "reason", None).is_ok(),
            authority == DefaultMarkupGovernance::SinglePlatformAdmin
        );
        validate_default_markup_change(&g, 2000, "reason", Some("reference")).unwrap();
        assert_eq!(
            g.validate_live(1500).is_ok(),
            authority == DefaultMarkupGovernance::SinglePlatformAdmin
        );
    }
    for (mode, expected) in [
        (
            ApplyScopeCoverageMode::SnapshotWithExplicitExtend,
            (false, false),
        ),
        (
            ApplyScopeCoverageMode::VerifyUncoveredNonzero,
            (true, false),
        ),
        (ApplyScopeCoverageMode::BlockUncoveredPublish, (true, true)),
    ] {
        g = fixture_local_governance();
        g.apply_scope_coverage_mode = mode;
        g.validate(1500).unwrap();
        assert_eq!(batch_drift_disposition(mode, true).unwrap(), expected);
    }
    g.apply_scope_coverage_mode = ApplyScopeCoverageMode::UnsupportedAutoInherit;
    assert!(g.validate(1500).is_err());
    let mut doc = bson::to_document(&fixture_local_governance()).unwrap();
    doc.remove("min_markup_bps");
    assert!(bson::from_document::<OverrideGovernancePolicy>(doc).is_err());
    let mut doc = bson::to_document(&fixture_local_governance()).unwrap();
    doc.insert("invented", true);
    assert!(bson::from_document::<OverrideGovernancePolicy>(doc).is_err());
}

#[test]
fn resolver_is_order_independent_for_both_directive_families_and_ties() {
    let g = fixture_local_governance();
    let t = component_target();
    let ctx = ResolutionContext {
        billing_owner_id: "org",
        actor_user_id: "user",
        is_org_channel_guest: false,
        target: &t,
        offering_markup: None,
        admission_utc: now(),
        active_default_bps: 1500,
    };
    for child_negotiated in [true, false] {
        let markup = PricingDirective::MarkupBps {
            markup_bps: 0,
            reason: "zero is explicit".into(),
            approval_ref: None,
        };
        let negotiated = PricingDirective::NegotiatedUnitRate {
            credits_per_unit: "0.000002".into(),
            reason: "r".into(),
            approval_ref: None,
        };
        let parent = rec(
            "p",
            OverrideScopeKind::OrgPolicy,
            if child_negotiated {
                markup.clone()
            } else {
                negotiated.clone()
            },
            None,
            1,
            now(),
        );
        let child = rec(
            "c",
            OverrideScopeKind::UserWithinOrg,
            if child_negotiated { negotiated } else { markup },
            Some("user"),
            1,
            now(),
        );
        for order in [
            vec![parent.clone(), child.clone()],
            vec![child.clone(), parent.clone()],
        ] {
            let winner = resolve_component(&order, &ctx, &g).unwrap();
            assert_eq!(winner.override_revision_id.as_deref(), Some("c"));
            assert_eq!(winner.directive, Some(child.directive.clone()));
        }
    }
    let mut a = rec(
        "a",
        OverrideScopeKind::OrgPolicy,
        PricingDirective::MarkupBps {
            markup_bps: 1200,
            reason: "r".into(),
            approval_ref: None,
        },
        None,
        2,
        now(),
    );
    a.target = component_target();
    let mut z = a.clone();
    z.override_revision_id = "z".into();
    for order in [vec![a.clone(), z.clone()], vec![z.clone(), a.clone()]] {
        assert_eq!(
            resolve_component(&order, &ctx, &g)
                .unwrap()
                .override_revision_id
                .as_deref(),
            Some("z")
        );
    }
    a.revision = 3;
    assert_eq!(
        resolve_component(&[a, z], &ctx, &g)
            .unwrap()
            .override_revision_id
            .as_deref(),
        Some("a")
    );
}

#[test]
fn scope_isolation_guests_personal_and_bson_boundaries() {
    let g = fixture_local_governance();
    let t = component_target();
    let mut personal = rec(
        "personal",
        OverrideScopeKind::PersonalUser,
        PricingDirective::MarkupBps {
            markup_bps: 0,
            reason: "r".into(),
            approval_ref: None,
        },
        None,
        1,
        now(),
    );
    personal.scope_owner_id = Some("user".into());
    let org = rec(
        "org",
        OverrideScopeKind::OrgPolicy,
        personal.directive.clone(),
        None,
        1,
        now(),
    );
    let child = rec(
        "child",
        OverrideScopeKind::UserWithinOrg,
        personal.directive.clone(),
        Some("user"),
        1,
        now(),
    );
    let mut ctx = ResolutionContext {
        billing_owner_id: "org",
        actor_user_id: "user",
        is_org_channel_guest: true,
        target: &t,
        offering_markup: None,
        admission_utc: now(),
        active_default_bps: 1500,
    };
    let candidates = vec![personal.clone(), child.clone(), org.clone()];
    assert_eq!(
        resolve_component(&candidates, &ctx, &g)
            .unwrap()
            .override_revision_id
            .as_deref(),
        Some("org")
    );
    ctx.is_org_channel_guest = false;
    assert_eq!(
        resolve_component(&candidates, &ctx, &g)
            .unwrap()
            .override_revision_id
            .as_deref(),
        Some("child")
    );
    ctx.billing_owner_id = "user";
    assert_eq!(
        resolve_component(&candidates, &ctx, &g)
            .unwrap()
            .override_revision_id
            .as_deref(),
        Some("personal")
    );
    personal.effective_from = now() + TimeDelta::microseconds(900);
    personal.expires_at = Some(now() + TimeDelta::milliseconds(1) + TimeDelta::microseconds(900));
    let restored: PricingOverrideRecord =
        bson::from_slice(&bson::to_vec(&personal).unwrap()).unwrap();
    ctx.admission_utc = now();
    assert_eq!(
        resolve_component(&[personal.clone()], &ctx, &g),
        resolve_component(std::slice::from_ref(&restored), &ctx, &g)
    );
    ctx.admission_utc = now() + TimeDelta::milliseconds(1);
    assert_eq!(
        resolve_component(&[personal], &ctx, &g),
        resolve_component(&[restored], &ctx, &g)
    );
    assert_eq!(resolve_component(&[], &ctx, &g).unwrap().directive, None);
}

#[test]
fn explicit_offering_filters_batches_but_keeps_direct_overrides() {
    let mut g = fixture_local_governance();
    let t = component_target();
    let m = OfferingMarkupRecord {
        markup_bps: 2000,
        markup_source: OfferingMarkupSource::Explicit {
            audit_event_id: "a".into(),
        },
        overlay_digest_sha256: "a".repeat(64),
        basis_id: "b".into(),
    };
    let ctx = ResolutionContext {
        billing_owner_id: "org",
        actor_user_id: "org",
        is_org_channel_guest: false,
        target: &t,
        offering_markup: Some(&m),
        admission_utc: now(),
        active_default_bps: 1500,
    };
    let mut batch = rec(
        "batch",
        OverrideScopeKind::OrgPolicy,
        PricingDirective::MarkupBps {
            markup_bps: 0,
            reason: "r".into(),
            approval_ref: None,
        },
        None,
        1,
        now(),
    );
    batch.batch_id = Some("b".into());
    assert!(
        resolve_component(&[batch.clone()], &ctx, &g)
            .unwrap()
            .directive
            .is_some()
    );
    g.override_vs_explicit_offering =
        OverrideVsExplicitOfferingPolicy::ExplicitOfferingBeatsBatchScopeWideOverride;
    assert!(
        resolve_component(&[batch.clone()], &ctx, &g)
            .unwrap()
            .directive
            .is_none()
    );
    batch.batch_id = None;
    assert!(
        resolve_component(&[batch], &ctx, &g)
            .unwrap()
            .directive
            .is_some()
    );
}

#[test]
fn write_guards_are_bidirectional_and_never_shadow_defaults() {
    let g = fixture_local_governance();
    let a = ack();
    let ctx = WritePolicyContext {
        governance: &g,
        active_default_bps: 1500,
        acknowledgements: &a,
        below_floor: true,
        below_cost: false,
    };
    let mut parent = rec(
        "p",
        OverrideScopeKind::OrgPolicy,
        PricingDirective::NegotiatedUnitRate {
            credits_per_unit: "0.000003".into(),
            reason: "r".into(),
            approval_ref: None,
        },
        None,
        1,
        now(),
    );
    parent.target = component_target();
    let child = rec(
        "c",
        OverrideScopeKind::UserWithinOrg,
        PricingDirective::MarkupBps {
            markup_bps: 0,
            reason: "r".into(),
            approval_ref: None,
        },
        Some("user"),
        1,
        now(),
    );
    for (candidate, existing) in [(&parent, &child), (&child, &parent)] {
        assert!(matches!(
            validate_override_write(candidate, std::slice::from_ref(existing), &ctx, false),
            Err(OverrideError::Conflict(_))
        ));
        validate_override_write(candidate, std::slice::from_ref(existing), &ctx, true).unwrap();
    }
    let mut duplicate = child.clone();
    duplicate.override_revision_id = "duplicate".into();
    assert!(validate_override_write(&duplicate, std::slice::from_ref(&child), &ctx, true).is_err());
    let mut default = parent.clone();
    default.scope_kind = OverrideScopeKind::PlatformDefault;
    default.scope_owner_id = None;
    validate_override_write(&child, &[default], &ctx, false).unwrap();
    let mut bounded = g.clone();
    bounded.expiry_requirement = ExpiryRequirement::MandatoryBelowFloor {
        max_ttl_seconds: 60,
    };
    let bctx = WritePolicyContext {
        governance: &bounded,
        ..ctx
    };
    assert!(validate_override_write(&child, &[], &bctx, false).is_err());
    let mut timed = child.clone();
    timed.expires_at = Some(now() + TimeDelta::seconds(60));
    validate_override_write(&timed, &[], &bctx, false).unwrap();
    timed.expires_at = Some(now() + TimeDelta::seconds(61));
    assert!(validate_override_write(&timed, &[], &bctx, false).is_err());
}

#[test]
fn immutable_codes_cover_every_mechanism_and_labelled_pattern_copy() {
    // Labelled parity copy of the approved future OPERATION_CODE_PATTERN.
    // PR 3b replaces this with the shared constant when admin_usage_service changes.
    const APPROVED_OPERATION_PATTERN_COPY: &str = r"^platform_svc_.+?_(?:(?:byok|pk)(?:_t[1-9][0-9]*)?|pk(?:_t[1-9][0-9]*)?_ov_[a-f0-9]{12})_op_(.+)$";
    let regex = regex::Regex::new(APPROVED_OPERATION_PATTERN_COPY).unwrap();
    let legacy = OverrideTargetKey::LegacyServiceSlot {
        service_id: "s".into(),
        lane: PolicyLane::PlatformKey,
        slot_kind: LegacySlotKind::Operation("foo_t2".into()),
    };
    let code = scoped_override_metric_code(&legacy, "s", 2, "abcdef012345").unwrap();
    assert_eq!(&regex.captures(&code).unwrap()[1], "foo_t2");
    for (target, expected) in [
        (
            component_target(),
            "platform_svc_s_pk_mdl_12345678123442348234123456789abc_t1_ov_abcdef012345_input",
        ),
        (
            OverrideTargetKey::LegacyServiceSlot {
                service_id: "s".into(),
                lane: PolicyLane::PlatformKey,
                slot_kind: LegacySlotKind::Primary,
            },
            "platform_svc_s_pk_t1_ov_abcdef012345",
        ),
        (
            OverrideTargetKey::LegacyServiceSlot {
                service_id: "s".into(),
                lane: PolicyLane::PlatformKey,
                slot_kind: LegacySlotKind::Component(
                    crate::models::service_billing::BillingMetric::Requests,
                ),
            },
            "platform_svc_s_pk_t1_ov_abcdef012345_requests",
        ),
        (
            OverrideTargetKey::LegacyServiceSlot {
                service_id: "s".into(),
                lane: PolicyLane::PlatformKey,
                slot_kind: LegacySlotKind::Operation("Create-Item".into()),
            },
            "platform_svc_s_pk_t1_ov_abcdef012345_op_create_item",
        ),
        (
            OverrideTargetKey::CmaSandboxCard {
                metric: Some(CmaSandboxMetric::CpuMillisSeconds),
            },
            "cma_sandbox_cpu_millis_seconds_v1_ov_abcdef012345",
        ),
        (
            OverrideTargetKey::CmaSandboxCard {
                metric: Some(CmaSandboxMetric::MemoryMibSeconds),
            },
            "cma_sandbox_memory_mib_seconds_v1_ov_abcdef012345",
        ),
        (
            OverrideTargetKey::CmaSandboxCard {
                metric: Some(CmaSandboxMetric::DiskGibSeconds),
            },
            "cma_sandbox_disk_gib_seconds_v1_ov_abcdef012345",
        ),
        (
            OverrideTargetKey::RemoteMachineProfile {
                profile_version: "v1".into(),
            },
            "remote_machine_running_seconds_ov_abcdef012345",
        ),
    ] {
        let code = scoped_override_metric_code(&target, "s", 1, "abcdef012345").unwrap();
        assert_eq!(code, expected);
        if expected.ends_with("_op_create_item") {
            assert_eq!(&regex.captures(&code).unwrap()[1], "create_item");
        }
    }
    assert!(scoped_override_metric_code(&legacy, &"a".repeat(255), 1, "abcdef012345").is_err());
    for tag in ["ABCDEF012345", "short", "ghijkl012345"] {
        assert!(scoped_override_metric_code(&legacy, "s", 1, tag).is_err());
    }
}

fn fixture_local_batch() -> OverrideBatchRecord {
    // Non-production local batch fixture; it is not a default commercial policy.
    OverrideBatchRecord {
        batch_id: "batch".into(),
        batch_revision: 1,
        status: OverrideStatus::Active,
        scope_kind: OverrideScopeKind::OrgPolicy,
        scope_owner_id: "org".into(),
        scope_actor_id: None,
        directive: PricingDirective::MarkupBps {
            markup_bps: 1200,
            reason: "local".into(),
            approval_ref: None,
        },
        member_override_ids: vec!["old".into()],
        covered_target_keys: BTreeSet::from([target().coverage_key().unwrap()]),
        detached_override_ids: vec![],
        detached_target_keys: BTreeSet::new(),
        audit_event_id: "a".into(),
    }
}

#[test]
fn batch_shared_fence_and_cas_serialize_both_orderings_without_resurrection() {
    let original = fixture_local_batch();
    let g = fixture_local_governance();
    let a = ack();
    let second = OverrideTargetKey::ModelTariff {
        model_id: "new".into(),
        lane: PolicyLane::PlatformKey,
        variant_key: "v".into(),
        component_key: None,
    };
    let os = vec![
        BatchOffering {
            override_revision_id: "prospective-4".into(),
            basis_id: "b".into(),
            target: target(),
            lane: PolicyLane::PlatformKey,
            policy_state: Some(CostBasisPolicyState::VerifiedEqual),
            explicit_markup: false,
            required_charge_count: 3,
            existing_same_scope_override: false,
        },
        BatchOffering {
            override_revision_id: "prospective-5".into(),
            basis_id: "b".into(),
            target: second,
            lane: PolicyLane::PlatformKey,
            policy_state: Some(CostBasisPolicyState::VerifiedEqual),
            explicit_markup: false,
            required_charge_count: 2,
            existing_same_scope_override: false,
        },
    ];
    let ctx = BatchPlanningContext {
        effective_from: now(),
        expires_at: None,
        ack_shadow_override: false,
        existing_overrides: &[],
        offerings: &os,
        governance: &g,
        active: 3,
        retained: 1,
        cap: 100,
        warn_pct: 80,
        skip_existing: false,
        active_default_bps: 1500,
        acknowledgements: &a,
    };
    let extend = plan_apply_scope_extend(&original, 1, &ctx).unwrap();
    assert_eq!(extend.included.len(), 1);
    assert_eq!(extend.directive, original.directive);
    assert_eq!(extend.next_revision, 2);
    let retire = plan_batch_retire(&original, 1, &ctx).unwrap();
    let supersede = plan_apply_scope_supersede(
        &original,
        1,
        PricingDirective::MarkupBps {
            markup_bps: 2000,
            reason: "local".into(),
            approval_ref: None,
        },
        &ctx,
    )
    .unwrap();
    for competing in [retire, supersede] {
        assert!(competing.fences.contains(&batch_fence_id("batch")));
        assert!(extend.fences.contains(&batch_fence_id("batch")));
        for first_extend in [true, false] {
            let winner = if first_extend { &extend } else { &competing };
            let loser = if first_extend { &competing } else { &extend };
            validate_batch_plan_current(&original, winner).unwrap();
            // Pure transaction simulation: shared fence holder advances the
            // revision before the losing contender can validate its snapshot.
            let mut current = original.clone();
            current.batch_revision = winner.next_revision;
            current.status = winner.status;
            current.directive = winner.directive.clone();
            assert_eq!(
                validate_batch_plan_current(&current, loser),
                Err(OverrideError::RevisionConflict)
            );
            if current.status == OverrideStatus::Retired {
                assert_eq!(
                    plan_apply_scope_extend(&current, current.batch_revision, &ctx),
                    Err(OverrideError::RetiredBatch)
                );
            }
        }
    }
    let mut syncing = original.clone();
    syncing.status = OverrideStatus::Syncing;
    assert!(plan_batch_activate(&syncing, 1, &BTreeSet::new()).is_err());
    assert_eq!(
        plan_batch_activate(&syncing, 1, &BTreeSet::from(["old".into()]))
            .unwrap()
            .1,
        OverrideStatus::Active
    );
    for _operation in ["update", "retire", "publish"] {
        let (fence, result) = plan_individual_member_write("batch");
        assert_eq!(fence, batch_fence_id("batch"));
        assert_eq!(result, Err(OverrideError::BatchMemberWrite));
    }
}

#[test]
fn batch_explicit_skip_existing_and_headroom_have_no_partial_plan() {
    let mut batch = fixture_local_batch();
    batch.batch_revision = 0;
    batch.status = OverrideStatus::Draft;
    batch.covered_target_keys.clear();
    let g = fixture_local_governance();
    let a = ack();
    let os = vec![BatchOffering {
        override_revision_id: "prospective-6".into(),
        basis_id: "b".into(),
        target: target(),
        lane: PolicyLane::PlatformKey,
        policy_state: Some(CostBasisPolicyState::VerifiedEqual),
        explicit_markup: true,
        required_charge_count: 2,
        existing_same_scope_override: false,
    }];
    let mut ctx = BatchPlanningContext {
        effective_from: now(),
        expires_at: None,
        ack_shadow_override: false,
        existing_overrides: &[],
        offerings: &os,
        governance: &g,
        active: 399,
        retained: 0,
        cap: 500,
        warn_pct: 80,
        skip_existing: false,
        active_default_bps: 1500,
        acknowledgements: &a,
    };
    let plan = plan_apply_scope_create(&batch, &ctx).unwrap();
    assert_eq!(plan.headroom.installed_after, 401);
    assert!(plan.headroom.warning);
    let mut explicit_g = g.clone();
    explicit_g.override_vs_explicit_offering =
        OverrideVsExplicitOfferingPolicy::ExplicitOfferingBeatsBatchScopeWideOverride;
    ctx.governance = &explicit_g;
    let plan = plan_apply_scope_create(&batch, &ctx).unwrap();
    assert!(plan.included.is_empty());
    assert_eq!(plan.skipped.len(), 1);
    assert_eq!(plan.headroom.newly_required, 0);
    let mut existing = os.clone();
    existing[0].explicit_markup = false;
    existing[0].existing_same_scope_override = true;
    ctx.offerings = &existing;
    assert!(matches!(
        plan_apply_scope_create(&batch, &ctx),
        Err(OverrideError::Conflict(_))
    ));
    ctx.skip_existing = true;
    assert_eq!(
        plan_apply_scope_create(&batch, &ctx).unwrap().skipped.len(),
        1
    );
    assert!(
        !evaluate_installed_charge_headroom(399, 0, 0, 500, 80)
            .unwrap()
            .warning
    );
    assert!(
        evaluate_installed_charge_headroom(300, 100, 0, 500, 80)
            .unwrap()
            .warning
    );
    assert!(
        evaluate_installed_charge_headroom(300, 199, 1, 500, 80)
            .unwrap()
            .allowed
    );
    assert!(
        !evaluate_installed_charge_headroom(300, 200, 1, 500, 80)
            .unwrap()
            .allowed
    );
    assert!(evaluate_installed_charge_headroom(u64::MAX, 1, 0, 500, 80).is_err());
}

fn roundtrip<T>(value: &T)
where
    T: serde::Serialize + serde::de::DeserializeOwned + std::fmt::Debug + PartialEq,
{
    assert_eq!(
        &bson::from_slice::<T>(&bson::to_vec(value).unwrap()).unwrap(),
        value
    );
}

#[test]
fn every_new_serde_contract_roundtrips_with_nested_variants() {
    let g = fixture_local_governance();
    roundtrip(&g);
    roundtrip(&ack());
    roundtrip(&overlay(None));
    roundtrip(&fixture_local_batch());
    roundtrip(&OfferingMarkupRecord {
        markup_bps: 1500,
        markup_source: OfferingMarkupSource::PlatformDefault { revision: 1 },
        overlay_digest_sha256: "a".repeat(64),
        basis_id: "b".into(),
    });
    roundtrip(&rec(
        "r",
        OverrideScopeKind::UserWithinOrg,
        PricingDirective::NegotiatedUnitRate {
            credits_per_unit: "0.000003".into(),
            reason: "r".into(),
            approval_ref: Some("ref".into()),
        },
        Some("u"),
        1,
        now(),
    ));
    roundtrip(
        &evaluate_with_overlay(&basis(), &overlay(None), &g, now())
            .unwrap()
            .pricing
            .unwrap(),
    );
    roundtrip(&ResolvedComponentPricing {
        published_offering_markup: None,
        directive: None,
        override_revision_id: None,
        revision: None,
        winning_scope: None,
    });
    roundtrip(&evaluate_installed_charge_headroom(1, 2, 3, 500, 80).unwrap());
    for target in [
        target(),
        component_target(),
        OverrideTargetKey::CmaSandboxCard {
            metric: Some(CmaSandboxMetric::MemoryMibSeconds),
        },
        OverrideTargetKey::CmaSandboxCard {
            metric: Some(CmaSandboxMetric::DiskGibSeconds),
        },
        OverrideTargetKey::RemoteMachineProfile {
            profile_version: "v".into(),
        },
        OverrideTargetKey::LegacyServiceSlot {
            service_id: "s".into(),
            lane: PolicyLane::PlatformKey,
            slot_kind: LegacySlotKind::Component(
                crate::models::service_billing::BillingMetric::InputTokens,
            ),
        },
    ] {
        roundtrip(&target);
    }
    for floor in [
        PolicyFloorMode::TracksPlatformDefault,
        PolicyFloorMode::FixedBaseline { markup_bps: 1500 },
    ] {
        let mut varied = g.clone();
        varied.policy_floor_mode = floor;
        varied.expiry_requirement = ExpiryRequirement::MandatoryBelowFloor {
            max_ttl_seconds: 60,
        };
        varied.expiry_behavior = OverrideExpiryBehavior::FailClosed;
        varied.below_floor_governance = BelowFloorGovernance::RequiresApprovalReference;
        varied.default_markup_governance = DefaultMarkupGovernance::RequiresApprovalReference;
        roundtrip(&varied);
    }
}

#[test]
fn inherited_published_markup_and_exact_variances_are_retained() {
    let g = fixture_local_governance();
    let t = component_target();
    let published = OfferingMarkupRecord {
        markup_bps: 1200,
        markup_source: OfferingMarkupSource::PlatformDefault { revision: 1 },
        basis_id: "b".into(),
        overlay_digest_sha256: "a".repeat(64),
    };
    let ctx = ResolutionContext {
        billing_owner_id: "org",
        actor_user_id: "org",
        is_org_channel_guest: false,
        target: &t,
        offering_markup: Some(&published),
        admission_utc: now(),
        active_default_bps: 2000,
    };
    let resolution = resolve_component(&[], &ctx, &g).unwrap();
    assert_eq!(resolution.published_offering_markup, Some(published));
    assert_eq!(resolution.directive, None);
    let mut o = overlay(Some(PricingDirective::NegotiatedUnitRate {
        credits_per_unit: "0.000002".into(),
        reason: "commercial exception".into(),
        approval_ref: None,
    }));
    o.component_key = Some("input".into());
    let r = evaluate_with_overlay(&basis(), &o, &g, now())
        .unwrap()
        .pricing
        .unwrap();
    // Base 3/1M; retail 2/1M, no markup. Margins are (2-3)/1M
    // and (2-3*1.15)/1M, in 10^-12 credits per token.
    assert_eq!(r.margin_vs_verified_base_pico, -1_000_000);
    assert_eq!(r.policy_floor_variance_pico, -1_450_000);
    assert!(r.below_policy_floor && r.below_verified_cost);
    let o = overlay(Some(PricingDirective::MarkupBps {
        markup_bps: 0,
        reason: "pass through".into(),
        approval_ref: None,
    }));
    let r = evaluate_with_overlay(&basis(), &o, &g, now())
        .unwrap()
        .pricing
        .unwrap();
    assert_eq!(r.margin_vs_verified_base_pico, 0);
    assert_eq!(r.policy_floor_variance_pico, -450_000);
}

#[test]
fn publication_gate_digest_mismatch_and_byok_fixed_carriers_fail_closed() {
    let mut b = basis();
    let g = fixture_local_governance();
    let o = overlay(None);
    if let PricingRule::HigherOf { routes, .. } = &mut b.rule {
        routes.get_mut("r").unwrap().supplier.evidence = EvidenceStatus::Unverified {
            reason: "no supplier invoice".into(),
        };
    }
    assert_eq!(
        basis_digest_ref_with_overlay(
            &b,
            &o,
            &g,
            now(),
            "b".into(),
            now(),
            overlay_component_digest(&o, 3_450_000).unwrap(),
            OfferingMarkupSource::PlatformDefault { revision: 0 }
        ),
        Err(PolicyError::PublicationBlocked)
    );
    let mut b = basis();
    assert_eq!(
        basis_digest_ref_with_overlay(
            &b,
            &o,
            &g,
            now(),
            "b".into(),
            now(),
            "a".repeat(64),
            OfferingMarkupSource::PlatformDefault { revision: 0 }
        ),
        Err(PolicyError::InvalidCarrier)
    );
    b.rule = PricingRule::ExplicitFixedRetail {
        credits_per_unit: "1".into(),
        reason: "fixed".into(),
    };
    let mut reference = basis_digest_ref(&b, now(), "b".into(), now(), "a".repeat(64)).unwrap();
    validate_carrier_offering_markup(PolicyLane::Byok, Some(&reference), None).unwrap();
    reference.markup_bps = 1500;
    assert!(validate_carrier_offering_markup(PolicyLane::Byok, Some(&reference), None).is_err());
}

#[test]
fn model_metric_codes_require_uuid_and_tariff_component_identifiers() {
    for model_id in ["a-b", "ab", "not-a-uuid"] {
        let target = OverrideTargetKey::ModelTariff {
            model_id: model_id.into(),
            lane: PolicyLane::PlatformKey,
            variant_key: "v".into(),
            component_key: Some("input".into()),
        };
        assert!(scoped_override_metric_code(&target, "s", 1, "abcdef012345").is_err());
    }
    for component in [
        String::new(),
        "Upper".into(),
        "has-hyphen".into(),
        "a".repeat(49),
    ] {
        let mut target = component_target();
        if let OverrideTargetKey::ModelTariff { component_key, .. } = &mut target {
            *component_key = Some(component);
        }
        assert!(scoped_override_metric_code(&target, "s", 1, "abcdef012345").is_err());
    }
    let mut target = component_target();
    if let OverrideTargetKey::ModelTariff {
        model_id,
        component_key,
        ..
    } = &mut target
    {
        *model_id = "12345678-1234-4234-8234-123456789ABC".into();
        *component_key = Some("a".repeat(48));
    }
    assert_eq!(
        scoped_override_metric_code(&target, "s", 1, "abcdef012345").unwrap(),
        format!(
            "platform_svc_s_pk_mdl_12345678123442348234123456789abc_t1_ov_abcdef012345_{}",
            "a".repeat(48)
        )
    );
}

fn fixture_local_batch_offering(target: OverrideTargetKey, id: &str) -> BatchOffering {
    // Non-production local prospective member; no live policy or evidence chosen.
    BatchOffering {
        override_revision_id: id.into(),
        basis_id: "b".into(),
        target,
        lane: PolicyLane::PlatformKey,
        policy_state: Some(CostBasisPolicyState::VerifiedEqual),
        explicit_markup: false,
        required_charge_count: 1,
        existing_same_scope_override: false,
    }
}

fn fixture_local_batch_context<'a>(
    offerings: &'a [BatchOffering],
    governance: &'a OverrideGovernancePolicy,
    acknowledgements: &'a OverrideAcknowledgements,
) -> BatchPlanningContext<'a> {
    // Non-production local fixture: authoring time, candidates and acks are explicit.
    BatchPlanningContext {
        effective_from: now(),
        expires_at: None,
        ack_shadow_override: false,
        existing_overrides: &[],
        offerings,
        governance,
        acknowledgements,
        active: 0,
        retained: 0,
        cap: 500,
        warn_pct: 80,
        skip_existing: false,
        active_default_bps: 1500,
    }
}

fn fixture_local_new_batch() -> OverrideBatchRecord {
    let mut batch = fixture_local_batch();
    batch.batch_revision = 0;
    batch.status = OverrideStatus::Draft;
    batch.member_override_ids.clear();
    batch.covered_target_keys.clear();
    batch
}

#[test]
fn batch_optional_expiry_requires_the_same_explicit_ack_as_single_write() {
    let batch = fixture_local_new_batch();
    let offerings = [fixture_local_batch_offering(target(), "prospective")];
    let governance = fixture_local_governance();
    let mut acknowledgements = ack();
    acknowledgements.no_expiry = false;
    let mut ctx = fixture_local_batch_context(&offerings, &governance, &acknowledgements);
    assert_eq!(
        plan_apply_scope_create(&batch, &ctx),
        Err(OverrideError::Policy(PolicyError::AcknowledgementRequired))
    );
    ctx.expires_at = Some(now() + TimeDelta::seconds(60));
    assert_eq!(
        plan_apply_scope_create(&batch, &ctx).unwrap().members.len(),
        1
    );
    let acknowledgements = ack();
    let ctx = fixture_local_batch_context(&offerings, &governance, &acknowledgements);
    assert_eq!(
        plan_apply_scope_create(&batch, &ctx).unwrap().members.len(),
        1
    );
}

#[test]
fn batch_below_floor_requires_bounded_expiry_and_returns_canonical_member_dates() {
    let batch = fixture_local_new_batch();
    let offerings = [fixture_local_batch_offering(target(), "prospective")];
    let mut governance = fixture_local_governance();
    governance.expiry_requirement = ExpiryRequirement::MandatoryBelowFloor {
        max_ttl_seconds: 60,
    };
    let acknowledgements = ack();
    let mut ctx = fixture_local_batch_context(&offerings, &governance, &acknowledgements);
    assert_eq!(
        plan_apply_scope_create(&batch, &ctx),
        Err(OverrideError::Policy(PolicyError::AcknowledgementRequired))
    );
    ctx.expires_at = Some(now() + TimeDelta::seconds(61));
    assert_eq!(
        plan_apply_scope_create(&batch, &ctx),
        Err(OverrideError::Policy(PolicyError::InvalidGovernance))
    );
    ctx.effective_from = now() + TimeDelta::microseconds(900);
    ctx.expires_at = Some(now() + TimeDelta::seconds(60) + TimeDelta::microseconds(900));
    let plan = plan_apply_scope_create(&batch, &ctx).unwrap();
    let member = &plan.members[0];
    assert_eq!(member.effective_from, now());
    assert_eq!(member.expires_at, Some(now() + TimeDelta::seconds(60)));
    assert_eq!(member.basis_id, "b");
    assert_eq!(member.directive, batch.directive);
    assert_eq!(member.revision, plan.next_revision);
    assert_eq!(member.batch_revision, Some(plan.next_revision));
    roundtrip(member);
}

#[test]
fn batch_checks_every_members_shadow_in_both_scope_directions_before_returning_a_plan() {
    let governance = fixture_local_governance();
    let acknowledgements = ack();
    let offerings = [
        fixture_local_batch_offering(
            OverrideTargetKey::LegacyServiceSlot {
                service_id: "s".into(),
                lane: PolicyLane::PlatformKey,
                slot_kind: LegacySlotKind::Primary,
            },
            "first",
        ),
        fixture_local_batch_offering(target(), "second"),
    ];
    let mut batch = fixture_local_new_batch();
    let mut existing = rec(
        "negotiated-child",
        OverrideScopeKind::UserWithinOrg,
        PricingDirective::NegotiatedUnitRate {
            credits_per_unit: "0.000003".into(),
            reason: "local".into(),
            approval_ref: None,
        },
        Some("user"),
        1,
        now(),
    );
    existing.target = component_target();
    let existing_rows = [existing.clone()];
    let mut ctx = fixture_local_batch_context(&offerings, &governance, &acknowledgements);
    ctx.existing_overrides = &existing_rows;
    // The first member is valid; the later shadow still prevents any plan.
    assert_eq!(
        plan_apply_scope_create(&batch, &ctx),
        Err(OverrideError::Conflict(vec!["negotiated-child".into()]))
    );
    ctx.ack_shadow_override = true;
    assert_eq!(
        plan_apply_scope_create(&batch, &ctx).unwrap().members.len(),
        2
    );
    batch.scope_kind = OverrideScopeKind::UserWithinOrg;
    batch.scope_actor_id = Some("user".into());
    existing.scope_kind = OverrideScopeKind::OrgPolicy;
    existing.scope_actor_id = None;
    existing.override_revision_id = "negotiated-parent".into();
    let existing_rows = [existing];
    ctx.existing_overrides = &existing_rows;
    ctx.ack_shadow_override = false;
    assert_eq!(
        plan_apply_scope_create(&batch, &ctx),
        Err(OverrideError::Conflict(vec!["negotiated-parent".into()]))
    );
    ctx.ack_shadow_override = true;
    assert_eq!(
        plan_apply_scope_create(&batch, &ctx).unwrap().members.len(),
        2
    );
}

#[test]
fn batch_supersede_excludes_only_its_own_exact_predecessor_members() {
    let batch = fixture_local_batch();
    let offerings = [fixture_local_batch_offering(target(), "successor")];
    let governance = fixture_local_governance();
    let acknowledgements = ack();
    let mut predecessor = rec(
        "old",
        OverrideScopeKind::OrgPolicy,
        batch.directive.clone(),
        None,
        1,
        now(),
    );
    predecessor.batch_id = Some(batch.batch_id.clone());
    predecessor.batch_revision = Some(1);
    let existing_rows = [predecessor.clone()];
    let mut ctx = fixture_local_batch_context(&offerings, &governance, &acknowledgements);
    ctx.existing_overrides = &existing_rows;
    let directive = PricingDirective::MarkupBps {
        markup_bps: 2000,
        reason: "local".into(),
        approval_ref: None,
    };
    let plan = plan_apply_scope_supersede(&batch, 1, directive.clone(), &ctx).unwrap();
    assert_eq!(plan.members.len(), 1);
    assert_eq!(plan.members[0].override_revision_id, "successor");
    assert_eq!(plan.members[0].directive, directive);
    // Create/extend never drops predecessors simply because they belong to this batch.
    let mut extended = batch.clone();
    extended.covered_target_keys.clear();
    assert_eq!(
        plan_apply_scope_extend(&extended, 1, &ctx),
        Err(OverrideError::Conflict(vec!["old".into()]))
    );
    predecessor.batch_id = Some("other-batch".into());
    let foreign_rows = [predecessor.clone()];
    ctx.existing_overrides = &foreign_rows;
    assert_eq!(
        plan_apply_scope_supersede(&batch, 1, directive.clone(), &ctx),
        Err(OverrideError::Conflict(vec!["old".into()]))
    );
    predecessor.batch_id = Some(batch.batch_id.clone());
    predecessor.override_revision_id = "unlisted-member".into();
    let unlisted_rows = [predecessor];
    ctx.existing_overrides = &unlisted_rows;
    assert_eq!(
        plan_apply_scope_supersede(&batch, 1, directive, &ctx),
        Err(OverrideError::Conflict(vec!["unlisted-member".into()]))
    );
}

#[test]
fn active_batch_extend_cannot_restore_a_detached_target_even_if_not_marked_covered() {
    let mut batch = fixture_local_batch();
    batch.covered_target_keys.clear();
    batch
        .detached_target_keys
        .insert(target().coverage_key().unwrap());
    let offerings = [fixture_local_batch_offering(target(), "prospective")];
    let governance = fixture_local_governance();
    let acknowledgements = ack();
    let ctx = fixture_local_batch_context(&offerings, &governance, &acknowledgements);
    let plan = plan_apply_scope_extend(&batch, 1, &ctx).unwrap();
    assert!(plan.included.is_empty());
    assert!(plan.members.is_empty());
    assert_eq!(plan.headroom.newly_required, 0);
}

#[test]
fn overlay_publication_binds_directive_kind_to_markup_source() {
    let b = basis();
    let governance = fixture_local_governance();
    for directive in [
        None,
        Some(PricingDirective::MarkupBps {
            markup_bps: 1200,
            reason: "local".into(),
            approval_ref: None,
        }),
    ] {
        let overlay = overlay(directive);
        let evaluation = evaluate_with_overlay(&b, &overlay, &governance, now()).unwrap();
        let components = overlay_component_digest(
            &overlay,
            evaluation.pricing.unwrap().effective_unit_price_pico,
        )
        .unwrap();
        let inherited = OfferingMarkupSource::PlatformDefault { revision: 1 };
        let explicit = OfferingMarkupSource::Explicit {
            audit_event_id: "a".into(),
        };
        let (valid, invalid) = if overlay.directive.is_none() {
            (inherited, explicit)
        } else {
            (explicit, inherited)
        };
        assert_eq!(
            basis_digest_ref_with_overlay(
                &b,
                &overlay,
                &governance,
                now(),
                "b".into(),
                now(),
                components.clone(),
                invalid
            ),
            Err(PolicyError::InvalidCarrier)
        );
        basis_digest_ref_with_overlay(
            &b,
            &overlay,
            &governance,
            now(),
            "b".into(),
            now(),
            components,
            valid,
        )
        .unwrap();
    }
}
