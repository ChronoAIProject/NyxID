use super::recovery_batch::{self, Failures};
use crate::models::credits::Credits;
use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};
use futures::TryStreamExt;
use mongodb::bson::{self, Bson, doc};
use mongodb::options::{FindOneAndUpdateOptions, ReturnDocument};
use uuid::Uuid;

use crate::errors::{AppError, AppResult};
use crate::models::billing_ledger::BillingLedgerEventType;
use crate::models::billing_target::BillingTargetKind;
use crate::models::credit_grant::{
    COLLECTION_NAME as CREDIT_GRANTS, CreditGrant, CreditGrantScheduleOrigin, CreditGrantStatus,
};
use crate::models::credit_schedule::{
    COLLECTION_NAME as CREDIT_SCHEDULES, CreditExpiryPolicy, CreditSchedule, SchedulePeriod,
    ScheduleRecurrence, ScheduleTiming,
};
use crate::models::credit_schedule_period::{
    COLLECTION_NAME as CREDIT_SCHEDULE_PERIODS, CreditSchedulePeriod, SchedulePeriodStatus,
};
use crate::models::user::{COLLECTION_NAME as USERS, User};

use super::grants::{MAX_GRANT_CREDITS, MAX_GRANT_REASON_LEN};

pub mod eligibility;
pub(super) mod progress;
pub mod recipients;
pub mod seeding;

#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_CALENDAR_NOW: DateTime<Utc>;
}

pub(crate) fn calendar_now() -> DateTime<Utc> {
    #[cfg(test)]
    if let Ok(now) = TEST_CALENDAR_NOW.try_with(|at| *at) {
        return now;
    }
    Utc::now()
}

pub const DISBURSEMENT_CHUNK: usize = 200;
pub const MAX_RECIPIENTS_PER_TICK: usize = 5_000;
pub const PERIOD_LEASE_SECS: i64 = 300;
const MAX_SCHEDULES_PER_TICK: i64 = 500;

#[derive(Clone, Debug, serde::Serialize)]
pub struct CreateScheduleInput {
    #[serde(skip_serializing_if = "super::grants::is_false")]
    pub allow_org_transfer: bool,
    pub amount_credits: i64,
    pub recurrence: ScheduleRecurrence,
    #[serde(skip_serializing_if = "calendar_timing")]
    pub timing: ScheduleTiming,
    pub expiry: CreditExpiryPolicy,
    pub target_kind: BillingTargetKind,
    pub target_user_ids: Vec<String>,
    pub target_org_ids: Vec<String>,
    pub target_group_ids: Vec<String>,
    pub all_services: bool,
    pub service_refs: Vec<String>,
    pub reason: Option<String>,
    pub created_by: String,
    pub amount: Option<Credits>,
    pub service_limits: Vec<crate::models::credit_service_limit::CreditServiceLimitInput>,
    pub request_id: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct UpdateScheduleInput {
    pub allow_org_transfer: Option<bool>,
    pub amount_credits: Option<i64>,
    pub amount: Option<Credits>,
    pub service_limits: Option<Vec<crate::models::credit_service_limit::CreditServiceLimitInput>>,
    pub expiry: Option<CreditExpiryPolicy>,
    pub target_kind: Option<BillingTargetKind>,
    pub target_user_ids: Option<Vec<String>>,
    pub target_org_ids: Option<Vec<String>>,
    pub target_group_ids: Option<Vec<String>>,
    pub all_services: Option<bool>,
    pub service_refs: Option<Vec<String>>,
    pub reason: Option<Option<String>>,
    pub is_active: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct ScheduleWithCurrentPeriod {
    pub schedule: CreditSchedule,
    pub current_period: Option<CreditSchedulePeriod>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisbursementStats {
    pub schedules_examined: usize,
    pub periods_claimed: usize,
    pub periods_completed: usize,
    pub periods_abandoned: usize,
    pub recipients_examined: usize,
    pub grants_created: usize,
    pub already_disbursed: usize,
    pub grants_ledgered: usize,
    pub budget_exhausted: bool,
}

fn calendar_timing(timing: &ScheduleTiming) -> bool {
    *timing == ScheduleTiming::Calendar
}

pub async fn create_schedule(
    db: &mongodb::Database,
    input: CreateScheduleInput,
) -> AppResult<CreditSchedule> {
    if input.allow_org_transfer {
        super::grants::validate_org_transfer_policy(db, input.target_kind, &input.target_user_ids)
            .await?;
    }
    let payload = serde_json::to_string(&input).map_err(|e| AppError::Internal(e.to_string()))?;
    if let Some(row) =
        super::submissions::existing(db, &input.created_by, input.request_id.as_deref(), &payload)
            .await?
    {
        let schedule: CreditSchedule =
            bson::from_document(row.snapshot).map_err(|e| AppError::Internal(e.to_string()))?;
        return insert_schedule_once(db, schedule).await;
    }
    let amount = match input.amount {
        Some(amount) => validate_exact_amount(amount)?,
        None => validate_amount(input.amount_credits)?,
    };
    validate_expiry(&input.expiry)?;
    super::targets::validate_shape(
        input.target_kind,
        &input.target_user_ids,
        &input.target_org_ids,
        &input.target_group_ids,
    )?;
    let target_user_ids = validate_targets(
        db,
        input.target_kind,
        &input.target_user_ids,
        &input.target_org_ids,
        &input.target_group_ids,
    )
    .await?;
    let scope =
        super::grants::resolve_service_scope(db, input.all_services, &input.service_refs).await?;
    let service_limits =
        super::service_limits::resolve(db, &scope, amount, &input.service_limits).await?;
    let now = Utc::now();
    let request_id = input.request_id.clone();
    let actor = input.created_by.clone();
    let schedule = CreditSchedule {
        allow_org_transfer: input.allow_org_transfer,
        id: Uuid::new_v4().to_string(),
        amount_credits: amount.display_whole(),
        amount,
        recurrence: input.recurrence,
        timing: input.timing,
        expiry: input.expiry,
        target_kind: input.target_kind,
        target_user_ids,
        target_org_ids: input.target_org_ids,
        target_group_ids: input.target_group_ids,
        scope,
        service_limits,
        reason: normalize_reason(input.reason)?,
        is_active: true,
        created_by: input.created_by,
        created_at: now,
        updated_at: now,
        last_period_start: None,
        last_disbursed_at: None,
        refill_seq: 0,
        skipped_periods: 0,
    };
    if let Some(key) = request_id {
        let mut schedule = schedule;
        schedule.id = super::submissions::identity(&actor, &key)?;
        let snapshot = encode(&schedule, "allocation schedule")?
            .as_document()
            .cloned()
            .ok_or_else(|| AppError::Internal("Invalid schedule snapshot".into()))?;
        let frozen = super::submissions::freeze(db, &actor, &key, &payload, snapshot).await?;
        let schedule =
            bson::from_document(frozen.snapshot).map_err(|e| AppError::Internal(e.to_string()))?;
        insert_schedule_once(db, schedule).await
    } else {
        // A legacy caller cannot safely replay an error after success. Keep
        // the original insert-and-return path without a new post-write read.
        db.collection::<CreditSchedule>(CREDIT_SCHEDULES)
            .insert_one(&schedule)
            .await?;
        Ok(schedule)
    }
}

async fn insert_schedule_once(
    db: &mongodb::Database,
    schedule: CreditSchedule,
) -> AppResult<CreditSchedule> {
    let encoded = bson::to_document(&schedule).map_err(|e| AppError::Internal(e.to_string()))?;
    let result = db
        .collection::<CreditSchedule>(CREDIT_SCHEDULES)
        .update_one(
            doc! { "_id": &schedule.id },
            doc! { "$setOnInsert": encoded },
        )
        .upsert(true)
        .await;
    match result {
        Ok(_) => {}
        Err(e) if is_duplicate_key_error(&e) => {}
        Err(e) => return Err(e.into()),
    }
    db.collection::<CreditSchedule>(CREDIT_SCHEDULES)
        .find_one(doc! { "_id": schedule.id })
        .await?
        .ok_or_else(|| AppError::Internal("Allocation schedule disappeared".into()))
}

fn validate_amount(amount_credits: i64) -> AppResult<Credits> {
    if !(1..=MAX_GRANT_CREDITS).contains(&amount_credits) {
        return Err(AppError::ValidationError(format!(
            "amount_credits must be between 1 and {MAX_GRANT_CREDITS}"
        )));
    }
    Ok(Credits::from_whole(amount_credits))
}

fn validate_exact_amount(amount: Credits) -> AppResult<Credits> {
    if amount <= Credits::ZERO || amount > Credits::from_whole(MAX_GRANT_CREDITS) {
        return Err(AppError::ValidationError(
            "Allocation amount must be positive and at most 1000000 credits".into(),
        ));
    }
    Ok(amount)
}

pub async fn update_schedule(
    db: &mongodb::Database,
    schedule_id: &str,
    input: UpdateScheduleInput,
) -> AppResult<CreditSchedule> {
    let current = db
        .collection::<CreditSchedule>(CREDIT_SCHEDULES)
        .find_one(doc! { "_id": schedule_id })
        .await?
        .ok_or_else(|| AppError::NotFound("Credit schedule not found".to_string()))?;
    update_schedule_with_current(db, schedule_id, input, current).await
}

async fn update_schedule_with_current(
    db: &mongodb::Database,
    schedule_id: &str,
    input: UpdateScheduleInput,
    current: CreditSchedule,
) -> AppResult<CreditSchedule> {
    let allow_org_transfer = input
        .allow_org_transfer
        .unwrap_or(current.allow_org_transfer);
    let amount = match (input.amount, input.amount_credits) {
        (Some(amount), _) => validate_exact_amount(amount)?,
        (None, Some(amount_credits)) => validate_amount(amount_credits)?,
        (None, None) => validate_exact_amount(current.amount)?,
    };
    let expiry = input.expiry.unwrap_or_else(|| current.expiry.clone());
    validate_expiry(&expiry)?;
    let target_kind = input.target_kind.unwrap_or(current.target_kind);
    let [requested_targets, target_org_ids, target_group_ids] = super::targets::updated_lists(
        current.target_kind,
        target_kind,
        [
            &current.target_user_ids,
            &current.target_org_ids,
            &current.target_group_ids,
        ],
        [
            input.target_user_ids,
            input.target_org_ids,
            input.target_group_ids,
        ],
    )?;
    if allow_org_transfer {
        super::grants::validate_org_transfer_policy(db, target_kind, &requested_targets).await?;
    }
    let target_user_ids = validate_targets(
        db,
        target_kind,
        &requested_targets,
        &target_org_ids,
        &target_group_ids,
    )
    .await?;

    let scope = if input.all_services.is_some() || input.service_refs.is_some() {
        let all_services = input.all_services.unwrap_or(current.scope.all_services);
        let references = input.service_refs.unwrap_or_else(|| {
            if all_services {
                Vec::new()
            } else {
                current.scope.service_ids.clone()
            }
        });
        super::grants::resolve_service_scope(db, all_services, &references).await?
    } else {
        current.scope.clone()
    };
    let service_limits = match input.service_limits {
        Some(rules) => super::service_limits::resolve(db, &scope, amount, &rules).await?,
        None => {
            // Sparse status/reason updates never depend on current catalog metadata.
            // Frozen canonical rules remain valid after a service is retired.
            for rule in &current.service_limits {
                if rule.limit > amount
                    || (!scope.all_services
                        && rule
                            .service_ids
                            .iter()
                            .any(|id| !scope.service_ids.contains(id)))
                {
                    return Err(AppError::ValidationError("Existing service limits must remain within the amount and eligibility; update limits together".into()));
                }
            }
            current.service_limits.clone()
        }
    };
    let reason = match input.reason {
        Some(reason) => normalize_reason(reason)?,
        None => current.reason.clone(),
    };
    let now = Utc::now();
    let updated_at = if now.timestamp_millis() <= current.updated_at.timestamp_millis() {
        current.updated_at + Duration::milliseconds(1)
    } else {
        now
    };
    let result = db
        .collection::<CreditSchedule>(CREDIT_SCHEDULES)
        .update_one(
            doc! {
                "_id": schedule_id,
                "updated_at": bson::DateTime::from_chrono(current.updated_at),
            },
            doc! { "$set": {
                "allow_org_transfer": allow_org_transfer,
                "amount_credits": amount.display_whole(),
                "amount": amount,
                "expiry": encode(&expiry, "schedule expiry")?,
                "target_kind": encode(&target_kind, "schedule target kind")?,
                "target_user_ids": encode(&target_user_ids, "schedule targets")?,
                "target_org_ids": &target_org_ids,
                "target_group_ids": &target_group_ids,
                "scope": encode(&scope, "schedule scope")?,
                "service_limits": encode(&service_limits, "service limits")?,
                "reason": reason.as_ref().map_or(Bson::Null, |value| value.clone().into()),
                "is_active": input.is_active.unwrap_or(current.is_active),
                "updated_at": bson::DateTime::from_chrono(updated_at),
            } },
        )
        .await?;
    if result.matched_count == 0 {
        return Err(AppError::Conflict("Credit schedule changed; retry".into()));
    }
    db.collection::<CreditSchedule>(CREDIT_SCHEDULES)
        .find_one(doc! { "_id": schedule_id })
        .await?
        .ok_or_else(|| AppError::Internal("updated credit schedule disappeared".to_string()))
}

pub async fn list_schedules(
    db: &mongodb::Database,
    now: DateTime<Utc>,
) -> AppResult<Vec<ScheduleWithCurrentPeriod>> {
    let schedules: Vec<CreditSchedule> = db
        .collection::<CreditSchedule>(CREDIT_SCHEDULES)
        .find(doc! {})
        .sort(doc! { "created_at": -1, "_id": -1 })
        .await?
        .try_collect()
        .await?;
    if schedules.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = schedules
        .iter()
        .map(|schedule| {
            period_id(
                &schedule.id,
                schedule_period(schedule.recurrence, now).start,
            )
        })
        .collect();
    let periods: Vec<CreditSchedulePeriod> = db
        .collection::<CreditSchedulePeriod>(CREDIT_SCHEDULE_PERIODS)
        .find(doc! { "_id": { "$in": &ids } })
        .await?
        .try_collect()
        .await?;
    let by_id: std::collections::HashMap<String, CreditSchedulePeriod> = periods
        .into_iter()
        .map(|period| (period.id.clone(), period))
        .collect();
    Ok(schedules
        .into_iter()
        .zip(ids)
        .map(|(schedule, id)| ScheduleWithCurrentPeriod {
            schedule,
            current_period: by_id.get(&id).cloned(),
        })
        .collect())
}

pub async fn disburse_due(
    db: &mongodb::Database,
    now: DateTime<Utc>,
    budget: usize,
) -> AppResult<DisbursementStats> {
    super::exact_migration::require_ready(db).await?;
    let mut stats = DisbursementStats::default();
    let mut failures = Failures::default();
    abandon_elapsed_periods(db, now, &mut stats, &mut failures).await?;
    if budget == 0 {
        stats.budget_exhausted = true;
        return failures.finish(stats);
    }

    let in_flight_schedule_ids: Vec<String> = db
        .collection::<CreditSchedulePeriod>(CREDIT_SCHEDULE_PERIODS)
        .distinct("schedule_id", doc! { "status": "disbursing", "period_end": { "$gt": bson::DateTime::from_chrono(now) } })
        .await?
        .into_iter()
        .filter_map(|value| value.as_str().map(ToString::to_string))
        .collect();
    let schedules: Vec<bson::Document> = db
        .collection::<bson::Document>(CREDIT_SCHEDULES)
        .find(doc! { "$or": [
            { "is_active": true },
            { "_id": { "$in": &in_flight_schedule_ids } },
        ] })
        .sort(doc! {"_id":1})
        .limit(recovery_batch::limit(MAX_SCHEDULES_PER_TICK))
        .await?
        .try_collect()
        .await?;

    let mut remaining_budget = budget.min(MAX_RECIPIENTS_PER_TICK);
    for raw in schedules {
        if !super::reconcile::continue_reconcile() {
            break;
        }
        if remaining_budget == 0 {
            stats.budget_exhausted = true;
            break;
        }
        failures
            .unit(async {
                let schedule: CreditSchedule = recovery_batch::decode(&raw)?;
                stats.schedules_examined += 1;
                if schedule.timing == ScheduleTiming::Recipient {
                    recipients::disburse(db, &schedule, now, &mut remaining_budget, &mut stats)
                        .await?;
                    stats.budget_exhausted |= remaining_budget == 0;
                    return Ok(());
                }
                let window = schedule_period(schedule.recurrence, now);
                let claim = claim_period(db, &schedule, window, now, schedule.is_active).await?;
                let mut period = match claim {
                    PeriodClaim::Acquired(period) => {
                        stats.periods_claimed += 1;
                        *period
                    }
                    PeriodClaim::Busy | PeriodClaim::Complete => return Ok(()),
                };

                loop {
                    if !super::reconcile::continue_reconcile() {
                        // Period progress has no ownership token. Leave its existing
                        // lease to expire rather than clear a successor's claim.
                        return Ok(());
                    }
                    if remaining_budget == 0 {
                        release_period_lease(db, &period.id, now).await?;
                        stats.budget_exhausted = true;
                        break;
                    }
                    let chunk_limit = DISBURSEMENT_CHUNK.min(remaining_budget);
                    let recipients = next_recipients(db, &period, chunk_limit).await?;
                    if !super::reconcile::continue_reconcile() {
                        return Ok(());
                    }
                    if recipients.is_empty() {
                        complete_period(db, &schedule.id, &period, now).await?;
                        stats.periods_completed += 1;
                        break;
                    }
                    let last_recipient = recipients.last().cloned().expect("chunk is non-empty");
                    let mut grants =
                        grants_for_recipients(&schedule, &period, recipients, Utc::now());
                    super::grants::disable_org_transfer_for_org_recipients(db, &mut grants).await?;
                    let outcome = insert_grant_chunk(db, &grants).await?;
                    stats.recipients_examined += grants.len();
                    stats.grants_created += outcome.inserted_indices.len();
                    stats.already_disbursed += outcome.duplicate_count;
                    for index in outcome.inserted_indices {
                        if !super::reconcile::continue_reconcile() {
                            // Inserted grants remain unspendable until journal recovery.
                            break;
                        }
                        let grant = &grants[index];
                        if super::ledger::record_grant_event(
                            db,
                            BillingLedgerEventType::GrantIssued,
                            &grant.recipient_user_id,
                            &grant.id,
                            grant.amount,
                            None,
                            format!("grant-issued:{}", grant.id),
                        )
                        .await
                        {
                            super::grants::mark_issued_ledgered(db, &grant.id, Utc::now()).await?;
                            stats.grants_ledgered += 1;
                        }
                    }
                    if !super::reconcile::continue_reconcile() {
                        // Inserted grants are durable identities; replay of this chunk
                        // is deduplicated. Do not publish progress after losing ownership.
                        return Ok(());
                    }
                    // The claim's count predates this walk's fresh inserts.
                    // Another issuer may already have counted these inserts.
                    period.disbursed_count = period
                        .disbursed_count
                        .saturating_add(outcome.inserted_count as u64);
                    let advanced =
                        advance_cursor(db, &schedule.id, &period, &last_recipient, now).await?;
                    if !advanced && outcome.inserted_count > 0 {
                        progress::refresh_count(db, &period, None).await?;
                    }
                    period.cursor_user_id = Some(last_recipient);
                    remaining_budget -= grants.len();
                }
                Ok(())
            })
            .await;
    }
    failures.finish(stats)
}

pub fn schedule_period(recurrence: ScheduleRecurrence, now: DateTime<Utc>) -> SchedulePeriod {
    let recurrence = match recurrence {
        ScheduleRecurrence::Daily => super::periods::RecurringUtcPeriod::Daily,
        ScheduleRecurrence::Weekly => super::periods::RecurringUtcPeriod::Weekly,
        ScheduleRecurrence::Monthly => super::periods::RecurringUtcPeriod::Monthly,
    };
    let window = super::periods::recurring_utc_window(recurrence, now);
    SchedulePeriod {
        start: window.start,
        end: window.end,
    }
}

pub fn resolve_expiry(
    policy: &CreditExpiryPolicy,
    period: &SchedulePeriod,
    created_at: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    match policy {
        CreditExpiryPolicy::EndOfPeriod => Some(period.end),
        CreditExpiryPolicy::AfterDays { days } => {
            Some(created_at + Duration::days(i64::from(*days)))
        }
        CreditExpiryPolicy::Never => None,
    }
}

pub fn period_id(schedule_id: &str, period_start: DateTime<Utc>) -> String {
    format!("{schedule_id}:{}", period_start.timestamp_millis())
}

pub(super) fn grant_id(schedule_id: &str, period_start: DateTime<Utc>, recipient: &str) -> String {
    let identity = format!(
        "{schedule_id}:{}:{recipient}",
        period_start.timestamp_millis()
    );
    Uuid::new_v5(&Uuid::NAMESPACE_URL, identity.as_bytes()).to_string()
}

enum PeriodClaim {
    Acquired(Box<CreditSchedulePeriod>),
    Busy,
    Complete,
}

pub(super) fn frozen_period(
    schedule: &CreditSchedule,
    period: SchedulePeriod,
    now: DateTime<Utc>,
) -> CreditSchedulePeriod {
    CreditSchedulePeriod {
        allow_org_transfer: schedule.allow_org_transfer,
        id: period_id(&schedule.id, period.start),
        schedule_id: schedule.id.clone(),
        period_start: period.start,
        period_end: period.end,
        status: SchedulePeriodStatus::Disbursing,
        amount: schedule.amount,
        expires_at: resolve_expiry(&schedule.expiry, &period, now),
        target_kind: schedule.target_kind,
        target_user_ids: schedule.target_user_ids.clone(),
        target_org_ids: schedule.target_org_ids.clone(),
        target_group_ids: schedule.target_group_ids.clone(),
        scope: schedule.scope.clone(),
        service_limits: schedule.service_limits.clone(),
        reason: schedule.reason.clone(),
        cursor_user_id: None,
        disbursed_count: 0,
        lease_expires_at: None,
        created_at: now,
        updated_at: now,
        completed_at: None,
    }
}

async fn claim_period(
    db: &mongodb::Database,
    schedule: &CreditSchedule,
    period: SchedulePeriod,
    now: DateTime<Utc>,
    allow_insert: bool,
) -> AppResult<PeriodClaim> {
    let id = period_id(&schedule.id, period.start);
    let claim_time = calendar_now();
    let mut terms = bson::to_document(&frozen_period(schedule, period, claim_time))
        .map_err(|e| AppError::Internal(e.to_string()))?;
    for key in ["_id", "lease_expires_at", "updated_at"] {
        terms.remove(key);
    }
    let update = doc! {
        "$setOnInsert": terms,
        "$set": {
            "lease_expires_at": bson::DateTime::from_chrono(now + Duration::seconds(PERIOD_LEASE_SECS)),
            "updated_at": bson::DateTime::from_chrono(now),
        },
    };
    let filter = doc! {
        "_id": &id,
        "status": "disbursing",
        "$or": [
            { "lease_expires_at": Bson::Null },
            { "lease_expires_at": { "$exists": false } },
            { "lease_expires_at": { "$lte": bson::DateTime::from_chrono(now) } },
        ],
    };
    let result = db
        .collection::<CreditSchedulePeriod>(CREDIT_SCHEDULE_PERIODS)
        .find_one_and_update(filter, update)
        .with_options(
            FindOneAndUpdateOptions::builder()
                .upsert(allow_insert)
                .return_document(ReturnDocument::After)
                .build(),
        )
        .await;
    match result {
        Ok(Some(period)) => Ok(PeriodClaim::Acquired(Box::new(period))),
        Ok(None) => Ok(PeriodClaim::Busy),
        Err(error) if is_duplicate_key_error(&error) => {
            let existing = db
                .collection::<CreditSchedulePeriod>(CREDIT_SCHEDULE_PERIODS)
                .find_one(doc! { "_id": id })
                .await?;
            Ok(match existing.map(|period| period.status) {
                Some(SchedulePeriodStatus::Complete) => PeriodClaim::Complete,
                _ => PeriodClaim::Busy,
            })
        }
        Err(error) => Err(error.into()),
    }
}

async fn next_recipients(
    db: &mongodb::Database,
    period: &CreditSchedulePeriod,
    limit: usize,
) -> AppResult<Vec<String>> {
    match period.target_kind {
        BillingTargetKind::OrgMembers | BillingTargetKind::Groups => {
            super::targets::member_recipients(
                db,
                period.target_kind,
                &period.target_org_ids,
                &period.target_group_ids,
                Some(period.created_at),
                period.cursor_user_id.as_deref(),
                limit,
            )
            .await
        }
        BillingTargetKind::AllUsers => {
            // The claim timestamp excludes later signups. Re-checking
            // is_active while paging deliberately permits an existing owner
            // activated ahead of the cursor to receive this period.
            let mut filter = doc! {
                "is_active": true,
                "created_at": { "$lte": bson::DateTime::from_chrono(period.created_at) },
            };
            if let Some(cursor) = period.cursor_user_id.as_deref() {
                filter.insert("_id", doc! { "$gt": cursor });
            }
            let users: Vec<User> = db
                .collection::<User>(USERS)
                .find(filter)
                .sort(doc! { "_id": 1 })
                .limit(limit as i64)
                .await?
                .try_collect()
                .await?;
            Ok(users.into_iter().map(|user| user.id).collect())
        }
        BillingTargetKind::SelectedUsers => {
            let mut targets = period.target_user_ids.clone();
            targets.sort();
            Ok(targets
                .into_iter()
                .filter(|id| {
                    period
                        .cursor_user_id
                        .as_deref()
                        .is_none_or(|cursor| id.as_str() > cursor)
                })
                .take(limit)
                .collect())
        }
    }
}

pub(super) fn grants_for_recipients(
    schedule: &CreditSchedule,
    period: &CreditSchedulePeriod,
    recipients: Vec<String>,
    now: DateTime<Utc>,
) -> Vec<CreditGrant> {
    let batch_id = period_id(&schedule.id, period.period_start);
    recipients
        .into_iter()
        .map(|recipient_user_id| CreditGrant {
            id: grant_id(&schedule.id, period.period_start, &recipient_user_id),
            batch_id: batch_id.clone(),
            offer_id: None,
            refill_seq: 0,
            refill_origin: None,
            schedule_origin: Some(CreditGrantScheduleOrigin {
                schedule_id: schedule.id.clone(),
                period_start: period.period_start,
            }),
            recipient_user_id,
            target_kind: period.target_kind,
            target_org_ids: period.target_org_ids.clone(),
            target_group_ids: period.target_group_ids.clone(),
            amount_credits: period.amount.display_whole(),
            amount: period.amount,
            remaining: period.amount,
            reserved: Credits::ZERO,
            scope: period.scope.clone(),
            service_limits: period.service_limits.clone(),
            expires_at: period.expires_at,
            reason: period.reason.clone(),
            granted_by: schedule.created_by.clone(),
            status: CreditGrantStatus::Active,
            issued_ledgered_at: None,
            terminal_ledgered_at: None,
            allow_org_transfer: period.allow_org_transfer,
            transfer_origin: None,
            transferred_out: crate::models::credits::Credits::ZERO,
            written_off_returns: crate::models::credits::Credits::ZERO,
            terminal_amount: Credits::ZERO,
            active_settlement: None,
            created_at: now,
            updated_at: now,
            consumed_at: None,
            expired_at: None,
            revoked_at: None,
            revoke_requested_at: None,
            revoke_requested_by: None,
        })
        .collect()
}

pub(super) struct InsertChunkOutcome {
    inserted_indices: Vec<usize>,
    inserted_count: usize,
    duplicate_count: usize,
}

pub(super) async fn insert_grant_chunk(
    db: &mongodb::Database,
    grants: &[CreditGrant],
) -> AppResult<InsertChunkOutcome> {
    match db
        .collection::<CreditGrant>(CREDIT_GRANTS)
        .insert_many(grants)
        .ordered(false)
        .await
    {
        Ok(_) => Ok(InsertChunkOutcome {
            inserted_indices: (0..grants.len()).collect(),
            inserted_count: grants.len(),
            duplicate_count: 0,
        }),
        Err(error) => {
            let mongodb::error::ErrorKind::InsertMany(failure) = error.kind.as_ref() else {
                return Err(error.into());
            };
            if failure.write_concern_error.is_some() {
                return Err(error.into());
            }
            let Some(write_errors) = failure.write_errors.as_ref() else {
                return Err(error.into());
            };
            if write_errors.is_empty() || write_errors.iter().any(|item| item.code != 11000) {
                return Err(error.into());
            }
            let duplicate_indices: HashSet<usize> =
                write_errors.iter().map(|item| item.index).collect();
            let inserted_indices: Vec<usize> = (0..grants.len())
                .filter(|index| !duplicate_indices.contains(index))
                .collect();
            Ok(InsertChunkOutcome {
                inserted_count: inserted_indices.len(),
                inserted_indices,
                duplicate_count: duplicate_indices.len(),
            })
        }
    }
}

async fn advance_cursor(
    db: &mongodb::Database,
    schedule_id: &str,
    period: &CreditSchedulePeriod,
    cursor: &str,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    let result = db.collection::<CreditSchedulePeriod>(CREDIT_SCHEDULE_PERIODS)
        .update_one(
            doc! { "_id": &period.id, "status": "disbursing" },
            doc! {
                "$max": {
                    "cursor_user_id": cursor,
                    "disbursed_count": period.disbursed_count as i64,
                },
                "$set": {
                    "lease_expires_at": bson::DateTime::from_chrono(now + Duration::seconds(PERIOD_LEASE_SECS)),
                    "updated_at": bson::DateTime::from_chrono(now),
                },
            },
        )
        .await?;
    db.collection::<CreditSchedule>(CREDIT_SCHEDULES)
        .update_one(
            doc! { "_id": schedule_id },
            doc! { "$set": {
                "last_period_start": bson::DateTime::from_chrono(period.period_start),
                "last_disbursed_at": bson::DateTime::from_chrono(now),
            } },
        )
        .await?;
    Ok(result.matched_count != 0)
}

async fn complete_period(
    db: &mongodb::Database,
    schedule_id: &str,
    period: &CreditSchedulePeriod,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let disbursed_count =
        progress::count_period_grants(db, schedule_id, period.period_start, None).await?;
    db.collection::<CreditSchedulePeriod>(CREDIT_SCHEDULE_PERIODS)
        .update_one(
            doc! { "_id": &period.id, "status": "disbursing" },
            doc! { "$max": { "disbursed_count": disbursed_count }, "$set": {
                "status": "complete",
                "lease_expires_at": Bson::Null,
                "updated_at": bson::DateTime::from_chrono(now),
                "completed_at": bson::DateTime::from_chrono(now),
            } },
        )
        .await?;
    db.collection::<CreditSchedule>(CREDIT_SCHEDULES)
        .update_one(
            doc! { "_id": schedule_id },
            doc! { "$set": { "last_disbursed_at": bson::DateTime::from_chrono(now) } },
        )
        .await?;
    Ok(())
}

async fn release_period_lease(
    db: &mongodb::Database,
    period_id: &str,
    now: DateTime<Utc>,
) -> AppResult<()> {
    db.collection::<CreditSchedulePeriod>(CREDIT_SCHEDULE_PERIODS)
        .update_one(
            doc! { "_id": period_id, "status": "disbursing" },
            doc! { "$set": {
                "lease_expires_at": Bson::Null,
                "updated_at": bson::DateTime::from_chrono(now),
            } },
        )
        .await?;
    Ok(())
}

async fn abandon_elapsed_periods(
    db: &mongodb::Database,
    now: DateTime<Utc>,
    stats: &mut DisbursementStats,
    failures: &mut Failures,
) -> AppResult<()> {
    let periods: Vec<bson::Document> = db
        .collection::<bson::Document>(CREDIT_SCHEDULE_PERIODS)
        .find(doc! {
            "status": "disbursing",
            "period_end": { "$lte": bson::DateTime::from_chrono(now) },
        })
        .sort(doc! {"period_end":1,"_id":1})
        .limit(recovery_batch::limit(MAX_SCHEDULES_PER_TICK))
        .await?
        .try_collect()
        .await?;
    for raw in periods {
        if !super::reconcile::continue_reconcile() {
            break;
        }
        failures
            .unit(async {
                let period: CreditSchedulePeriod = recovery_batch::decode(&raw)?;
                let disbursed_count = progress::count_period_grants(
                    db,
                    &period.schedule_id,
                    period.period_start,
                    None,
                )
                .await?;
                let result = db
                    .collection::<CreditSchedulePeriod>(CREDIT_SCHEDULE_PERIODS)
                    .update_one(
                        doc! { "_id": &period.id, "status": "disbursing" },
                        doc! { "$max": { "disbursed_count": disbursed_count }, "$set": {
                            "status": "complete",
                            "lease_expires_at": Bson::Null,
                            "updated_at": bson::DateTime::from_chrono(now),
                            "completed_at": bson::DateTime::from_chrono(now),
                        } },
                    )
                    .await?;
                if result.modified_count == 0 {
                    return Ok(());
                }
                db.collection::<CreditSchedule>(CREDIT_SCHEDULES)
                    .update_one(
                        doc! { "_id": &period.schedule_id },
                        doc! { "$inc": { "skipped_periods": 1_i64 } },
                    )
                    .await?;
                stats.periods_abandoned += 1;
                tracing::warn!(
                    schedule_id = %period.schedule_id,
                    period_start = %period.period_start,
                    "abandoned incomplete elapsed credit schedule period"
                );
                Ok(())
            })
            .await;
    }
    Ok(())
}

fn validate_expiry(expiry: &CreditExpiryPolicy) -> AppResult<()> {
    if let CreditExpiryPolicy::AfterDays { days } = expiry
        && !(1..=3_650).contains(days)
    {
        return Err(AppError::ValidationError(
            "after_days expiry must be between 1 and 3650 days".to_string(),
        ));
    }
    Ok(())
}

/// The create/update paths validate shape before checking referenced rows.
async fn validate_targets(
    db: &mongodb::Database,
    target_kind: BillingTargetKind,
    targets: &[String],
    orgs: &[String],
    groups: &[String],
) -> AppResult<Vec<String>> {
    super::targets::validate_existing(db, target_kind, targets, orgs, groups).await?;
    let mut targets = targets.to_vec();
    targets.sort();
    Ok(targets)
}

fn normalize_reason(reason: Option<String>) -> AppResult<Option<String>> {
    let reason = reason
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    if reason
        .as_ref()
        .is_some_and(|value| value.len() > MAX_GRANT_REASON_LEN)
    {
        return Err(AppError::ValidationError(format!(
            "reason must not exceed {MAX_GRANT_REASON_LEN} characters"
        )));
    }
    Ok(reason)
}

fn encode<T: serde::Serialize>(value: &T, label: &str) -> AppResult<Bson> {
    bson::to_bson(value)
        .map_err(|error| AppError::Internal(format!("failed to encode {label}: {error}")))
}

pub(super) fn is_duplicate_key_error(error: &mongodb::error::Error) -> bool {
    match error.kind.as_ref() {
        mongodb::error::ErrorKind::Command(command) => command.code == 11000,
        mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(write_error)) => {
            write_error.code == 11000
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "schedules/update_tests.rs"]
mod update_tests;

#[cfg(test)]
mod target_tests;
