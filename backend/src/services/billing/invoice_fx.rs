//! Deterministic, exact-decimal USD/SGD presentation and explicit corrections.
use super::{bill::UsageInvoice, lago_client::LagoApi};
use crate::{
    config::AppConfig,
    errors::{AppError, AppResult},
    models::{
        billing_fx::{
            BillingFxRate, BillingInvoiceFxSnapshot, InvoiceFxFacts, InvoiceUsdAmounts, RATES,
            SNAPSHOTS, SgdInvoiceEquivalent,
        },
        credits::{Credits, SCALE},
    },
    services::{
        audit_service::{self, AuditActor},
        transaction_service,
    },
};
use bson::{Document, doc};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use mongodb::Database;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
pub const FX_SNAPSHOT_GRACE_DAYS: i64 = 3;
fn invalid() -> AppError {
    AppError::BillingProviderUnavailable(
        "Invoice FX source amounts are invalid or inconsistent".into(),
    )
}
fn date(s: &str) -> AppResult<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .filter(|d| d.format("%Y-%m-%d").to_string() == s)
        .ok_or_else(|| AppError::ValidationError("Invalid FX date; expected YYYY-MM-DD".into()))
}
pub fn cutoff(issuing_date: &str) -> AppResult<DateTime<Utc>> {
    let d = date(issuing_date)?
        .checked_add_signed(Duration::days(1 + FX_SNAPSHOT_GRACE_DAYS))
        .ok_or_else(invalid)?;
    Ok(d.and_hms_opt(0, 0, 0).ok_or_else(invalid)?.and_utc())
}
pub fn applicable(invoice: &UsageInvoice, c: &AppConfig) -> bool {
    invoice.currency == "USD"
        && invoice
            .taxes
            .iter()
            .any(|t| t.amount > Credits::ZERO && c.billing_sg_gst_tax_codes.contains(&t.code))
        && (c.billing_sg_entity_codes.is_empty()
            || invoice
                .billing_entity_code
                .as_ref()
                .is_some_and(|e| c.billing_sg_entity_codes.contains(e)))
}
fn convert(amount: Credits, rate: Credits) -> AppResult<i64> {
    // Divide before multiplying so every valid i64 cent result is reachable,
    // including amounts beyond JavaScript's safe-integer range. The remainder
    // retains the exact half-up decision; no pico amount is truncated.
    let denominator = SCALE.checked_mul(SCALE / 100).ok_or_else(invalid)?;
    if amount < Credits::ZERO || rate <= Credits::ZERO || rate > Credits::from_whole(100) {
        return Err(invalid());
    }
    let whole = (amount.pico() / denominator)
        .checked_mul(rate.pico())
        .ok_or_else(invalid)?;
    let remainder = (amount.pico() % denominator)
        .checked_mul(rate.pico())
        .and_then(|v| v.checked_add(denominator / 2))
        .ok_or_else(invalid)?
        / denominator;
    whole
        .checked_add(remainder)
        .ok_or_else(invalid)?
        .try_into()
        .map_err(|_| invalid())
}
pub fn derive(invoice: &UsageInvoice, rate: &BillingFxRate) -> AppResult<InvoiceFxFacts> {
    if [
        invoice.subtotal,
        invoice.tax_total,
        invoice.total,
        invoice.prepaid_credits_applied,
        invoice.amount_due,
    ]
    .into_iter()
    .any(|a| a < Credits::ZERO)
        || invoice
            .subtotal
            .checked_add(invoice.tax_total)
            .map_err(|_| invalid())?
            != invoice.total
        || invoice.prepaid_credits_applied > invoice.total
        || invoice.amount_due > invoice.total
        || rate.rate <= Credits::ZERO
    {
        return Err(invalid());
    }
    let subtotal = convert(invoice.subtotal, rate.rate)?;
    let tax = convert(invoice.tax_total, rate.rate)?;
    let total = convert(invoice.total, rate.rate)?;
    let adjustment = total
        .checked_sub(subtotal)
        .and_then(|v| v.checked_sub(tax))
        .ok_or_else(invalid)?;
    Ok(InvoiceFxFacts {
        fx_rate_id: rate.id.clone(),
        sgd: SgdInvoiceEquivalent {
            currency: "SGD".into(),
            fx_rate_id: rate.id.clone(),
            fx_rate: rate.rate.to_string(),
            fx_effective_date: rate.effective_date.clone(),
            fx_source: rate.source.clone(),
            rounding_mode: "half_up_per_line".into(),
            subtotal_cents: subtotal,
            tax_cents: tax,
            rounding_adjustment_cents: adjustment,
            total_cents: total,
            prepaid_credits_applied_cents: convert(invoice.prepaid_credits_applied, rate.rate)?,
            amount_due_cents: convert(invoice.amount_due, rate.rate)?,
        },
        usd: InvoiceUsdAmounts {
            subtotal: invoice.subtotal,
            tax_total: invoice.tax_total,
            total: invoice.total,
            prepaid_credits_applied: invoice.prepaid_credits_applied,
            amount_due: invoice.amount_due,
        },
        computed_at: Utc::now(),
        correction_reason: None,
    })
}
async fn missing(db: &Database, id: &str, active: bool) -> AppResult<()> {
    // Reuse the existing diagnostic collection and its non-personal disposition.
    let key = format!("billing_invoice_fx_missing:{id}");
    db.collection::<Document>(crate::models::startup_diagnostic::COLLECTION_NAME).update_one(doc!{"_id":&key},doc!{"$set":{"code":"billing_invoice_fx_missing","active":active,"severity":"action","summary":"An invoice has no eligible SGD exchange rate","detail":"The FX cutoff has passed without an eligible USD to SGD rate","remediation":"Create rates before the documented cutoff, or explicitly rederive this invoice with a named rate and reason","detected_at":bson::DateTime::now(),"updated_at":bson::DateTime::now(),"resolved_at":if active {bson::Bson::Null}else{bson::Bson::DateTime(bson::DateTime::now())},"technical_details":bson::Bson::Null}}).upsert(true).await?;
    Ok(())
}
pub async fn snapshot(
    db: &Database,
    owner: &str,
    invoice: &UsageInvoice,
    c: &AppConfig,
) -> AppResult<Option<BillingInvoiceFxSnapshot>> {
    let rows = db.collection::<BillingInvoiceFxSnapshot>(SNAPSHOTS);
    if let Some(existing) = rows
        .find_one(doc! {"lago_invoice_id":&invoice.id,"owner_id":owner})
        .await?
    {
        return Ok(Some(existing));
    }
    if !applicable(invoice, c) {
        return Ok(None);
    }
    let end = cutoff(&invoice.issuing_date)?;
    if Utc::now() < end {
        return Ok(None);
    }
    let from = date(&invoice.issuing_date)?
        .checked_sub_signed(Duration::days(i64::from(c.billing_fx_max_age_days)))
        .ok_or_else(invalid)?
        .format("%Y-%m-%d")
        .to_string();
    // Superseding metadata never changes automatic eligibility. Corrections
    // are explicit-only, so lazy first views are stable across corrections too.
    let rate=db.collection::<BillingFxRate>(RATES).find_one(doc!{"base_currency":"USD","quote_currency":"SGD","automatic":true,"effective_date":{"$lte":&invoice.issuing_date,"$gte":from},"created_at":{"$lt":bson::DateTime::from_chrono(end)}}).sort(doc!{"effective_date":-1}).await?;
    let Some(rate) = rate else {
        missing(db, &invoice.id, true).await?;
        return Ok(None);
    };
    let current = match derive(invoice, &rate) {
        Ok(facts) => facts,
        Err(e) => {
            missing(db, &invoice.id, true).await?;
            return Err(e);
        }
    };
    let candidate = BillingInvoiceFxSnapshot {
        id: Uuid::new_v4().to_string(),
        lago_invoice_id: invoice.id.clone(),
        owner_id: owner.into(),
        invoice_number: invoice.number.clone(),
        issuing_date: invoice.issuing_date.clone(),
        applied_sg_tax_codes: invoice
            .taxes
            .iter()
            .filter(|t| t.amount > Credits::ZERO && c.billing_sg_gst_tax_codes.contains(&t.code))
            .map(|t| t.code.clone())
            .collect(),
        current,
        history: vec![],
        revision: 1,
    };
    let result = rows
        .update_one(
            doc! {"lago_invoice_id":&invoice.id},
            doc! {"$setOnInsert":bson::to_document(&candidate).map_err(|_|invalid())?},
        )
        .upsert(true)
        .await;
    if let Err(e) = result {
        if !super::provisioning::is_duplicate_key_error(&e) {
            return Err(e.into());
        }
    }
    missing(db, &invoice.id, false).await?;
    Ok(rows
        .find_one(doc! {"lago_invoice_id":&invoice.id,"owner_id":owner})
        .await?)
}
#[derive(Clone, Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateRate {
    pub base_currency: String,
    pub quote_currency: String,
    pub rate_decimal: String,
    pub effective_date: String,
    pub source: String,
}
fn validate(input: &CreateRate) -> AppResult<Credits> {
    let rate: Credits = input
        .rate_decimal
        .parse()
        .map_err(|_| AppError::ValidationError("Invalid FX rate".into()))?;
    date(&input.effective_date)?;
    if input.base_currency != "USD"
        || input.quote_currency != "SGD"
        || rate <= Credits::ZERO
        || rate > Credits::from_whole(100)
        || input.source.trim().is_empty()
        || input.source.len() > 200
        || input.source.chars().any(char::is_control)
    {
        return Err(AppError::ValidationError(
            "Invalid USD to SGD rate or source".into(),
        ));
    }
    Ok(rate)
}
pub async fn list(db: &Database) -> AppResult<Vec<BillingFxRate>> {
    use futures::TryStreamExt;
    Ok(db
        .collection::<BillingFxRate>(RATES)
        .find(doc! {})
        .sort(doc! {"effective_date":-1,"created_at":-1})
        .limit(200)
        .await?
        .try_collect()
        .await?)
}
struct RateWrite<'a> {
    db: &'a Database,
    input: CreateRate,
    rate: Credits,
    id: String,
    old: Option<String>,
    reason: Option<String>,
    actor: &'a AuditActor,
    key: &'a [u8],
}
pub async fn create(
    db: &Database,
    input: CreateRate,
    actor: &AuditActor,
    key: &[u8],
) -> AppResult<BillingFxRate> {
    let rate = validate(&input)?;
    let result = write_rate(RateWrite {
        db,
        input,
        rate,
        id: Uuid::new_v4().to_string(),
        old: None,
        reason: None,
        actor,
        key,
    })
    .await;
    match result {
        Err(AppError::DatabaseError(e)) if super::provisioning::is_duplicate_key_error(&e) => Err(
            AppError::Conflict("FX date already exists; use explicit supersession".into()),
        ),
        other => other,
    }
}
async fn write_rate(c: RateWrite<'_>) -> AppResult<BillingFxRate> {
    transaction_service::run_db_only(c.db,&c,|tx,c|Box::pin(async move {
        let rows=c.db.collection::<BillingFxRate>(RATES);
        let status="active";
        if let Some(old)=&c.old {
            if rows.update_one(doc!{"_id":old,"status":"active"},doc!{"$set":{"status":"superseded","superseded_by_id":&c.id,"supersede_reason":&c.reason}}).session(&mut *tx).await?.matched_count!=1 {return Err(AppError::Conflict("FX rate is already superseded or unavailable".into()));}
        } else if rows.find_one(doc!{"base_currency":"USD","quote_currency":"SGD","effective_date":&c.input.effective_date,"automatic":true}).session(&mut *tx).await?.is_some() {return Err(AppError::Conflict("FX date already exists; use explicit supersession".into()));}
        let value=BillingFxRate{id:c.id.clone(),base_currency:"USD".into(),quote_currency:"SGD".into(),rate:c.rate,effective_date:c.input.effective_date.clone(),source:c.input.source.trim().into(),status:status.into(),automatic:c.old.is_none(),superseded_by_id:None,supersede_reason:None,created_at:Utc::now()};
        rows.insert_one(&value).session(&mut *tx).await?;
        audit_service::log_actor_event_in_session(c.db,tx,c.key,c.actor,if c.old.is_some(){"billing_fx_rate_superseded"}else{"billing_fx_rate_created"},serde_json::json!({"fx_rate_id":c.id,"previous_rate_id":c.old,"effective_date":value.effective_date,"reason":c.reason})).await?;Ok(value)
    })).await
}
#[derive(Clone, Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SupersedeRate {
    pub rate_decimal: String,
    pub reason: String,
}
#[derive(Debug, Serialize, ToSchema)]
pub struct SupersedeResponse {
    pub superseded_rate_id: String,
    pub replacement_rate: BillingFxRate,
    pub affected_snapshot_invoice_ids: Vec<String>,
}
fn reason(s: &str) -> AppResult<()> {
    if s.trim().is_empty() || s.len() > 500 || s.chars().any(char::is_control) {
        return Err(AppError::ValidationError(
            "A bounded correction reason is required".into(),
        ));
    }
    Ok(())
}
pub async fn supersede(
    db: &Database,
    id: &str,
    input: SupersedeRate,
    actor: &AuditActor,
    key: &[u8],
) -> AppResult<SupersedeResponse> {
    reason(&input.reason)?;
    let old = db
        .collection::<BillingFxRate>(RATES)
        .find_one(doc! {"_id":id})
        .await?
        .ok_or_else(|| AppError::NotFound("FX rate not found".into()))?;
    let new = CreateRate {
        base_currency: old.base_currency,
        quote_currency: old.quote_currency,
        rate_decimal: input.rate_decimal,
        effective_date: old.effective_date,
        source: old.source,
    };
    let rate = validate(&new)?;
    let replacement = write_rate(RateWrite {
        db,
        input: new,
        rate,
        id: Uuid::new_v4().to_string(),
        old: Some(id.into()),
        reason: Some(input.reason),
        actor,
        key,
    })
    .await?;
    use futures::TryStreamExt;
    let snapshots: Vec<Document> = db
        .collection::<Document>(SNAPSHOTS)
        .find(doc! {"current.fx_rate_id":id})
        .projection(doc! {"lago_invoice_id":1})
        .await?
        .try_collect()
        .await?;
    Ok(SupersedeResponse {
        superseded_rate_id: id.into(),
        replacement_rate: replacement,
        affected_snapshot_invoice_ids: snapshots
            .into_iter()
            .filter_map(|s| s.get_str("lago_invoice_id").ok().map(str::to_owned))
            .collect(),
    })
}
#[derive(Clone, Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Rederive {
    pub lago_invoice_ids: Vec<String>,
    pub fx_rate_id: String,
    pub reason: String,
}
pub async fn rederive(
    db: &Database,
    lago: &dyn LagoApi,
    c: &AppConfig,
    input: Rederive,
    actor: &AuditActor,
    key: &[u8],
) -> AppResult<Vec<String>> {
    reason(&input.reason)?;
    if input.lago_invoice_ids.is_empty() || input.lago_invoice_ids.len() > 20 {
        return Err(AppError::ValidationError(
            "Name one to twenty invoices for explicit correction".into(),
        ));
    }
    let rate = db
        .collection::<BillingFxRate>(RATES)
        .find_one(doc! {"_id":&input.fx_rate_id})
        .await?
        .ok_or_else(|| AppError::NotFound("FX rate not found".into()))?;
    let mut batch = Vec::new();
    let mut unique = std::collections::HashSet::new();
    for id in &input.lago_invoice_ids {
        if id.len() > 200 || id.is_empty() || id.chars().any(char::is_control) || !unique.insert(id)
        {
            return Err(AppError::ValidationError(
                "Invoice IDs must be unique and bounded".into(),
            ));
        }
        let raw = lago
            .invoice_detail(id)
            .await?
            .ok_or_else(|| AppError::NotFound("Invoice not found".into()))?;
        if raw["lago_id"].as_str() != Some(id.as_str()) {
            return Err(invalid());
        }
        let owner = raw
            .pointer("/customer/external_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(invalid)?
            .to_owned();
        let mut projected = super::bill::project_invoices(
            &serde_json::json!({"invoices":[raw],"meta":{"total_count":1}}),
            &owner,
        )?;
        let invoice = projected.invoices.pop().ok_or_else(invalid)?;
        if !applicable(&invoice, c) {
            return Err(AppError::ValidationError(
                "Invoice is not eligible for an SGD summary".into(),
            ));
        }
        date(&invoice.issuing_date)?;
        let mut facts = derive(&invoice, &rate)?;
        facts.correction_reason = Some(input.reason.clone());
        batch.push((owner, invoice, facts));
    }
    // Fetch/eligibility/arithmetic prevalidation precedes every write. The bounded
    // batch, histories, diagnostics and audits then commit in one local transaction.
    let ctx = (
        db,
        batch,
        actor,
        key,
        input.reason,
        &c.billing_sg_gst_tax_codes,
    );
    transaction_service::run_db_only(db, &ctx, |tx, ctx| Box::pin(async move {
        let (db, batch, actor, key, reason, sg_codes) = ctx;
        let rows = db.collection::<BillingInvoiceFxSnapshot>(SNAPSHOTS);
        for (owner, invoice, facts) in batch {
            let previous = rows.find_one(doc!{"lago_invoice_id":&invoice.id})
                .session(&mut *tx).await?;
            let snapshot = if let Some(mut p) = previous {
                if p.owner_id != *owner { return Err(AppError::Conflict("Invoice owner changed".into())); }
                p.history.push(p.current);
                p.current = facts.clone();
                p.revision = p.revision.checked_add(1).ok_or_else(invalid)?;
                p
            } else {
                BillingInvoiceFxSnapshot {
                    id: Uuid::new_v4().to_string(), lago_invoice_id: invoice.id.clone(), owner_id: owner.clone(),
                    invoice_number: invoice.number.clone(), issuing_date: invoice.issuing_date.clone(),
                    applied_sg_tax_codes: invoice.taxes.iter().filter(|t|t.amount > Credits::ZERO && sg_codes.contains(&t.code)).map(|t|t.code.clone()).collect(),
                    current: facts.clone(), history: vec![], revision: 1,
                }
            };
            if snapshot.history.len() > 100 { return Err(AppError::Conflict("Invoice correction history limit reached".into())); }
            rows.replace_one(doc!{"lago_invoice_id":&invoice.id}, &snapshot).upsert(true).session(&mut *tx).await?;
            audit_service::log_actor_event_in_session(db, tx, key, actor, "billing_invoice_fx_rederived",
                serde_json::json!({"lago_invoice_id":invoice.id,"fx_rate_id":facts.fx_rate_id,"revision":snapshot.revision,"reason":reason})).await?;
            db.collection::<Document>(crate::models::startup_diagnostic::COLLECTION_NAME)
                .update_one(doc!{"_id":format!("billing_invoice_fx_missing:{}",invoice.id)},
                    doc!{"$set":{"active":false,"resolved_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}})
                .session(&mut *tx).await?;
        }
        Ok(batch.iter().map(|(_, i, _)|i.id.clone()).collect())
    })).await
}
