//! Unwired pricing-policy contracts. No collection, admission or settlement writes.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

/// Fixed higher-of policy markup, shared by calculation and basis references.
pub const MARKUP_BPS: u16 = 1500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanonicalUnit {
    Token,
    McpuSecond,
    MibSecond,
    GibSecond,
    MachineSecond,
    Request,
    Byte,
    Image,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SourceUnit {
    /// Includes per-token and per-million-token prices without a float quantity.
    Canonical {
        unit: CanonicalUnit,
        quantity: u64,
    },
    VcpuHour,
    GibHour {
        target: CanonicalUnit,
    },
    MachineHour,
    Unsupported {
        description: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparabilityKey {
    pub provider_product: String,
    pub canonical_model_or_resource: String,
    pub unit: CanonicalUnit,
    pub processing_tier: String,
    pub context_bracket: String,
    pub cache_retention: String,
    pub modality: String,
    pub region_scope: String,
    pub schedule_window: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSourceKind {
    SupplierInvoiceNormalized,
    OfficialPublicMarketList,
    /// Representable for explicit refusal; neither is admissible cost evidence.
    PriorNyxidRetail,
    HistoricTaskTotal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FxEvidence {
    pub rate_to_usd: String,
    pub source: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub observed_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedEvidence {
    pub source_kind: EvidenceSourceKind,
    pub source_reference: String,
    pub original_currency: String,
    /// Gross, pre-tax native SKU price. Never a previous retail or task total.
    pub original_unit_rate: String,
    /// Same currency and source unit, after settled supplier credits/discounts.
    /// Required only when the owner explicitly selects the net basis.
    pub settled_net_unit_rate: Option<String>,
    pub source_unit: SourceUnit,
    pub fx: Option<FxEvidence>,
    /// Named factors make the exact tier/bracket/region/cache stack auditable.
    pub multipliers: BTreeMap<String, String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub observed_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub verified_at: DateTime<Utc>,
    /// Exclusive end of a promo or other effective window.
    #[serde(with = "crate::models::bson_datetime::optional")]
    pub valid_until: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum EvidenceStatus {
    Verified { evidence: Box<VerifiedEvidence> },
    Unverified { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceInput {
    pub comparability: ComparabilityKey,
    pub evidence: EvidenceStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteBasis {
    pub supplier: EvidenceInput,
    pub market: EvidenceInput,
}

// Every product choice is mandatory input. None of these types implements Default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnverifiedPublishPolicy {
    AllowWithAcknowledgement,
    Block,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StaleLivePolicy {
    FlagAndAdmit,
    Block,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupplierCreditBasis {
    GrossPreCreditSku,
    NetAfterSettledCredits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteBasisPolicy {
    MaximumEnabledRoutes,
    RestrictToMatchingRoute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveredTierPolicy {
    PendingReview,
    SettleVerifiedDowngrade,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerDecisions {
    pub unverified_publish: UnverifiedPublishPolicy,
    pub stale_live: StaleLivePolicy,
    pub supplier_credits: SupplierCreditBasis,
    pub route_basis: RouteBasisPolicy,
    pub delivered_tier: DeliveredTierPolicy,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreshnessPolicy {
    pub supplier_ttl_seconds: u64,
    pub market_ttl_seconds: u64,
    pub fx_ttl_seconds: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PricingRule {
    HigherOf {
        /// Contains exactly the enabled routes, keyed by stable route identity.
        routes: BTreeMap<String, RouteBasis>,
        selected_route: String,
    },
    ExplicitFixedRetail {
        credits_per_unit: String,
        reason: String,
    },
    ExplicitFreeOrExempt {
        reason: String,
    },
    Unsupported {
        state: UnsupportedPolicyState,
        reason: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsupportedPolicyState {
    UnsupportedUnit,
    UnsupportedLagoAuthored,
    BlockedProfileContract,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PricingBasis {
    pub rule: PricingRule,
    pub owner_decisions: OwnerDecisions,
    pub freshness: FreshnessPolicy,
    pub acknowledgements: UnverifiedAcknowledgements,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnverifiedAcknowledgements {
    pub supplier: bool,
    pub market: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostBasisPolicyState {
    VerifiedHigherSupplier,
    VerifiedHigherMarket,
    VerifiedEqual,
    MarketOnlySupplierUnverified,
    SupplierOnlyMarketUnverified,
    StaleEvidence,
    MissingEvidence,
    ExplicitFixedRetail,
    ExplicitFreeOrExempt,
    UnsupportedUnit,
    UnsupportedLagoAuthored,
    BlockedProfileContract,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectedBasis {
    Supplier,
    Market,
    Equal,
    Explicit,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BasisDigestRef {
    pub basis_id: String,
    pub basis_sha256: String,
    pub policy_state: CostBasisPolicyState,
    pub selected_basis: SelectedBasis,
    /// Higher-of references use MARKUP_BPS; explicit fixed/free policies use zero.
    pub markup_bps: u16,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub verified_at: DateTime<Utc>,
    /// Inclusive last fresh BSON millisecond. Evidence is stale when the
    /// millisecond-truncated current time is greater than this bound.
    /// Exclusive validity ends are represented as end minus one millisecond.
    #[serde(with = "crate::models::bson_datetime::optional")]
    pub stale_after: Option<DateTime<Utc>>,
    pub components_digest: String,
}

/// Future immutable sidecar payload; no production collection is registered here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PricingBasisRecord {
    #[serde(rename = "_id")]
    pub basis_id: String,
    pub target_kind: String,
    pub target_id: String,
    pub revision: u64,
    pub lago_metric_codes: Vec<String>,
    pub pricing_basis: PricingBasis,
    pub basis_sha256: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    pub audit_event_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BracketOperator {
    Gt,
    Gte,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenCounter {
    Input,
    CacheRead,
    CacheWrite,
    PromptTokenCount,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextBracketDef {
    pub bracket_id: String,
    pub provider_route_scope: String,
    pub counter_expr: BTreeSet<TokenCounter>,
    pub operator: BracketOperator,
    pub threshold_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UtcMinuteWindow {
    pub start_minute: u16,
    pub end_minute_exclusive: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeepSeekCalendar {
    pub timezone: String,
    pub weekday_peak_windows: Vec<UtcMinuteWindow>,
    pub holiday_calendar_id: String,
    pub public_holidays: BTreeSet<NaiveDate>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub valid_from: DateTime<Utc>,
    /// Exclusive calendar coverage boundary; never infer next year's holidays.
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub valid_through: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectiveWindow {
    pub selector: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub start_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub end_at_exclusive: DateTime<Utc>,
}
