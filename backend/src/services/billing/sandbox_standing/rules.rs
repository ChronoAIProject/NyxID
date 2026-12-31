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
}

/// Only a published return to normal ends the current restriction.
pub(super) fn restriction_start(
    previous: Reason,
    start: Option<i64>,
    next: Reason,
    revision: i64,
) -> AppResult<Option<i64>> {
    if previous == Reason::CreditsExhausted && start.is_none_or(|s| s <= 0 || s > revision) {
        return Err(unknown());
    }
    Ok(match (previous, next) {
        (Reason::CreditsExhausted, Reason::CreditsExhausted) => start,
        (_, Reason::CreditsExhausted) => Some(revision),
        _ => None,
    })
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

pub(super) struct Plan<'a> {
    grants: Vec<(&'a CreditGrant, Credits)>,
    wallet: Credits,
    fresh_until: DateTime<Utc>,
}

pub(super) fn plan_cma<'a>(
    now: DateTime<Utc>,
    service: &str,
    wallet: &BillingWallet,
    grants: &'a [CreditGrant],
) -> AppResult<Plan<'a>> {
    let fresh_until = wallet
        .balance_synced_at
        .checked_add_signed(Duration::minutes(5))
        .ok_or_else(unknown)?;
    if now < wallet.balance_synced_at || now >= fresh_until {
        return Err(unknown());
    }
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
        wallet: settled.max(Credits::ZERO),
        fresh_until,
    })
}

impl Plan<'_> {
    fn total(&self) -> AppResult<Credits> {
        Ok(
            Credits::checked_sum(self.grants.iter().map(|(_, amount)| *amount))?
                .checked_add(self.wallet)?,
        )
    }

    pub fn answer(
        &self,
        now: DateTime<Utc>,
        spent: Credits,
        limit: Credits,
        entry: Option<Credits>,
    ) -> AppResult<Answer> {
        let credit = self.total()?;
        // The last eligible grant carries the yes only if the wallet cannot.
        let end = self
            .grants
            .last()
            .filter(|_| self.wallet == Credits::ZERO)
            .and_then(|(g, _)| g.expires_at);
        let risk = end.is_some_and(|t| t <= now + Duration::minutes(10));
        let threshold = spent.max(limit);
        // A rising hour of spend can still require low at twice the old limit.
        // Clearing then re-entering on the next read would publish two hints.
        let low = risk || credit <= threshold;
        let threshold = match entry {
            Some(frozen) if low || credit.pico() < 2 * frozen.pico() => Some(frozen),
            Some(_) => None,
            None => low.then_some(threshold),
        };
        Ok(Answer {
            reason: if credit > Credits::ZERO {
                Reason::Ok
            } else {
                Reason::CreditsExhausted
            },
            threshold,
            until: end.map_or(self.fresh_until, |t| t.min(self.fresh_until)),
        })
    }
}
