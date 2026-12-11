//! Numeric invoice presentation facts; no mutable buyer or seller identity.
use super::credits::Credits;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
pub const RATES: &str = "billing_fx_rates";
pub const SNAPSHOTS: &str = "billing_invoice_fx_snapshots";
#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct BillingFxRate {
    #[serde(rename = "_id")]
    pub id: String,
    pub base_currency: String,
    pub quote_currency: String,
    #[serde(with = "super::credits::whole")]
    pub rate: Credits,
    pub effective_date: String,
    pub source: String,
    pub status: String,
    pub automatic: bool,
    pub superseded_by_id: Option<String>,
    pub supersede_reason: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
}
#[derive(Clone, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct SgdInvoiceEquivalent {
    pub currency: String,
    pub fx_rate_id: String,
    pub fx_rate: String,
    pub fx_effective_date: String,
    pub fx_source: String,
    pub rounding_mode: String,
    pub subtotal_cents: i64,
    pub tax_cents: i64,
    pub rounding_adjustment_cents: i64,
    pub total_cents: i64,
    pub prepaid_credits_applied_cents: i64,
    pub amount_due_cents: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InvoiceUsdAmounts {
    #[serde(with = "super::credits::whole")]
    pub subtotal: Credits,
    #[serde(with = "super::credits::whole")]
    pub tax_total: Credits,
    #[serde(with = "super::credits::whole")]
    pub total: Credits,
    #[serde(with = "super::credits::whole")]
    pub prepaid_credits_applied: Credits,
    #[serde(with = "super::credits::whole")]
    pub amount_due: Credits,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InvoiceFxFacts {
    pub fx_rate_id: String,
    pub sgd: SgdInvoiceEquivalent,
    pub usd: InvoiceUsdAmounts,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub computed_at: DateTime<Utc>,
    pub correction_reason: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BillingInvoiceFxSnapshot {
    #[serde(rename = "_id")]
    pub id: String,
    pub lago_invoice_id: String,
    pub owner_id: String,
    pub invoice_number: String,
    pub issuing_date: String,
    pub applied_sg_tax_codes: Vec<String>,
    pub current: InvoiceFxFacts,
    pub history: Vec<InvoiceFxFacts>,
    pub revision: i64,
}
