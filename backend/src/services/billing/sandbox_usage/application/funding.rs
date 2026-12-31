//! Fund an immutable price plan only inside the fact transaction. Each
//! predecessor keeps its sources. Only increases compete for today's grants.
use super::*;
use crate::{
    models::{
        billing_lago_carry::{BillingLagoCarry, COLLECTION_NAME as CARRY},
        billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS},
        credit_grant::{COLLECTION_NAME as GRANTS, CreditGrant, CreditGrantStatus},
        sandbox_usage::ApplicationDelivery,
        usage_meter::GrantConsumptionAllocation as Share,
    },
    services::billing::{
        funding::spendable_grant_filter,
        grants,
        lago_carry::cumulative_quantity,
        sandbox_runtime::eligibility::require_paid_wallet,
        sandbox_settings::CMA_SLUG,
        sandbox_standing::{RestrictionHistory, rules, unsupported_allowances},
        sandbox_usage::hold::contention,
        service_limits::{available_for_service, matching_rule},
        taxes::tax_half_up,
    },
};
use futures::TryStreamExt;
use mongodb::bson::{self, Document};

#[derive(serde::Deserialize)]
struct FundingSnapshot {
    wallet: BillingWallet,
    now: bson::DateTime,
}

async fn snapshot(
    db: &Database,
    owner: &str,
    tx: Option<&mut ClientSession>,
) -> Result<FundingSnapshot, Error> {
    let wallets = db.collection::<FundingSnapshot>(WALLETS);
    let read = wallets
        .find_one(doc! {"owner_id":owner,"balance_credits":{"$exists":true}})
        .projection(doc! {"_id":0,"wallet":"$$ROOT","now":"$$NOW"});
    match tx {
        Some(tx) => read.session(tx).await?,
        None => read.await?,
    }
    .ok_or(Error::Unavailable)
}

impl FactPlan {
    pub(in crate::services::billing::sandbox_usage) fn increases(&self) -> bool {
        self.metrics.iter().any(|m| {
            !m.replayed
                && m.application
                    .deliveries
                    .iter()
                    .any(|d| d.base > Credits::ZERO)
        })
    }

    pub(in crate::services::billing::sandbox_usage) fn check_buffer(
        &self,
        buffer: Credits,
    ) -> Result<(), Error> {
        // Never block a pure reversal of an older, larger application.
        if self.increases() {
            let full = self
                .metrics
                .iter()
                .flat_map(|m| &m.application.cumulative)
                .try_fold(Credits::ZERO, |sum, p| {
                    sum.checked_add(p.base)?.checked_add(p.tax)
                });
            if !full.is_ok_and(|d| rules::buffer_covers_fact(d, buffer)) {
                return Err(Error::Unavailable).hold(Reason::FactOverBuffer);
            }
        }
        Ok(())
    }

    pub(in crate::services::billing::sandbox_usage) async fn needs_authority(
        &self,
        db: &Database,
        ctx: ApplicationContext<'_>,
    ) -> Result<bool, Error> {
        if !self.increases() {
            return Ok(false);
        }
        // Keep previous shares until a release or new allocation needs proof.
        let mut adjustment = Credits::ZERO;
        for metric in self.metrics.iter().filter(|m| !m.replayed) {
            for delta in &metric.application.deliveries {
                let price = &metric.application.cumulative[delta.segment];
                let prior = metric.previous.get(delta.segment);
                let retained = prior.map(|p| p.grants.as_slice()).unwrap_or_default();
                let Some(split) = wallet_split(price, prior, retained)? else {
                    return Ok(true);
                };
                adjustment = adjustment
                    .checked_add(split.base_change)?
                    .checked_add(split.tax_change)?;
            }
        }
        if adjustment > Credits::ZERO {
            return Ok(true);
        }
        let FundingSnapshot { wallet, now } = snapshot(db, ctx.owner_id, None).await?;
        let active = grants::list_active_for_user(db, ctx.owner_id, now.to_chrono()).await?;
        let plan = rules::plan_cma(now.to_chrono(), ctx.service_id, &wallet, &active)?;
        Ok(!plan.grants.is_empty())
    }

    pub(in crate::services::billing::sandbox_usage) async fn fund(
        &mut self,
        db: &Database,
        tx: &mut ClientSession,
        ctx: ApplicationContext<'_>,
        authorized: bool,
    ) -> Result<(), Error> {
        let owner = ctx.owner_id;
        let service = ctx.service_id;
        // Use the database clock for the shared planner and for reversals.
        // A fast application clock must not discard a still-spendable gift.
        let FundingSnapshot { wallet, now } = snapshot(db, owner, Some(tx)).await?;
        if authorized {
            require_paid_wallet(&wallet).hold(Reason::DebitIneligible)?;
        }
        if self.increases()
            && !unsupported_allowances(db, tx, service, &[owner])
                .await?
                .is_empty()
        {
            return Err(Error::Unavailable).hold(Reason::PolicyUnproven);
        }
        // Return wallet first, then the last grant used. Release every
        // decrease before distributing any increases across the three metrics.
        for metric in self.metrics.iter_mut().filter(|m| !m.replayed) {
            for (price, prior) in metric
                .application
                .cumulative
                .iter_mut()
                .zip(&metric.previous)
            {
                if prior.grants.iter().any(|g| g.amount <= Credits::ZERO)
                    || prior
                        .wallet_base
                        .unwrap_or(prior.base)
                        .checked_add(Credits::checked_sum(prior.grants.iter().map(|g| g.amount))?)?
                        != prior.base
                {
                    return Err(Error::Unavailable).hold(Reason::LineageInvalid);
                }
                price.grants.clone_from(&prior.grants);
                price.wallet_base = prior.wallet_base;
                if price.base == prior.base {
                    price.tax = prior.tax;
                }
            }
            for delta in &mut metric.application.deliveries {
                let price = &mut metric.application.cumulative[delta.segment];
                let mut excess = -wallet_base(price.base, &price.grants)?;
                while excess > Credits::ZERO {
                    let last = price.grants.last_mut().ok_or(Error::Unavailable)?;
                    let amount = excess.min(last.amount);
                    if amount <= Credits::ZERO {
                        return Err(Error::Unavailable);
                    }
                    let reversal = Share {
                        operation_id: Uuid::new_v4().to_string(),
                        amount: -amount,
                        ..last.clone()
                    };
                    change_grant(db, tx, ctx, &reversal, now).await?;
                    delta.grants.push(reversal);
                    last.amount = last.amount.checked_sub(amount)?;
                    if last.amount == Credits::ZERO {
                        price.grants.pop();
                    }
                    excess = excess.checked_sub(amount)?;
                }
            }
        }

        let active: Vec<CreditGrant> = db
            .collection::<CreditGrant>(GRANTS)
            .find(grants::active_for_user_filter(owner, None))
            .session(&mut *tx)
            .await?
            .stream(&mut *tx)
            .try_collect()
            .await?;
        let mut plan = rules::plan_cma(now.to_chrono(), service, &wallet, &active)?;
        self.adjustment = Credits::ZERO;
        let mut gift = Credits::ZERO;
        for metric in self.metrics.iter_mut().filter(|m| !m.replayed) {
            for delta in &mut metric.application.deliveries {
                let price = &mut metric.application.cumulative[delta.segment];
                let prior = metric.previous.get(delta.segment);
                let mut needed = delta.base;
                for (grant, left) in &mut plan.grants {
                    if needed <= Credits::ZERO {
                        break;
                    }
                    let amount = needed.min(*left);
                    if amount == Credits::ZERO {
                        continue;
                    }
                    let share = Share {
                        operation_id: Uuid::new_v4().to_string(),
                        grant_id: grant.id.clone(),
                        service_limit_key: matching_rule(grant, Some(service), Some(CMA_SLUG))
                            .map(|r| r.key.clone()),
                        amount,
                    };
                    change_grant(db, tx, ctx, &share, now).await?;
                    *left = left.checked_sub(amount)?;
                    needed = needed.checked_sub(amount)?;
                    price.grants.push(share.clone());
                    delta.grants.push(share);
                }
                finish_split(price, prior, delta)?;
                gift =
                    gift.checked_add(Credits::checked_sum(delta.grants.iter().map(|g| g.amount))?)?;
                self.adjustment = self
                    .adjustment
                    .checked_add(delta.base)?
                    .checked_add(delta.tax)?;
                if price.wallet_base.is_some() {
                    carry(db, tx, owner, price, prior, delta).await?;
                }
            }
        }
        if !authorized && (gift > Credits::ZERO || self.adjustment > Credits::ZERO) {
            // A gift appeared after a wallet-only refund was admitted. Reprove.
            return Err(Error::Unavailable);
        }
        let at = now.to_chrono();
        if (gift > Credits::ZERO || self.adjustment > Credits::ZERO)
            && plan.reason_after(at, self.adjustment)?.is_restricted()
        {
            RestrictionHistory::remember(db, tx, owner, at.timestamp_millis()).await?;
        }
        Ok(())
    }
}

fn wallet_base(base: Credits, shares: &[Share]) -> Result<Credits, Error> {
    Ok(base.checked_sub(Credits::checked_sum(shares.iter().map(|g| g.amount))?)?)
}

struct WalletSplit {
    base: Credits,
    tax: Credits,
    base_change: Credits,
    tax_change: Credits,
}

// None means that some of the prior grant allocation must be returned.
fn wallet_split(
    price: &PricedQuantity,
    prior: Option<&PricedQuantity>,
    shares: &[Share],
) -> Result<Option<WalletSplit>, Error> {
    let base = wallet_base(price.base, shares)?;
    if base < Credits::ZERO {
        return Ok(None);
    }
    let tax = if base == Credits::ZERO {
        Credits::ZERO
    } else {
        tax_half_up(
            base,
            price
                .price
                .tax
                .as_ref()
                .ok_or(Error::Unavailable)?
                .rate_percent,
        )?
    };
    Ok(Some(WalletSplit {
        base,
        tax,
        base_change: base
            .checked_sub(prior.map_or(Credits::ZERO, |p| p.wallet_base.unwrap_or(p.base)))?,
        tax_change: tax.checked_sub(prior.map_or(Credits::ZERO, |p| p.tax))?,
    }))
}

fn finish_split(
    price: &mut PricedQuantity,
    prior: Option<&PricedQuantity>,
    delta: &mut ApplicationDelivery,
) -> Result<(), Error> {
    let split = wallet_split(price, prior, &price.grants)?.ok_or(Error::Unavailable)?;
    if !price.grants.is_empty() || price.wallet_base.is_some() {
        price.wallet_base = Some(split.base);
    }
    price.tax = split.tax;
    delta.base = split.base_change;
    delta.tax = split.tax_change;
    Ok(())
}

async fn change_grant(
    db: &Database,
    tx: &mut ClientSession,
    ctx: ApplicationContext<'_>,
    share: &Share,
    now: bson::DateTime,
) -> Result<(), Error> {
    let owner = ctx.owner_id;
    let id = &share.grant_id;
    #[derive(serde::Deserialize)]
    struct GrantSnapshot {
        grant: CreditGrant,
        #[serde(default)]
        reclaim_revision: i64,
    }
    let GrantSnapshot {
        grant,
        reclaim_revision,
    } = db
        .collection::<GrantSnapshot>(GRANTS)
        .find_one(doc! {"_id":id,"recipient_user_id":owner})
        .projection(doc! {"_id":0,"grant":"$$ROOT","reclaim_revision":1})
        .session(&mut *tx)
        .await?
        .ok_or(Error::Unavailable)?;
    if grant.active_settlement.is_some() {
        return Err(contention().into());
    }
    let spend = share.amount > Credits::ZERO;
    let mut filter = if spend {
        if available_for_service(&grant, Some(ctx.service_id), Some(CMA_SLUG))? < share.amount {
            return Err(contention().into());
        }
        spendable_grant_filter(id, share.amount)
    } else {
        doc! {"_id":id}
    };
    filter.extend(
        doc! {"recipient_user_id":owner,"active_settlement":null,"remaining":grant.remaining},
    );
    let rule = matching_rule(&grant, Some(ctx.service_id), Some(CMA_SLUG));
    if rule.map(|r| &r.key) != share.service_limit_key.as_ref()
        || grant.issued_ledgered_at.is_none()
        || !grants::service_scope_applies(&grant.scope, Some(ctx.service_id), Some(CMA_SLUG))
    {
        return Err(Error::Unavailable).hold(Reason::LineageInvalid);
    }
    let mut fields = doc! {"updated_at":now};
    if let Some(key) = &share.service_limit_key {
        let (index, rule) = grant
            .service_limits
            .iter()
            .enumerate()
            .find(|(_, r)| &r.key == key)
            .ok_or(Error::Unavailable)?;
        let consumed = rule.consumed.checked_add(share.amount)?;
        if consumed < Credits::ZERO || consumed.checked_add(rule.reserved)? > rule.limit {
            return Err(Error::Unavailable);
        }
        fields.insert(format!("service_limits.{index}.consumed"), consumed);
    }
    let revoked = reclaim_revision > 0
        || grant.revoke_requested_at.is_some()
        || grant.revoked_at.is_some()
        || grant.status == CreditGrantStatus::Revoked;
    let expired = (!spend && grant.expires_at.is_some_and(|end| end <= now.to_chrono()))
        || grant.status == CreditGrantStatus::Expired;
    if revoked || expired {
        if spend {
            return Err(Error::Unavailable);
        }
        // Preserve the original terminal movement for journal recovery.
        fields.insert(
            "written_off_returns",
            grant.written_off_returns.checked_sub(share.amount)?,
        );
        let kind = if revoked {
            "grant_revoked"
        } else {
            "grant_expired"
        };
        let postings = ledger::transfer(
            format!("writeoff:{kind}"),
            format!("grant:{id}"),
            -share.amount,
        );
        ledger::append_in_session(
            db,
            tx,
            ledger::exact_entry(
                owner,
                id,
                kind,
                format!("sandbox-writeoff:{}", share.operation_id),
                postings,
                None,
            ),
        )
        .await?;
    } else {
        let remaining = grant.remaining.checked_sub(share.amount)?;
        if remaining < grant.reserved
            || remaining > grant.amount.checked_sub(grant.transferred_out)?
        {
            return Err(Error::Unavailable);
        }
        fields.insert("remaining", remaining);
        if remaining == Credits::ZERO {
            fields.insert("status", "consumed");
            fields.insert("consumed_at", now);
        } else {
            fields.insert("status", "active");
            fields.insert("consumed_at", bson::Bson::Null);
        }
    }
    // Move just the test deadline to the database time, without sleeping
    // or racing a separate writer that would cause a write conflict.
    #[cfg(test)]
    if spend
        && EXPIRE_BEFORE_BOOKING
            .try_with(|target| *target == id.as_str())
            .unwrap_or(false)
    {
        db.collection::<Document>(GRANTS)
            .update_one(doc! {"_id":id}, vec![doc! {"$set":{"expires_at":"$$NOW"}}])
            .session(&mut *tx)
            .await?;
    }
    if db
        .collection::<Document>(GRANTS)
        .update_one(filter, doc! {"$set":fields})
        .session(tx)
        .await?
        .matched_count
        != 1
    {
        // If the deadline passed between selection and the guarded write,
        // abort all shares. The next attempt reads a new set of gifts.
        if spend {
            return Err(contention().into());
        }
        return Err(Error::Unavailable);
    }
    Ok(())
}

pub(super) async fn journal_grants(
    db: &Database,
    tx: &mut ClientSession,
    row: &UsageMeterRow,
    shares: &[Share],
) -> Result<(), Error> {
    for share in shares {
        let usage = format!("usage:{}", row.id);
        let grant = format!("grant:{}", share.grant_id);
        let postings = if share.amount > Credits::ZERO {
            ledger::transfer(usage, grant, share.amount)
        } else {
            ledger::transfer(grant, usage, -share.amount)
        };
        let entry = ledger::exact_entry(
            &row.billing_owner_id,
            &share.grant_id,
            "grant_consumed",
            format!("sandbox-grant:{}", share.operation_id),
            postings,
            Some(row),
        );
        ledger::append_in_session(db, tx, entry).await?;
    }
    Ok(())
}

/// Whole wallet-only predecessors already emitted exact units. Include those
/// units once in the opening balance when a segment first switches to a split.
async fn carry(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    price: &PricedQuantity,
    prior: Option<&PricedQuantity>,
    delta: &mut ApplicationDelivery,
) -> Result<(), Error> {
    let code = &price.price.lago_metric_code;
    let rate = price.price.rate;
    let id = fingerprint(&("sandbox-raw", owner, code, rate))?;
    let rows = db.collection::<BillingLagoCarry>(CARRY);
    let key = doc! {"_id":&id};
    let saved = rows.find_one(key.clone()).session(&mut *tx).await?;
    let mut total = saved.as_ref().map_or(Credits::ZERO, |r| r.wallet_total);
    let (mut sent, residue) = cumulative_quantity(total, rate)?;
    if let Some(row) = saved
        && (row.owner_id != owner
            || row.metric_code != *code
            || row.rate != rate
            || row.emitted_quantity_micros != sent.to_string()
            || row.remainder_numerator != residue.to_string())
    {
        return Err(Error::Unavailable);
    }
    if let Some(p) = prior.filter(|p| p.wallet_base.is_none()) {
        total = total.checked_add(p.base)?;
        sent = cumulative_quantity(total, rate)?.0;
    }
    let wallet_total = total.checked_add(delta.base)?;
    let (emitted, remainder) = cumulative_quantity(wallet_total, rate)?;
    delta.wallet_quantity_micros = Some(
        (emitted - sent)
            .try_into()
            .map_err(|_| Error::Unavailable)?,
    );
    delta.carry_id = Some(id.clone());
    rows.replace_one(
        key,
        BillingLagoCarry {
            id,
            owner_id: owner.into(),
            metric_code: code.clone(),
            rate,
            wallet_total,
            emitted_quantity_micros: emitted.to_string(),
            remainder_numerator: remainder.to_string(),
            updated_at: Utc::now(),
        },
    )
    .upsert(true)
    .session(tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_tax_before_split_and_cumulative_wallet_tax_afterwards() {
        let c = Credits::from_whole;
        let mut tax = crate::services::billing::taxes::zero_snapshot();
        tax.rate_percent = c(10);
        let segment = PriceSegment {
            start_ms: 0,
            end_ms: 1000,
            rate_card_id: "rate".into(),
            rate_card_version: 1,
            lago_metric_code: "cpu".into(),
            rate: c(1),
            tax: Some(tax),
        };
        let mut price = pricing::price(0, 1000, 7, vec![segment]).unwrap().remove(0);
        assert!(!rules::buffer_covers_fact(
            price.base.checked_add(price.tax).unwrap(),
            c(7)
        ));
        price.grants.push(Share {
            operation_id: "op".into(),
            grant_id: "gift".into(),
            service_limit_key: None,
            amount: c(4),
        });
        let mut change = ApplicationDelivery {
            row_id: String::new(),
            segment: 0,
            quantity: 7,
            base: c(7),
            tax: price.tax,
            carry_id: None,
            wallet_quantity_micros: None,
            grants: Vec::new(),
        };
        finish_split(&mut price, None, &mut change).unwrap();
        assert_eq!(change.base, c(3));
        assert_eq!(change.tax, Credits::from_micros(300_000));
        let previous = price.clone();
        price.base = c(2);
        price.grants[0].amount = c(2);
        finish_split(&mut price, Some(&previous), &mut change).unwrap();
        assert_eq!(change.base, c(-3));
        assert_eq!(change.tax, Credits::from_micros(-300_000));
    }
}
