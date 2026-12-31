//! No I/O or clock reads. Only settled consumption reduces these sources.
use super::super::{
    grants::service_scope_applies, sandbox_settings::CMA_SLUG, service_limits::matching_rule,
};
use super::unknown;
use crate::{
    errors::AppResult,
    models::{
        billing_wallet::BillingWallet,
        credit_grant::{CreditGrant, CreditGrantStatus},
        credits::Credits,
    },
};
use chrono::{DateTime, Duration, Utc};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    #[default]
    NotBilled,
    Ok,
    CreditsExhausted,
    WalletOnHold,
}

impl Reason {
    pub(crate) fn is_restricted(self) -> bool {
        matches!(self, Self::CreditsExhausted | Self::WalletOnHold)
    }
}

/// Only a published return to normal ends the current restriction. A lost start
/// is never guessed, and it never keeps a person with credit restricted.
pub(super) fn restriction_start(
    previous: Reason,
    start: Option<i64>,
    next: Reason,
    revision: i64,
) -> AppResult<Option<i64>> {
    match (previous.is_restricted(), next.is_restricted()) {
        (true, true) => start
            .filter(|s| (1..=revision).contains(s))
            .map(Some)
            .ok_or_else(unknown),
        (false, true) => Ok(Some(revision)),
        (_, false) => Ok(None),
    }
}

#[derive(Clone, Copy)]
pub(super) struct Answer {
    pub reason: Reason,
    pub threshold: Option<Credits>,
    pub until: DateTime<Utc>,
}

impl Answer {
    pub fn excluded(now: DateTime<Utc>) -> Self {
        Self {
            reason: Reason::NotBilled,
            threshold: None,
            until: now + Duration::minutes(5),
        }
    }
}

pub(crate) struct Plan<'a> {
    pub grants: Vec<(&'a CreditGrant, Credits)>,
    wallet: Credits,
    on_hold: bool,
    synced_at: DateTime<Utc>,
}

pub(crate) fn plan_cma<'a>(
    now: DateTime<Utc>,
    service: &str,
    wallet: &BillingWallet,
    grants: &'a [CreditGrant],
) -> AppResult<Plan<'a>> {
    let mut eligible = Vec::new();
    for grant in grants {
        if grant.recipient_user_id != wallet.owner_id
            || grant.status != CreditGrantStatus::Active
            || grant.issued_ledgered_at.is_none()
            || grant.revoke_requested_at.is_some()
            || grant.revoked_at.is_some()
            || grant.expires_at.is_some_and(|end| end <= now)
            || !service_scope_applies(&grant.scope, Some(service), Some(CMA_SLUG))
        {
            continue;
        }
        let mut amount = grant.remaining;
        if let Some(rule) = matching_rule(grant, Some(service), Some(CMA_SLUG)) {
            amount = amount.min(rule.limit.checked_sub(rule.consumed)?);
        }
        if amount > Credits::ZERO {
            eligible.push((grant, amount));
        }
    }
    eligible.sort_by_key(|(g, _)| (g.expires_at.is_none(), g.expires_at, g.created_at, &g.id));
    let settled = wallet
        .balance_credits
        .checked_sub(wallet.pending_lago_debits)?
        .checked_sub(wallet.pending_topup_expiry_credits)?
        .checked_sub(wallet.pending_transfer_out_credits)?;
    Ok(Plan {
        grants: eligible,
        wallet: settled,
        on_hold: super::super::sandbox_runtime::eligibility::wallet_on_hold(wallet),
        synced_at: wallet.balance_synced_at,
    })
}

impl Plan<'_> {
    // Local settlement uses the journal even while Lago delivery is pending.
    pub(super) fn restricted(&self) -> AppResult<bool> {
        Ok(self.reason(self.total()?).is_restricted())
    }

    // An unchanged pair validates this observation only. Never extend the
    // shared balance timestamp or accept a snapshot from the future.
    pub(super) fn confirmed(&mut self, at: DateTime<Utc>) -> AppResult<()> {
        if at < self.synced_at {
            return Err(unknown());
        }
        self.synced_at = at;
        Ok(())
    }

    pub fn fresh_until(&self, at: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let end = self.synced_at.checked_add_signed(Duration::minutes(5))?;
        (self.synced_at <= at && at < end).then_some(end)
    }

    fn total(&self) -> AppResult<Credits> {
        Ok(
            Credits::checked_sum(self.grants.iter().map(|(_, amount)| *amount))?
                .checked_add(self.wallet)?,
        )
    }

    fn reason(&self, credit: Credits) -> Reason {
        if self.on_hold {
            Reason::WalletOnHold
        } else if credit > Credits::ZERO {
            Reason::Ok
        } else {
            Reason::CreditsExhausted
        }
    }

    /// The transaction already deducted its grant shares from this plan.
    /// Drop gifts that expired during the write. A forecast of low credit
    /// must never open a restriction before the crossing.
    pub fn reason_after(mut self, at: DateTime<Utc>, adjustment: Credits) -> AppResult<Reason> {
        self.grants
            .retain(|(g, _)| g.expires_at.is_none_or(|end| end > at));
        self.wallet = self.wallet.checked_sub(adjustment)?;
        Ok(self.reason(self.total()?))
    }

    pub(super) fn answer(
        &self,
        now: DateTime<Utc>,
        spent: Credits,
        limit: Credits,
        entry: Option<Credits>,
    ) -> AppResult<Answer> {
        let mut until = self.fresh_until(now).ok_or_else(unknown)?;
        let credit = self.total()?;
        let reason = self.reason(credit);
        let threshold = spent.max(limit);
        // Ordered expiries can cross the low threshold before removing the
        // last support. Ignore expiries that leave both decisions unchanged.
        let horizon = now + Duration::minutes(10);
        let mut remaining = credit;
        for (grant, amount) in &self.grants {
            let Some(end) = grant.expires_at.filter(|t| *t <= horizon) else {
                break;
            };
            let after = remaining.checked_sub(*amount)?;
            if (remaining > threshold && after <= threshold) || self.reason(after) != reason {
                until = until.min(end);
            }
            remaining = after;
        }
        // A rising hour of spend can still require low at twice the old limit.
        // Clearing then re-entering on the next read would publish two hints.
        let low = remaining <= threshold;
        let threshold = match entry {
            Some(frozen) if low || credit.pico() < 2 * frozen.pico() => Some(frozen),
            Some(_) => None,
            None => low.then_some(threshold),
        };
        Ok(Answer {
            reason,
            threshold,
            until,
        })
    }
}

/// Check the entire revised fact at wallet tax, before allocating any gifts.
/// Zero-cost facts can also remove an earlier charge.
pub(crate) fn buffer_covers_fact(full_taxed: Credits, buffer: Credits) -> bool {
    full_taxed >= Credits::ZERO && full_taxed <= buffer
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(crate) struct Restriction {
    pub start_ms: i64,
    pub end_ms: Option<i64>,
}

/// Paused-disk policy. A single millisecond of overlap waives the whole
/// interval. Missing recovery time leaves the period open.
pub(crate) fn is_usage_waived(
    [cpu, memory, disk]: [u64; 3],
    uptime_ms: u64,
    start_ms: i64,
    end_ms: i64,
    periods: &[Restriction],
    previously_waived: bool,
) -> bool {
    disk > 0
        && cpu == 0
        && memory == 0
        && uptime_ms == 0
        && (previously_waived
            || periods
                .iter()
                .any(|p| p.start_ms < end_ms && p.end_ms.is_none_or(|end| start_ms < end)))
}
