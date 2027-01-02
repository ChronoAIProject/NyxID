use super::*;
use crate::models::org_membership::COLLECTION_NAME as MEMBERSHIPS;
use crate::services::billing::{database_now, reconcile::continue_reconcile};
use crate::services::{erasure_admission, org_membership_authority};
use mongodb::error::ErrorKind;
use std::collections::HashMap;

#[cfg(test)]
tokio::task_local! {pub(crate) static SKIP_POSTING: ();}
#[cfg(test)]
tokio::task_local! {pub(crate) static TEST_PAYOUT_NOW: DateTime<Utc>;}

const CLEANUP_PAGE: usize = 50;

pub(crate) async fn tick(
    db: &Database,
    allocations: bool,
    limit: usize,
    after: &mut Option<String>,
) -> AppResult<bool> {
    let db = durable_database(db);
    let gate = async {
        offers::require_enabled(&db, allocations).await?;
        require_ready(&db).await
    }
    .await;
    match gate {
        Ok(()) => {}
        Err(
            AppError::NotFound(_)
            | AppError::SecurityReadinessUnavailable
            | AppError::BillingProviderUnavailable(_),
        ) => return Ok(false),
        Err(error) => return Err(error),
    }
    let mut filter = doc! {"$or":[
        {"state":{"$in":["previewing","ready","running"]}},
        {"state":{"$in":["stopped","stale","failed"]},"confirmed_at":null,"cleanup_pending":true}
    ]};
    if let Some(cursor) = after.as_deref() {
        filter.insert("_id", doc! {"$gt":cursor});
    }
    let mut ids = db
        .collection::<Document>(JOBS)
        .find(filter)
        .projection(doc! {"_id":1,"state":1})
        .sort(doc! {"_id":1})
        .limit(16)
        .await?;
    let mut failure = None;
    let mut count = 0;
    while let Some(row) = ids.try_next().await? {
        if !continue_reconcile() {
            return Ok(false);
        }
        let id = row.get_str("_id").map_err(|_| corrupt())?;
        let result = match row.get_str("state").map_err(|_| corrupt())? {
            "stopped" | "stale" | "failed" => cleanup_page(&db, id).await,
            _ => advance(&db, id, limit).await,
        };
        if let Err(error) = result {
            failure = Some(error);
        }
        *after = Some(id.to_owned());
        count += 1;
    }
    if count < 16 {
        *after = None;
    }
    failure.map_or(Ok(true), Err)
}

async fn cleanup_page(db: &Database, id: &str) -> AppResult<()> {
    // A terminal job cannot gain items. The rows still present are the
    // restart cursor, including after a partial or concurrent deletion.
    let items = db.collection::<IdRow>(ITEMS);
    let mut ids: Vec<_> = items
        .find(doc! {"refill_id":id})
        .projection(doc! {"_id":1})
        .sort(doc! {"user_id":1})
        .limit(CLEANUP_PAGE as i64 + 1)
        .await?
        .map_ok(|row| row.id)
        .try_collect()
        .await?;
    let more = ids.len() > CLEANUP_PAGE;
    ids.truncate(CLEANUP_PAGE);
    if !ids.is_empty() {
        items
            .delete_many(doc! {"refill_id":id,"_id":{"$in":ids}})
            .await?;
    }
    if !more {
        db.collection::<Document>(JOBS)
            .update_one(
                doc! {"_id":id,"cleanup_pending":true,"confirmed_at":null},
                doc! {"$unset":{"cleanup_pending":1}},
            )
            .await?;
    }
    Ok(())
}

pub(crate) async fn advance(db: &Database, id: &str, limit: usize) -> AppResult<()> {
    let db = durable_database(db);
    let result = advance_page(&db, id, limit).await;
    let state = match result {
        Ok(()) => return Ok(()),
        Err(AppError::DatabaseError(ref e)) if matches!(e.kind.as_ref(),ErrorKind::Command(c) if matches!(c.code,239|246)) => {
            State::Stale
        }
        Err(AppError::DatabaseError(ref e))
            if matches!(e.kind.as_ref(), ErrorKind::BsonDeserialization(_)) =>
        {
            State::Failed
        }
        Err(AppError::DatabaseError(ref e)) if e.get_custom::<InvalidRefill>().is_some() => {
            State::Failed
        }
        Err(AppError::DatabaseError(ref e))
            if schedules::is_duplicate_key_error(e)
                || matches!(e.kind.as_ref(),ErrorKind::InsertMany(f) if f.write_errors.as_ref().is_some_and(|v|v.iter().any(|w|w.code==11000))) =>
        {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let mut fields = terminal_fields(state)?;
    let states = if state == State::Stale {
        fields.insert("stale_reason", "snapshot_expired");
        vec!["previewing"]
    } else {
        vec!["previewing", "ready", "running"]
    };
    db.collection::<Document>(JOBS)
        .update_one(
            doc! {"_id":id,"state":{"$in":states}},
            vec![doc! {"$set":fields}],
        )
        .await?;
    Ok(())
}

async fn advance_page(db: &Database, id: &str, limit: usize) -> AppResult<()> {
    let job = get(db, id).await?;
    if !matches!(job.state, State::Ready | State::Running | State::Previewing) {
        return Ok(());
    }
    let schedule = db
        .collection::<Schedule>(SCHEDULES)
        .find_one(doc! {"_id":&job.schedule_id})
        .await?;
    if job.people < 0
        || job.people > MAX_COUNT
        || job.processed < 0
        || job.processed > job.people
        || job.missing < 0
        || job.nothing < 0
        || job.nothing > job.people
        || job.missing > job.people - job.nothing
        || job.skipped < 0
        || job.skipped > job.processed
        || job.issued < Credits::ZERO
        || job.issued > job.maximum
    {
        return Err(corrupt());
    }
    let now = database_now(db).await?;
    if !schedule.as_ref().is_some_and(|s| {
        s.is_active
            && s.updated_at == job.expected_updated_at
            && calendar_start(s) == job.calendar_start
    }) || (job.state == State::Ready && job.confirm_by.is_none_or(|by| by <= now))
    {
        return close_current(db, &job, State::Stale).await;
    }
    match job.state {
        State::Previewing => {
            let schedule = schedule.ok_or_else(corrupt)?;
            let mut job = job;
            while continue_reconcile() {
                preview_page(db, &job, &schedule, limit).await?;
                let next = get(db, id).await?;
                if next.state != State::Previewing || next.cursor == job.cursor {
                    break;
                }
                job = next;
            }
            Ok(())
        }
        State::Running => execute(db, &job, limit).await,
        _ => Ok(()),
    }
}

async fn close_current(db: &Database, job: &Job, state: State) -> AppResult<()> {
    run_db_only(db, &(db, job, state), |tx, (db, job, state)| {
        Box::pin(async move {
            let Some(current) = db
                .collection::<Job>(JOBS)
                .find_one(doc! {"_id":&job.id})
                .session(&mut *tx)
                .await?
            else {
                return Ok(());
            };
            if current.state == job.state && current.cursor == job.cursor {
                end(db, tx, &current, *state).await?;
            }
            Ok(())
        })
    })
    .await
}

#[derive(Deserialize)]
struct Person {
    #[serde(rename = "_id")]
    id: String,
    group_ids: Vec<String>,
    org_ids: Vec<String>,
}

impl Person {
    fn matches(
        &self,
        kind: BillingTargetKind,
        users: &[String],
        orgs: &[String],
        groups: &[String],
    ) -> bool {
        match kind {
            BillingTargetKind::AllUsers => true,
            BillingTargetKind::SelectedUsers => users.contains(&self.id),
            BillingTargetKind::OrgMembers => orgs.iter().any(|org| self.org_ids.contains(org)),
            BillingTargetKind::Groups => groups.iter().any(|group| self.group_ids.contains(group)),
        }
    }
    fn eligible(&self, job: &Job, period: &Period) -> bool {
        self.matches(
            job.target_kind,
            &job.target_user_ids,
            &job.target_org_ids,
            &job.target_group_ids,
        ) && self.matches(
            period.target_kind,
            &period.target_user_ids,
            &period.target_org_ids,
            &period.target_group_ids,
        )
    }
}

async fn snapshot<T: serde::de::DeserializeOwned>(
    db: &Database,
    job: &Job,
    name: &str,
    pipeline: Vec<Document>,
) -> AppResult<Vec<T>> {
    let rows = db
        .run_cursor_command(doc! {"aggregate":name,"pipeline":pipeline,"cursor":{},
        "readConcern":{"level":"snapshot","atClusterTime":job.snapshot}})
        .await?;
    rows.map_ok(|row| bson::from_document(row).map_err(|_| corrupt()))
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .collect()
}

fn base_filter(s: &Schedule, start: DateTime<Utc>, user: &str) -> Document {
    let id = schedules::grant_id(&s.id, start, user);
    doc! {"$or":[{"_id":&id},{"refill_origin.base_grant_id":&id}]}
}

#[derive(Deserialize)]
struct GrantSnapshot {
    grant: CreditGrant,
    #[serde(default)]
    reclaim_revision: i64,
}

fn grant_projection() -> Document {
    doc! {"_id":0,"grant":"$$ROOT","reclaim_revision":1}
}

fn quote(
    job: &Job,
    period: &mut Period,
    user: &str,
    grants: &[GrantSnapshot],
    now: DateTime<Utc>,
) -> AppResult<Item> {
    let base_id = schedules::grant_id(&job.schedule_id, period.period_start, user);
    let base = grants.iter().find(|row| row.grant.id == base_id);
    if let Some(row) = base {
        let g = &row.grant;
        if g.schedule_origin.as_ref().is_none_or(|o| {
            o.schedule_id != job.schedule_id || o.period_start != period.period_start
        }) {
            return Err(corrupt());
        }
        period.expires_at = g.expires_at;
        period.amount = g.amount;
        period.scope.clone_from(&g.scope);
        period.service_limits.clone_from(&g.service_limits);
        period.reason.clone_from(&g.reason);
    } else if !grants.is_empty() {
        return Err(corrupt());
    }
    let mut item = Item {
        id: identity("item", &job.id, user),
        refill_id: job.id.clone(),
        user_id: user.to_owned(),
        created_at: job.created_at,
        start: period.period_start,
        end: period.period_end,
        expires_at: period.expires_at,
        action: Action::Skip,
        ceiling: Credits::ZERO,
    };
    if grants.iter().any(|row| {
        let g = &row.grant;
        g.recipient_user_id != user
            || (g.id != base_id
                && (g.schedule_origin.is_some()
                    || g.refill_origin
                        .as_ref()
                        .is_none_or(|o| o.base_grant_id != base_id)))
            || (g.id == base_id && g.refill_origin.is_some())
            || g.remaining < Credits::ZERO
            || g.transferred_out < Credits::ZERO
            || g.refill_seq < 0
            || g.refill_seq >= MAX_COUNT
    }) {
        return Err(corrupt());
    }
    if period.expires_at.is_some_and(|at| at <= now)
        || base.is_some_and(|row| {
            row.reclaim_revision > 0
                || row.grant.revoke_requested_at.is_some()
                || matches!(
                    row.grant.status,
                    CreditGrantStatus::Revoked | CreditGrantStatus::Expired
                )
        })
    {
        return Ok(item);
    }
    if period.amount <= Credits::ZERO {
        return Err(corrupt());
    }
    let (action, ceiling) = match (base, job.mode) {
        (None, _) => (Action::Seed, period.amount),
        (_, RefillMode::Add) => (Action::Add, period.amount),
        (_, RefillMode::Fill) => {
            let held = Credits::checked_sum(
                grants
                    .iter()
                    .flat_map(|row| [row.grant.remaining, row.grant.transferred_out]),
            )
            .map_err(|_| corrupt())?;
            (
                Action::Fill,
                period
                    .amount
                    .checked_sub(held)
                    .map_err(|_| corrupt())?
                    .max(Credits::ZERO),
            )
        }
    };
    if ceiling > Credits::ZERO {
        item.action = action;
        item.ceiling = ceiling;
    }
    Ok(item)
}

fn recipient_period(
    s: &Schedule,
    job: &Job,
    recipient: Option<&Recipient>,
    at: DateTime<Utc>,
) -> AppResult<Period> {
    let anchor = recipient.map_or(job.created_at, |r| r.anchor_at);
    let window =
        schedules::recipients::recipient_period(s.recurrence, anchor, at).map_err(|_| corrupt())?;
    Ok(schedules::frozen_period(s, window, window.start))
}

fn people_filter() -> Document {
    doc! {"is_active":true,"user_type":{"$ne":"org"},"platform_personal_deleting":{"$ne":true},"platform_personal_retirement_pending":{"$ne":true}}
}

#[derive(Deserialize)]
struct IdRow {
    #[serde(rename = "_id")]
    id: String,
}

async fn preview_people(
    db: &Database,
    job: &Job,
    s: &Schedule,
    calendar: Option<&Period>,
    limit: usize,
) -> AppResult<Vec<IdRow>> {
    let targets = match calendar {
        Some(p) => (
            p.target_kind,
            &p.target_user_ids,
            &p.target_org_ids,
            &p.target_group_ids,
        ),
        None => (
            s.target_kind,
            &s.target_user_ids,
            &s.target_org_ids,
            &s.target_group_ids,
        ),
    };
    let mut filters = vec![people_filter()];
    let mut organizations = Vec::new();
    for (kind, users, orgs, groups) in [
        targets,
        (
            job.target_kind,
            &job.target_user_ids,
            &job.target_org_ids,
            &job.target_group_ids,
        ),
    ] {
        match kind {
            BillingTargetKind::AllUsers => {}
            BillingTargetKind::SelectedUsers => filters.push(doc! {"_id":{"$in":users}}),
            BillingTargetKind::Groups => filters.push(doc! {"group_ids":{"$in":groups}}),
            BillingTargetKind::OrgMembers => organizations.push(orgs),
        }
    }
    let mut membership = doc! {"revoked_at":Bson::Null};
    if let Some(after) = &job.cursor {
        filters.push(doc! {"_id":{"$gt":after}});
        membership.insert("member_user_id", doc! {"$gt":after});
    }
    let people = doc! {"$match":{"$and":filters}};
    let (collection, mut pipeline) = if organizations.is_empty() {
        (USERS, vec![people, doc! {"$sort":{"_id":1}}])
    } else {
        // Start at the requested organizations. One person can satisfy the
        // two audiences through different active memberships.
        let ids: Vec<_> = organizations.iter().flat_map(|ids| ids.iter()).collect();
        let active = snapshot::<IdRow>(
            db,
            job,
            USERS,
            vec![
                doc! {"$match":{"_id":{"$in":ids},"is_active":true,"user_type":"org"}},
                doc! {"$project":{"_id":1}},
            ],
        )
        .await?;
        let active: Vec<_> = active.into_iter().map(|org| org.id).collect();
        membership.insert("org_user_id", doc! {"$in":active});
        let mut pipeline = vec![
            doc! {"$match":membership},
            doc! {"$group":{"_id":"$member_user_id","org_ids":{"$addToSet":"$org_user_id"}}},
        ];
        for orgs in organizations {
            pipeline.push(doc! {"$match":{"org_ids":{"$in":orgs}}});
        }
        pipeline.extend([
            doc! {"$sort":{"_id":1}},
            doc! {"$lookup":{
                "from":USERS,"localField":"_id","foreignField":"_id",
                "pipeline":[people,{"$project":{"_id":1}}],"as":"person"
            }},
            doc! {"$match":{"person.0":{"$exists":true}}},
        ]);
        (MEMBERSHIPS, pipeline)
    };
    pipeline.extend([doc! {"$limit":limit as i64+1}, doc! {"$project":{"_id":1}}]);
    snapshot(db, job, collection, pipeline).await
}

async fn preview_page(db: &Database, job: &Job, s: &Schedule, limit: usize) -> AppResult<()> {
    let calendar = if let Some(start) = job.calendar_start {
        let mut periods = snapshot::<Period>(
            db,
            job,
            PERIODS,
            vec![doc! {"$match":{"_id":schedules::period_id(&s.id,start)}}],
        )
        .await?;
        Some(periods.pop().unwrap_or_else(|| {
            schedules::frozen_period(
                s,
                schedules::schedule_period(s.recurrence, start),
                job.created_at,
            )
        }))
    } else {
        None
    };
    let mut people = preview_people(db, job, s, calendar.as_ref(), limit).await?;
    let more = people.len() > limit;
    people.truncate(limit);
    let mut next = job.clone();
    next.cursor = people.last().map(|p| p.id.clone());
    let recipients: HashMap<_, _> = if calendar.is_none() && !people.is_empty() {
        let users: Vec<_> = people.iter().map(|p| &p.id).collect();
        let filter = doc! {"schedule_id":&s.id,"recipient_user_id":{"$in":users}};
        snapshot::<Recipient>(db, job, RECIPIENTS, vec![doc! {"$match":filter}])
            .await?
            .into_iter()
            .map(|r| (r.recipient_user_id.clone(), r))
            .collect()
    } else {
        HashMap::new()
    };
    let mut candidates = Vec::new();
    let mut base_ids = Vec::new();
    for person in people {
        let period = match &calendar {
            Some(period) => period.clone(),
            None => recipient_period(s, job, recipients.get(&person.id), job.created_at)?,
        };
        base_ids.push(schedules::grant_id(&s.id, period.period_start, &person.id));
        candidates.push((person.id, period));
    }
    let mut histories: HashMap<String, Vec<GrantSnapshot>> = HashMap::new();
    if !base_ids.is_empty() {
        let filter = doc! {"$or":[
            {"_id":{"$in":&base_ids}},
            {"refill_origin.base_grant_id":{"$in":&base_ids}}
        ]};
        let pipeline = vec![doc! {"$match":filter}, doc! {"$project":grant_projection()}];
        for row in snapshot::<GrantSnapshot>(db, job, GRANTS, pipeline).await? {
            let grant = &row.grant;
            let base_id = grant
                .refill_origin
                .as_ref()
                .map_or(&grant.id, |origin| &origin.base_grant_id);
            histories.entry(base_id.clone()).or_default().push(row);
        }
    }
    let mut items = Vec::with_capacity(candidates.len());
    for ((user, mut period), id) in candidates.into_iter().zip(base_ids) {
        let rows = histories.remove(&id).unwrap_or_default();
        let item = quote(job, &mut period, &user, &rows, job.created_at)?;
        if next.people >= MAX_COUNT {
            return Err(corrupt());
        }
        next.people += 1;
        next.missing += i64::from(item.action == Action::Seed);
        next.nothing += i64::from(item.action == Action::Skip);
        next.maximum = next
            .maximum
            .checked_add(item.ceiling)
            .map_err(|_| corrupt())?;
        items.push(item);
    }
    run_db_only(
        db,
        &(db, job, items, next, more),
        |tx, (db, job, items, next, more)| {
            Box::pin(async move {
                let rows = db.collection::<Job>(JOBS);
                let filter = doc! {
                    "_id":&job.id, "cursor":job.cursor.as_deref(), "state":"previewing"
                };
                if rows
                    .find_one(filter.clone())
                    .session(&mut *tx)
                    .await?
                    .is_none()
                {
                    return Ok(());
                }
                if fence_schedule(db, tx, job).await?.is_none() {
                    end(db, tx, job, State::Stale).await?;
                    return Ok(());
                }
                let mut update = doc! {
                    "people": next.people, "missing": next.missing, "nothing": next.nothing,
                    "maximum": next.maximum, "cursor": next.cursor.as_deref()
                };
                if !*more {
                    update.insert("cursor", Bson::Null);
                    update.insert("state", "ready");
                    update.insert("confirm_by", doc! {"$add":["$$NOW",900_000]});
                }
                let result = rows
                    .update_one(filter, vec![doc! {"$set":update}])
                    .session(&mut *tx)
                    .await?;
                if result.matched_count == 1 && !items.is_empty() {
                    db.collection::<Item>(ITEMS)
                        .insert_many(items)
                        .session(tx)
                        .await?;
                }
                Ok(())
            })
        },
    )
    .await
}

async fn execute(db: &Database, job: &Job, limit: usize) -> AppResult<()> {
    for _ in 0..limit {
        if !continue_reconcile() {
            break;
        }
        let step = run_db_only(db, &(db, &job.id), |tx, (db, id)| {
            Box::pin(pay_next(db, tx, id))
        })
        .await?;
        match step {
            Step::Pause => break,
            Step::Skipped => continue,
            Step::Paid(id) => {
                #[cfg(test)]
                if SKIP_POSTING.try_with(|_| ()).is_ok() {
                    continue;
                }
                let mut grant = db
                    .collection::<CreditGrant>(GRANTS)
                    .find_one(doc! {"_id":id})
                    .await?
                    .ok_or_else(corrupt)?;
                if grant.issued_ledgered_at.is_none() {
                    grants::journal_issuance(db, &mut grant, database_now(db).await?).await;
                }
            }
        }
    }
    Ok(())
}

enum Step {
    Pause,
    Skipped,
    Paid(String),
}

async fn pay_next(db: &Database, tx: &mut ClientSession, id: &str) -> AppResult<Step> {
    let jobs = db.collection::<Job>(JOBS);
    let Some(job) = jobs
        .find_one(doc! {"_id":id,"state":"running"})
        .session(&mut *tx)
        .await?
    else {
        return Ok(Step::Pause);
    };
    let Some(schedule) = fence_schedule(db, tx, &job).await? else {
        end(db, tx, &job, State::Stale).await?;
        return Ok(Step::Pause);
    };
    let mut filter = doc! {"refill_id":id};
    if let Some(cursor) = &job.cursor {
        filter.insert("user_id", doc! {"$gt":cursor});
    }
    let item = db
        .collection::<Item>(ITEMS)
        .find_one(filter)
        .sort(doc! {"user_id":1})
        .session(&mut *tx)
        .await?;
    let Some(item) = item else {
        let state = if job.people == job.processed {
            State::Completed
        } else {
            State::Failed
        };
        end(db, tx, &job, state).await?;
        return Ok(Step::Pause);
    };
    if item.id != identity("item", id, &item.user_id)
        || item.ceiling < Credits::ZERO
        || job.processed >= job.people
        || job.people > MAX_COUNT
    {
        return Err(corrupt());
    }
    let now = database_now(db).await?;
    let skip = async |tx: &mut ClientSession| {
        progress(db, tx, &job, &item, None).await?;
        Ok(Step::Skipped)
    };
    if item.action == Action::Skip {
        return skip(tx).await;
    }
    let mut filter = people_filter();
    filter.insert("_id", &item.user_id);
    let mut pipeline = vec![doc! {"$match":filter}];
    pipeline.extend(targets::person_memberships());
    let Some(row) = db
        .collection::<Document>(USERS)
        .aggregate(pipeline)
        .session(&mut *tx)
        .await?
        .next(&mut *tx)
        .await
        .transpose()?
    else {
        return skip(tx).await;
    };
    let person: Person = bson::from_document(row).map_err(|_| corrupt())?;
    let mut period = current_period(db, tx, &job, &schedule, &item, now).await?;
    if period.period_start != item.start
        || period.period_end != item.end
        || !person.eligible(&job, &period)
    {
        return skip(tx).await;
    }
    let rows = db.collection::<GrantSnapshot>(GRANTS);
    let filter = base_filter(&schedule, item.start, &item.user_id);
    let history: Vec<GrantSnapshot> = rows
        .find(filter.clone())
        .projection(grant_projection())
        .session(&mut *tx)
        .await?
        .stream(&mut *tx)
        .try_collect()
        .await?;
    if history
        .iter()
        .any(|row| row.grant.active_settlement.is_some())
    {
        return Ok(Step::Pause);
    }
    let mut current = quote(&job, &mut period, &item.user_id, &history, now)?;
    if current.action == Action::Fill {
        current.ceiling = current.ceiling.min(item.ceiling);
    }
    let opens_calendar = current.action == Action::Seed
        && schedule.timing == ScheduleTiming::Calendar
        && matches!(
            schedule.expiry,
            crate::models::credit_schedule::CreditExpiryPolicy::AfterDays { .. }
        );
    if current.action != item.action
        || current.ceiling <= Credits::ZERO
        || current.ceiling > item.ceiling
        || (!opens_calendar && current.expires_at != item.expires_at)
    {
        return skip(tx).await;
    }
    if !history.is_empty() {
        let mut unlocked = filter;
        unlocked.insert("active_settlement", Bson::Null);
        let result = rows
            .update_many(unlocked, doc! {"$inc":{"refill_seq":1_i64}})
            .session(&mut *tx)
            .await?;
        if result.matched_count != history.len() as u64 {
            return Err(corrupt());
        }
    }
    org_membership_authority::fence_live_member(db, &item.user_id, tx).await?;
    match erasure_admission::fence_in_session(db, &item.user_id, tx).await {
        Err(AppError::Conflict(_)) => return skip(tx).await,
        result => result?,
    }
    let grant = if current.action == Action::Seed {
        let mut grant =
            schedules::grants_for_recipients(&schedule, &period, vec![item.user_id.clone()], now)
                .pop()
                .ok_or_else(corrupt)?;
        grant.granted_by.clone_from(&job.created_by);
        grant
    } else {
        refill_grant(&job, &period, &current, now)
    };
    let actor = AuditActor {
        user_id: job.created_by.clone(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    };
    // The conditional progress write accepts the payout in the same
    // transaction as the grant. Check the issuer clock after all fences.
    let issuer_now = schedules::calendar_now();
    #[cfg(test)]
    let issuer_now = TEST_PAYOUT_NOW.try_with(|at| *at).unwrap_or(issuer_now);
    match schedule.timing {
        ScheduleTiming::Calendar
            if schedules::schedule_period(schedule.recurrence, issuer_now).start != item.start =>
        {
            end(db, tx, &job, State::Stale).await?;
            return Ok(Step::Pause);
        }
        ScheduleTiming::Recipient if issuer_now >= item.end => return skip(tx).await,
        _ => {}
    }
    if !progress(db, tx, &job, &item, Some(&current)).await? {
        return skip(tx).await;
    }
    grants::insert_grants(db, std::slice::from_ref(&grant), Some(tx)).await?;
    if current.action == Action::Seed {
        match schedule.timing {
            ScheduleTiming::Calendar => {
                schedules::progress::refresh_count(db, &period, Some(tx)).await?;
            }
            ScheduleTiming::Recipient => {
                let window = SchedulePeriod {
                    start: item.start,
                    end: item.end,
                };
                schedules::recipients::record_renewal(
                    db,
                    &schedule.id,
                    &item.user_id,
                    window,
                    now,
                    Some(tx),
                )
                .await?;
            }
        }
        db.collection::<Schedule>(SCHEDULES)
            .update_one(
                doc! {"_id":&schedule.id},
                doc! {"$max":{"last_disbursed_at":bson::DateTime::from_chrono(now)}},
            )
            .session(&mut *tx)
            .await?;
    }
    audit(db, tx, &actor, "billing.refill.issued", &job, Some(&grant)).await?;
    Ok(Step::Paid(grant.id))
}

async fn progress(
    db: &Database,
    tx: &mut ClientSession,
    job: &Job,
    item: &Item,
    payout: Option<&Item>,
) -> AppResult<bool> {
    let amount = payout.map_or(Credits::ZERO, |p| p.ceiling);
    let issued = job.issued.checked_add(amount).map_err(|_| corrupt())?;
    if issued > job.maximum {
        return Err(corrupt());
    }
    let mut filter = doc! {"_id":&job.id,"state":"running","cursor":job.cursor.as_deref()};
    if let Some(expiry) = payout.and_then(|p| p.expires_at) {
        filter.insert(
            "$expr",
            doc! {"$gt":[bson::DateTime::from_chrono(expiry),"$$NOW"]},
        );
    }
    let mut fields = doc! {"cursor":&item.user_id,"issued":issued};
    let mut update = doc! {"$inc":{"processed":1_i64,"skipped":i64::from(payout.is_none())}};
    if job.processed + 1 == job.people {
        fields.insert("state", "completed");
        update.insert("$currentDate", doc! {"ended_at":true});
    }
    update.insert("$set", fields);
    let jobs = db.collection::<Job>(JOBS);
    if jobs
        .update_one(filter, update)
        .session(&mut *tx)
        .await?
        .matched_count
        == 1
    {
        return Ok(true);
    }
    let row = jobs
        .find_one(doc! {"_id":&job.id})
        .session(tx)
        .await?
        .ok_or_else(missing)?;
    if row.state != State::Running || row.cursor != job.cursor || payout.is_none() {
        return Err(corrupt());
    }
    Ok(false)
}

fn refill_grant(job: &Job, period: &Period, item: &Item, now: DateTime<Utc>) -> CreditGrant {
    let mut grant = grants::GrantTerms {
        batch_id: &job.id,
        amount: item.ceiling,
        scope: &period.scope,
        service_limits: &period.service_limits,
        expires_at: period.expires_at,
        reason: period.reason.as_deref(),
        granted_by: &job.created_by,
    }
    .build(
        identity("refill-grant", &job.id, &item.user_id),
        item.user_id.clone(),
        now,
    );
    for rule in &mut grant.service_limits {
        rule.consumed = Credits::ZERO;
        rule.reserved = Credits::ZERO;
        rule.limit = rule.limit.min(item.ceiling);
    }
    grant.refill_origin = Some(CreditGrantRefillOrigin {
        refill_id: job.id.clone(),
        base_grant_id: schedules::grant_id(&job.schedule_id, item.start, &item.user_id),
    });
    grant
}

async fn current_period(
    db: &Database,
    tx: &mut ClientSession,
    job: &Job,
    s: &Schedule,
    item: &Item,
    now: DateTime<Utc>,
) -> AppResult<Period> {
    if let Some(start) = job.calendar_start {
        let window = schedules::schedule_period(s.recurrence, start);
        schedules::seeding::period_for_seed(db, s, window, now, Some(tx)).await
    } else {
        let recipient = db
            .collection::<Recipient>(RECIPIENTS)
            .find_one(doc! {"schedule_id":&s.id,"recipient_user_id":&item.user_id})
            .session(tx)
            .await?;
        recipient_period(s, job, recipient.as_ref(), schedules::calendar_now())
    }
}
