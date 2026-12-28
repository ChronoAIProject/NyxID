//! Trigger schedules: derived leased work, durable UUID-v5 occurrence identity,
//! and admission fenced in the same transaction as an assistant turn.
pub mod compute;
pub mod continuation;
pub mod direct;
pub mod group;
pub mod notification_delivery;
pub(crate) mod reminder;
pub mod result_delivery;
use super::api_key_mutation_service as transactions;
use super::assistant_engine_policy as policy;
use crate::models::trigger_run::RunOutcome;
use crate::{
    errors::{AppError, AppResult},
    models::{
        trigger::{COLLECTION_NAME as TRIGGERS, Trigger, TriggerDelivery, TriggerStatus},
        trigger_run::{COLLECTION_NAME as RUNS, TriggerRun},
        trigger_schedule::{ThreadPolicy, TriggerSource},
    },
};
use chrono::{DateTime, Duration, Utc};
use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database, IndexModel,
    bson::{self, Document, doc},
    options::{IndexOptions, ReturnDocument},
};
use uuid::Uuid;

pub const OWNER_LIMITS: &str = "trigger_owner_limits";
pub(crate) const GROUP_TASK_AT: &str = "group_task_at";
pub(crate) const GROUP_TASK_ADMISSION_GRACE_MINUTES: i64 = 15;
pub const WORK: &str = "trigger_work";
pub const BUDGETS: &str = "trigger_run_budgets";
pub const LEASE_SECONDS: i64 = 30;
pub const HISTORY_LIMIT: u64 = 1000;

pub fn date(at: DateTime<Utc>) -> bson::DateTime {
    bson::DateTime::from_chrono(at)
}

pub fn run_id(trigger_id: &str, at: DateTime<Utc>) -> String {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("{trigger_id}:{}", at.timestamp_millis()).as_bytes(),
    )
    .to_string()
}

pub async fn indexes(db: &Database) -> mongodb::error::Result<()> {
    for (collection, keys, name, ttl) in [
        (WORK, doc! { "at": 1, "_id": 1 }, "trigger_work_due", false),
        (
            WORK,
            doc! { "trigger_id": 1, "_id": 1 },
            "trigger_work_parent",
            false,
        ),
        (
            RUNS,
            doc! { "trigger_id": 1, "scheduled_at": -1, "_id": -1 },
            "trigger_run_history",
            false,
        ),
        (
            RUNS,
            doc! { "trigger_id": 1, "outcome": 1 },
            "trigger_run_overlap",
            false,
        ),
        (RUNS, doc! { "expires_at": 1 }, "trigger_run_ttl", true),
        // The transcript names an automation turn's automation by its turn.
        (
            RUNS,
            doc! { "user_id": 1, "turn_id": 1 },
            "trigger_run_turn",
            false,
        ),
        (
            BUDGETS,
            doc! { "expires_at": 1 },
            "trigger_budget_ttl",
            true,
        ),
        (
            TRIGGERS,
            doc! { "user_id": 1, "setup_watch_id": 1 },
            "trigger_setup_watch",
            false,
        ),
        (
            TRIGGERS,
            doc! { "user_id": 1, "created_at": -1, "_id": 1 },
            "trigger_owner_created",
            false,
        ),
        (
            TRIGGERS,
            doc! { "user_id": 1, "source": 1 },
            "trigger_owner_source",
            false,
        ),
    ] {
        let mut options = IndexOptions::builder().name(name.to_string()).build();
        if ttl {
            options.expire_after = Some(std::time::Duration::ZERO);
        }
        db.collection::<Document>(collection)
            .create_index(IndexModel::builder().keys(keys).options(options).build())
            .await?;
    }
    for (collection, keys, name, ttl) in [
        (
            crate::models::assistant_direct_handoff::COLLECTION_NAME,
            doc! {"user_id": 1, "run_id": 1, "state": 1},
            "automation_direct_run",
            false,
        ),
        (
            crate::models::assistant_direct_handoff::COLLECTION_NAME,
            doc! {"user_id": 1, "parent_thread_id": 1},
            "automation_direct_parent",
            false,
        ),
        (
            crate::models::assistant_direct_handoff::COLLECTION_NAME,
            doc! {"user_id": 1, "child_thread_id": 1, "state": 1},
            "automation_direct_child",
            false,
        ),
        (
            crate::models::assistant_direct_handoff::COLLECTION_NAME,
            doc! {"expires_at": 1},
            "automation_direct_ttl",
            true,
        ),
    ] {
        let mut options = IndexOptions::builder().name(name.to_owned()).build();
        if ttl {
            options.expire_after = Some(std::time::Duration::ZERO);
        }
        db.collection::<Document>(collection)
            .create_index(IndexModel::builder().keys(keys).options(options).build())
            .await?;
    }
    continuation::indexes(db).await?;
    super::assistant_group_task::indexes(db).await?;
    for (due, name) in [
        (GROUP_TASK_AT, "trigger_group_task_due"),
        (reminder::DUE, "trigger_reminder_due"),
    ] {
        db.collection::<Document>(WORK)
            .create_index(
                IndexModel::builder()
                    .keys(doc! { due: 1, "_id": 1 })
                    .options(
                        IndexOptions::builder()
                            .name(name.to_owned())
                            .partial_filter_expression(doc! { due: {"$type": "date"} })
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }
    Ok(())
}

const SCHEDULE_BATCH: u32 = 100;
const PRIVATE_BATCH: u32 = 32;

pub(crate) fn due_pipeline(now: DateTime<Utc>) -> Vec<Document> {
    let cutoff = date(now);
    let mut pipeline = vec![
        doc! { "$match": { "at": { "$lte": cutoff } } },
        doc! { "$sort": { "at": 1, "_id": 1 } },
        doc! { "$limit": SCHEDULE_BATCH },
        doc! { "$project": { "_id": 1, "at": 1 } },
    ];
    // Separate indexed due keys keep work invisible to incompatible workers.
    for due in [GROUP_TASK_AT, reminder::DUE] {
        pipeline.push(doc! { "$unionWith": { "coll": WORK, "pipeline": [
            { "$match": { due: { "$type": "date", "$lte": cutoff } } },
            { "$sort": { due: 1, "_id": 1 } },
            { "$limit": PRIVATE_BATCH },
            { "$project": { "_id": 1, due: 1 } },
        ] } });
    }
    pipeline
}

pub async fn due(db: &Database, now: DateTime<Utc>) -> AppResult<Vec<Document>> {
    Ok(db
        .collection::<Document>(WORK)
        .aggregate(due_pipeline(now))
        .hint(mongodb::options::Hint::Name("trigger_work_due".into()))
        // Leave room to exhaust the cursor even when all queues fill their batch.
        .batch_size(SCHEDULE_BATCH + 2 * PRIVATE_BATCH + 1)
        .await?
        .try_collect()
        .await?)
}

pub(crate) fn due_key(job: &Document) -> &'static str {
    if job.contains_key(reminder::DUE) {
        reminder::DUE
    } else if job.contains_key(GROUP_TASK_AT) {
        GROUP_TASK_AT
    } else {
        "at"
    }
}

#[cfg(test)]
pub async fn claim(db: &Database, id: &str, now: DateTime<Utc>) -> AppResult<Option<Document>> {
    claim_for_replica(db, id, now, "test").await
}

#[cfg(test)]
pub async fn claim_for_replica(
    db: &Database,
    id: &str,
    now: DateTime<Utc>,
    generation: &str,
) -> AppResult<Option<Document>> {
    let Some(job) = db
        .collection::<Document>(WORK)
        .find_one(doc! {"_id":id})
        .await?
    else {
        return Ok(None);
    };
    claim_due(db, id, now, generation, due_key(&job)).await
}

pub(crate) async fn claim_due(
    db: &Database,
    id: &str,
    now: DateTime<Utc>,
    generation: &str,
    at: &str,
) -> AppResult<Option<Document>> {
    let mut claim = doc! {
        at: {"$cond": [{"$eq": ["$automation_v2", true]},
            date(now + Duration::seconds(continuation::ADMISSION_LEASE_SECONDS)),
            date(now + Duration::seconds(LEASE_SECONDS))]},
        "fence": Uuid::new_v4().to_string(),
        "claim_generation": generation,
        "claimed_wake_generation": {"$cond": [{"$eq": ["$automation_v2", true]}, {"$ifNull": ["$wake_generation", 0]}, "$$REMOVE"]},
        "admission_lease_until": {"$cond": [{"$eq": ["$automation_v2", true]}, date(now + Duration::seconds(continuation::ADMISSION_LEASE_SECONDS)), "$$REMOVE"]},
    };
    if at == GROUP_TASK_AT {
        // The first observed due attempt opens a bounded admission window.
        // Expired leases and full-pool retries keep that original window.
        claim.insert(
            "expires_at",
            doc! {"$ifNull": [
                "$expires_at", date(now + Duration::minutes(GROUP_TASK_ADMISSION_GRACE_MINUTES))
            ]},
        );
    }
    Ok(db
        .collection::<Document>(WORK)
        .find_one_and_update(
            doc! { "_id": id, at: {"$lte": date(now)} },
            vec![doc! {"$set": claim}],
        )
        .return_document(ReturnDocument::After)
        .await?)
}

pub fn retain_shutdown_release(
    db: &Database,
    job: &Document,
    generation: &str,
    runtime: &super::shutdown::Runtime,
) -> super::shutdown::ReleaseTicket {
    let id = job.get_str("_id").unwrap_or_default();
    runtime.register_release(super::shutdown::Release {
        safe_after_stop: job.get_str("kind").ok() != Some("pause_notice"),
        db: db.clone(),
        collection: WORK,
        filter: doc! {
            "_id": id,
            "fence": job.get_str("fence").unwrap_or_default(),
            "claim_generation": generation,
        },
        update: doc! {
            "$set": {due_key(job): bson::DateTime::from_millis(0), "fence": ""},
            "$unset": {"claim_generation": "", "admission_lease_until": ""},
        },
    })
}

pub async fn reschedule(db: &Database, job: &Document, at: Option<DateTime<Utc>>) -> AppResult<()> {
    let id = job.get_str("_id").unwrap_or_default();
    let filter = doc! {
        "_id": id,
        "fence": job.get_str("fence").unwrap_or_default(),
    };
    if job.get_bool("automation_v2").unwrap_or(false)
        && let Some(at) = at
    {
        db.collection::<Document>(WORK).update_one(filter, vec![doc! {"$set": {
            "at": {"$cond": [{"$ne": ["$wake_generation", "$claimed_wake_generation"]}, date(Utc::now()), date(at)]},
            "fence": "", "admission_lease_until": "$$REMOVE", "claim_generation": "$$REMOVE",
            "deferrals": {"$cond": [{"$ne": ["$wake_generation", "$claimed_wake_generation"]}, 0, {"$add": [{"$ifNull": ["$deferrals", 0]}, 1]}]},
        }}]).await?;
    } else if let Some(at) = at {
        db.collection::<Document>(WORK)
            .update_one(
                filter,
                doc! { "$set": {due_key(job):date(at)}, "$unset": {"claim_generation": ""} },
            )
            .await?;
    } else {
        db.collection::<Document>(WORK).delete_one(filter).await?;
    }
    Ok(())
}

pub async fn set_schedule_job(
    db: &Database,
    trigger: &Trigger,
    session: &mut ClientSession,
) -> AppResult<()> {
    let id = format!("schedule:{}", trigger.id);
    let due = if trigger.reminder.is_some() {
        reminder::DUE
    } else {
        "at"
    };
    if trigger.source == TriggerSource::Schedule
        && trigger.status == TriggerStatus::Active
        && let Some(at) = trigger.schedule_state.next_due_at
    {
        super::erasure_admission::fence_in_session(db, &trigger.user_id, session).await?;
        db.collection::<Document>(WORK)
            .replace_one(
                doc! { "_id": &id },
                doc! {
                    "_id": &id,
                    "kind": "schedule",
                    "trigger_id": &trigger.id,
                    "user_id": &trigger.user_id,
                    due: date(at),
                    "fence": "",
                },
            )
            .upsert(true)
            .session(session)
            .await?;
    } else {
        db.collection::<Document>(WORK)
            .delete_one(doc! { "_id": id })
            .session(session)
            .await?;
    }
    Ok(())
}

pub fn new_run(trigger: &Trigger, at: DateTime<Utc>, deadline: DateTime<Utc>) -> TriggerRun {
    TriggerRun {
        source: Some(trigger.source),
        configured_agent_id: match &trigger.delivery {
            crate::models::trigger::TriggerDelivery::Assistant { agent_id, .. } => {
                Some(agent_id.clone())
            }
            _ => None,
        },
        org_specialist_owner_id: None,
        member_use: Default::default(),
        coordinator: None,
        work: None,
        trigger_generation: None,
        dispatch_at: None,
        terminal_result_recorded: false,
        attempts: None,
        capacity_wait_ms: None,
        id: run_id(&trigger.id, at),
        trigger_id: trigger.id.clone(),
        user_id: trigger.user_id.clone(),
        scheduled_at: at,
        deadline,
        outcome: RunOutcome::Pending,
        confirmation_policy: None,
        reason: None,
        blocking_run_id: None,
        failure_reason: None,
        started_at: None,
        finished_at: None,
        thread_id: None,
        turn_id: None,
        duration_ms: None,
        missed: None,
        waiting_for: Vec::new(),
        result_claimed: false,
        execution_outcome: None,
        notification_delivery: None,
        image_refs: Vec::new(),
        delegated_image_refs: Vec::new(),
        image_refs_truncated: 0,
        agent_id: None,
        deliver_to: Default::default(),
        label: trigger.label.clone(),
        fence: String::new(),
        lease_until: Utc::now(),
        expires_at: Utc::now() + Duration::days(90),
    }
}

pub(crate) async fn insert_run(
    db: &Database,
    run: &TriggerRun,
    session: &mut ClientSession,
) -> AppResult<TriggerRun> {
    super::erasure_admission::fence_in_session(db, &run.user_id, session).await?;
    let stored = db
        .collection::<Document>(TRIGGERS)
        .find_one_and_update(
            doc! { "_id": &run.trigger_id, "user_id": &run.user_id, "status": "active" },
            doc! { "$inc": {"run_version":1,"history_count":1} },
        )
        .session(&mut *session)
        .await?
        .ok_or(AppError::TriggerNotFound)?;
    if !stored.contains_key("history_count") {
        let count = db
            .collection::<Document>(RUNS)
            .count_documents(doc! { "trigger_id": &run.trigger_id })
            .session(&mut *session)
            .await?;
        db.collection::<Document>(TRIGGERS)
            .update_one(
                doc! { "_id": &run.trigger_id },
                doc! { "$set": {"history_count": count as i64 + 1} },
            )
            .session(&mut *session)
            .await?;
    }
    let mut trigger: Trigger = bson::from_document(stored)
        .map_err(|error| AppError::Internal(format!("Read trigger during admission: {error}")))?;
    reminder::project(&mut trigger);
    let outstanding = doc! {
        "trigger_id": &run.trigger_id,
        "user_id": &run.user_id,
        "outcome": {
            "$in": [
                RunOutcome::Pending.as_str(),
                RunOutcome::Started.as_str(),
                RunOutcome::Waiting.as_str(),
            ],
        },
        "reason": { "$nin": ["overlap_skip", "queue_full"] },
    };
    let mut run = run.clone();
    if trigger.overlap == crate::models::trigger_schedule::OverlapPolicy::Skip {
        if let Some(blocking_run_id) = find_blocking_run(db, outstanding, Some(session)).await? {
            run.reason = Some("overlap_skip".into());
            run.blocking_run_id = Some(blocking_run_id);
        }
    } else if db
        .collection::<Document>(RUNS)
        .count_documents(outstanding)
        .limit(2)
        .session(&mut *session)
        .await?
        >= 2
    {
        run.reason = Some("queue_full".into());
    }
    if let TriggerDelivery::Assistant { agent_id, .. } = &trigger.delivery {
        // Persist the target even for a denied occurrence. Re-adding a person must
        // never turn a previously refused occurrence into eligible queued work.
        let org = match trigger
            .assistant_target_owner
            .as_ref()
            .filter(|target| &target.agent_id == agent_id)
            .map(|target| target.owner_id.as_str())
        {
            Some(owner) if owner == run.user_id => None,
            Some(owner) => Some(owner.to_owned()),
            None => {
                let agent = db
                    .collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
                    .find_one(doc! {"_id":agent_id})
                    .projection(doc! {"user_id":1})
                    .session(&mut *session)
                    .await?;
                let owner = agent.as_ref().and_then(|a| a.get_str("user_id").ok());
                let mut org = None;
                if let Some(owner) = owner {
                    let resolved = if owner == run.user_id {
                        Some(owner)
                    } else {
                        let identity = db
                            .collection::<Document>("users")
                            .find_one(doc! {"_id":owner})
                            .projection(doc! {"user_type":1})
                            .session(&mut *session)
                            .await?;
                        identity.as_ref().map(|row| {
                            if row.get_str("user_type") == Ok("org") {
                                org = Some(owner.to_owned());
                                owner
                            } else {
                                run.user_id.as_str()
                            }
                        })
                    };
                    if let Some(resolved) = resolved {
                        db.collection::<Document>(TRIGGERS)
                            .update_one(
                                doc! {"_id":&trigger.id},
                                doc! {"$set":{"assistant_target_owner":{"agent_id":agent_id,"owner_id":resolved}}},
                            )
                            .session(&mut *session)
                            .await?;
                    }
                }
                org
            }
        };
        if let Some(org) = org {
            run.agent_id = Some(agent_id.clone());
            match super::org_agent_service::fence_member_use(
                db,
                session,
                &run.user_id,
                &org,
                agent_id,
                false,
            )
            .await
            {
                Ok(revision)
                    if revision.eligibility_revision
                        == trigger
                            .assistant_target_owner
                            .as_ref()
                            .map_or(0, |t| t.eligibility_revision) =>
                {
                    run.member_use = revision
                }
                Ok(_) => run.reason = Some("target_unavailable".into()),
                Err(AppError::Forbidden(_) | AppError::NotFound(_)) => {
                    run.reason = Some("target_unavailable".into())
                }
                Err(error) => return Err(error),
            }
            run.org_specialist_owner_id = Some(org);
        }
    }
    let due = if trigger.reminder.is_some() {
        reminder::DUE
    } else {
        "at"
    };
    db.collection::<TriggerRun>(RUNS)
        .insert_one(&run)
        .session(&mut *session)
        .await?;
    db.collection::<Document>(WORK)
        .insert_one(doc! {
            "_id": &run.id,
            "kind": "run",
            "trigger_id": &run.trigger_id,
            "user_id": &run.user_id,
            due: date(run.dispatch_at.unwrap_or_else(Utc::now)),
            "fence": "",
        })
        .session(session)
        .await?;
    Ok(run)
}

async fn find_blocking_run(
    db: &Database,
    filter: Document,
    session: Option<&mut ClientSession>,
) -> AppResult<Option<String>> {
    let runs = db.collection::<Document>(RUNS);
    let lookup = runs
        .find_one(filter)
        .sort(doc! { "scheduled_at": 1, "_id": 1 })
        .projection(doc! { "_id": 1 });
    let blocker = match session {
        Some(session) => lookup.session(session).await?,
        None => lookup.await?,
    };
    blocker
        .map(|row| {
            row.get_str("_id")
                .map(str::to_owned)
                .map_err(|error| AppError::Internal(format!("Read blocking schedule run: {error}")))
        })
        .transpose()
}

pub(crate) async fn find_running_blocker(
    db: &Database,
    run: &TriggerRun,
    session: Option<&mut ClientSession>,
) -> AppResult<Option<String>> {
    find_blocking_run(
        db,
        doc! {
            "trigger_id": &run.trigger_id,
            "user_id": &run.user_id,
            "_id": { "$ne": &run.id },
            "outcome": { "$in": [RunOutcome::Started.as_str(), RunOutcome::Waiting.as_str()] },
        },
        session,
    )
    .await
}

/// Advance the schedule and create its occurrence in one transaction. The job's
/// fence rejects an expired worker even if it computed the same next time.
pub async fn claim_occurrence(
    db: &Database,
    job: &Document,
    now: DateTime<Utc>,
) -> AppResult<Option<TriggerRun>> {
    let mut session = db.client().start_session().await?;
    let job = job.clone();
    let audit_db = db.clone();
    let db = db.clone();
    let claimed = session
        .start_transaction()
        .and_run2(async move |session| {
            let result: AppResult<_> = async {
                let fence = doc! {
                    "_id": job.get_str("_id").unwrap_or_default(),
                    "fence": job.get_str("fence").unwrap_or_default(),
                    due_key(&job): { "$gt": date(now) },
                };
                if db
                    .collection::<Document>(WORK)
                    .find_one(fence.clone())
                    .session(&mut *session)
                    .await?
                    .is_none()
                {
                    return Ok(None);
                }
                let Some(mut trigger) = db
                    .collection::<Trigger>(TRIGGERS)
                    .find_one(doc! { "_id": job.get_str("trigger_id").unwrap_or_default() })
                    .session(&mut *session)
                    .await?
                else {
                    db.collection::<Document>(WORK)
                        .delete_one(fence)
                        .session(&mut *session)
                        .await?;
                    return Ok(None);
                };
                if trigger.status != TriggerStatus::Active
                    || trigger.source != TriggerSource::Schedule
                {
                    db.collection::<Document>(WORK)
                        .delete_one(fence)
                        .session(&mut *session)
                        .await?;
                    return Ok(None);
                }
                reminder::project(&mut trigger);
                let spec = trigger
                    .schedule
                    .as_ref()
                    .ok_or_else(|| AppError::Internal("Schedule specification missing".into()))?;
                let Some(due) = trigger.schedule_state.next_due_at.filter(|due| *due <= now) else {
                    return Ok(None);
                };
                let at = compute::latest(spec, now)?.unwrap_or(due).max(due);
                let mut run = new_run(&trigger, at, at + compute::grace(spec, at)?);
                run.dispatch_at = Some(at + dispatch_offset(&trigger.id, spec, at)?);
                let run = insert_run(&db, &run, session).await?;
                // Catch-up executes only the newest occurrence. All missed work is
                // one metadata-only summary with one deterministic identity/audit.
                let missed = if due < at {
                    let through =
                        compute::latest(spec, at - Duration::milliseconds(1))?.unwrap_or(due);
                    let mut summary = new_run(&trigger, due, due);
                    summary.outcome = RunOutcome::Skipped;
                    summary.reason = Some("missed_window".into());
                    summary.finished_at = Some(now);
                    summary.missed = Some(crate::models::trigger_run::MissedOccurrences {
                        count: compute::missed_count(spec, due, at)?,
                        from: due,
                        through,
                    });
                    db.collection::<TriggerRun>(RUNS)
                        .insert_one(&summary)
                        .session(&mut *session)
                        .await?;
                    db.collection::<Trigger>(TRIGGERS)
                        .update_one(
                            doc! { "_id": &trigger.id },
                            doc! { "$inc": {"history_count": 1} },
                        )
                        .session(&mut *session)
                        .await?;
                    Some(summary)
                } else {
                    None
                };
                trigger.schedule_state.occurrences =
                    trigger.schedule_state.occurrences.saturating_add(1);
                trigger.schedule_state.next_due_at = if spec
                    .max_runs
                    .is_some_and(|max| trigger.schedule_state.occurrences >= max)
                {
                    None
                } else {
                    compute::next(spec, now)?
                };
                db.collection::<Trigger>(TRIGGERS).update_one(doc! { "_id": &trigger.id },doc! {
                    "$set": {
                        "schedule_state.next_due_at": trigger.schedule_state.next_due_at.map(date),
                        "schedule_state.occurrences": i64::from(trigger.schedule_state.occurrences),
                    },
                }).session(&mut *session).await?;
                set_schedule_job(&db, &trigger, session).await?;
                Ok(Some((run, missed)))
            }
            .await;
            transactions::transaction_result(result)
        })
        .await
        .map_err(transactions::map_transaction_error)?;
    if let Some((run, skipped)) = claimed {
        if let Some(item) = skipped {
            let missed = item.missed.as_ref().expect("summary metadata");
            audit(
                &audit_db,
                &item.user_id,
                "trigger_occurrences_missed",
                doc! {
                    "trigger_id": &item.trigger_id,
                    "run_id": &item.id,
                    "count": missed.count as i64,
                    "from": date(missed.from),
                    "through": date(missed.through),
                },
            )
            .await;
        }
        trim_history(&audit_db, &run.trigger_id).await?;
        Ok(Some(run))
    } else {
        Ok(None)
    }
}

pub async fn enqueue_now(db: &Database, trigger: &Trigger) -> AppResult<TriggerRun> {
    if trigger.reminder.is_some() {
        return Err(AppError::ValidationError(
            "One-time reminders cannot run manually".into(),
        ));
    }
    if trigger.status != TriggerStatus::Active {
        return Err(AppError::ValidationError(
            "Resume this trigger before running it".into(),
        ));
    }
    let now = Utc::now();
    let grace = trigger
        .schedule
        .as_ref()
        .map(|s| compute::grace(s, now))
        .transpose()?
        .unwrap_or(Duration::hours(1));
    let run = new_run(trigger, now, now + grace);
    let db = db.clone();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            transactions::transaction_result(insert_run(&db, &run, session).await)
        })
        .await
        .map_err(transactions::map_transaction_error)
}

pub async fn get_run(db: &Database, trigger: &Trigger, run_id: &str) -> AppResult<TriggerRun> {
    db.collection::<TriggerRun>(RUNS)
        .find_one(doc! { "_id": run_id, "trigger_id": &trigger.id, "user_id": &trigger.user_id })
        .await?
        .ok_or(AppError::TriggerNotFound)
}

pub async fn history(
    db: &Database,
    trigger: &Trigger,
    before: Option<DateTime<Utc>>,
    before_id: Option<&str>,
) -> AppResult<Vec<TriggerRun>> {
    let mut filter = doc! { "trigger_id": &trigger.id, "user_id": &trigger.user_id };
    if let Some(before) = before {
        if let Some(id) = before_id {
            filter.insert(
                "$or",
                vec![
                    doc! { "scheduled_at": {"$lt":date(before)} },
                    doc! { "scheduled_at": date(before), "_id": {"$lt":id} },
                ],
            );
        } else {
            filter.insert("scheduled_at", doc! { "$lt": date(before) });
        }
    }
    Ok(db
        .collection::<TriggerRun>(RUNS)
        .find(filter)
        .sort(doc! { "scheduled_at": -1, "_id": -1 })
        .limit(100)
        .await?
        .try_collect()
        .await?)
}

/// Preserve who chose the terminal code, including when recovering an old reply.
#[derive(Clone, Copy)]
pub enum FinishReason<'a> {
    Scheduler(Option<&'a str>),
    SettledTurn(&'a str),
    Overlap { blocking_run_id: &'a str },
}

impl<'a> FinishReason<'a> {
    pub fn from_result(turn: Option<&'a str>, delivery: Option<&'a str>) -> Self {
        turn.map_or(Self::Scheduler(delivery), Self::SettledTurn)
    }

    fn code(self) -> Option<&'a str> {
        match self {
            Self::Scheduler(code) => code,
            Self::SettledTurn(code) => Some(code),
            Self::Overlap { .. } => Some("overlap"),
        }
    }
}

pub async fn finish(
    db: &Database,
    run_id: &str,
    outcome: RunOutcome,
    reason: Option<&str>,
    frontend: &str,
) -> AppResult<()> {
    finish_matching(
        db,
        doc! {"_id": run_id, "outcome": {"$in": ["pending", "started", "waiting"]}},
        outcome,
        FinishReason::Scheduler(reason),
        frontend,
    )
    .await
}

pub async fn finish_thread_result(
    db: &Database,
    run: &TriggerRun,
    error: Option<&str>,
    frontend: &str,
) -> AppResult<()> {
    finish_matching(
        db,
        doc! {
            "_id": &run.id,
            "user_id": &run.user_id,
            "thread_id": &run.thread_id,
            "turn_id": &run.turn_id,
            "outcome": RunOutcome::Started.as_str(),
        },
        if error.is_some() {
            RunOutcome::Failed
        } else {
            RunOutcome::Completed
        },
        FinishReason::from_result(error, None),
        frontend,
    )
    .await
}

async fn finish_matching(
    db: &Database,
    filter: Document,
    outcome: RunOutcome,
    reason: FinishReason<'_>,
    frontend: &str,
) -> AppResult<()> {
    let mut session = db.client().start_session().await?;
    let run = session
        .start_transaction()
        .and_run(
            (db, filter, outcome, reason, frontend),
            |session, (db, filter, outcome, reason, frontend)| {
                Box::pin(async move {
                    let result = Box::pin(finish_update(
                        db,
                        filter.clone(),
                        *outcome,
                        *reason,
                        frontend,
                        session,
                    ))
                    .await;
                    transactions::transaction_result(result)
                })
            },
        )
        .await
        .map_err(transactions::map_transaction_error)?;
    if let Some(run) = run {
        finish_record(db, &run).await?;
    }
    Ok(())
}

/// Fenced terminal decisions belong only to the current worker.
pub fn finish_claimed<'a>(
    db: &'a Database,
    job: &'a Document,
    run_id: &'a str,
    outcome: RunOutcome,
    reason: Option<&'a str>,
    frontend: &'a str,
) -> futures::future::BoxFuture<'a, AppResult<()>> {
    // The scheduler settles many exit paths. Keep each transaction's state
    // out of its polling frame while it starts a complete assistant turn.
    Box::pin(finish_claimed_inner(
        db, job, run_id, outcome, reason, None, frontend,
    ))
}

pub fn finish_overlap_skip<'a>(
    db: &'a Database,
    job: &'a Document,
    run_id: &'a str,
    blocking_run_id: &'a str,
    frontend: &'a str,
) -> futures::future::BoxFuture<'a, AppResult<()>> {
    Box::pin(finish_claimed_inner(
        db,
        job,
        run_id,
        RunOutcome::Skipped,
        Some("overlap"),
        Some(blocking_run_id),
        frontend,
    ))
}

async fn finish_claimed_inner(
    db: &Database,
    job: &Document,
    run_id: &str,
    outcome: RunOutcome,
    reason: Option<&str>,
    blocking_run_id: Option<&str>,
    frontend: &str,
) -> AppResult<()> {
    let mut session = db.client().start_session().await?;
    let work_db = db.clone();
    let job = job.clone();
    let id = run_id.to_owned();

    let reason = reason.map(str::to_owned);
    let blocking_run_id = blocking_run_id.map(str::to_owned);
    let frontend = frontend.to_owned();
    let run = session
        .start_transaction()
        .and_run2(async move |session| {
            let result: AppResult<_> = async {
                if work_db
                    .collection::<Document>(WORK)
                    .update_one(
                        doc! {
                            "_id": &id,
                            "fence": job.get_str("fence").unwrap_or_default(),
                            due_key(&job): { "$gt": date(Utc::now()) },
                        },
                        doc! { "$inc": {"settlement_version":1} },
                    )
                    .session(&mut *session)
                    .await?
                    .matched_count
                    == 0
                {
                    return Ok(None);
                }
                Box::pin(finish_update(
                    &work_db,
                    doc! {
                        "_id": &id,
                        "outcome": { "$in": [RunOutcome::Pending.as_str(),RunOutcome::Waiting.as_str()] },
                    },
                    outcome,
                    blocking_run_id.as_deref().map_or(
                        FinishReason::Scheduler(reason.as_deref()),
                        |blocking_run_id| FinishReason::Overlap { blocking_run_id },
                    ),
                    &frontend,
                    session,
                ))
                .await
            }
            .await;
            transactions::transaction_result(result)
        })
        .await
        .map_err(transactions::map_transaction_error)?;
    if let Some(run) = run {
        finish_record(db, &run).await?;
    }
    Ok(())
}

fn scheduler_failure(
    reason: Option<&str>,
) -> Box<crate::models::assistant_message::TurnFailureReason> {
    let code = reason
        .and_then(super::assistant_nyxagent::diagnostic_code)
        .unwrap_or("run_failed");
    Box::new(crate::models::assistant_message::TurnFailureReason::new(
        "nyxid",
        "scheduler",
        code,
        None,
    ))
}

async fn finish_update(
    db: &Database,
    filter: Document,
    outcome: RunOutcome,
    finish_reason: FinishReason<'_>,
    frontend: &str,
    session: &mut ClientSession,
) -> AppResult<Option<TriggerRun>> {
    let reason = finish_reason.code();
    let now = Utc::now();
    let collection = db.collection::<TriggerRun>(RUNS);
    let mut fields = doc! {
        "outcome": outcome.as_str(),
        "reason": {"$cond": [{"$and": [{"$eq": ["$coordinator.protocol", 2]}, outcome == RunOutcome::Completed && reason.is_none()]}, "coordinator_completed", {"$literal": reason}]},
        "finished_at": date(now),
        "duration_ms": {
            "$cond": [
                { "$ne": ["$started_at", null] },
                { "$subtract": [date(now), "$started_at"] },
                null,
            ],
        },
    };
    if let FinishReason::Overlap { blocking_run_id } = finish_reason {
        fields.insert("blocking_run_id", doc! { "$literal": blocking_run_id });
    }
    if reason == Some("cancelled") {
        fields.insert("failure_reason", bson::Bson::Null);
    } else if outcome == RunOutcome::Failed
        && let FinishReason::Scheduler(reason) = finish_reason
    {
        let fallback = bson::to_bson(&scheduler_failure(reason))
            .map_err(|e| AppError::Internal(e.to_string()))?;
        fields.insert(
            "failure_reason",
            doc! {"$ifNull": ["$failure_reason", {"$literal": fallback}]},
        );
    }
    let action = collection
        .find_one_and_update(filter, vec![doc! {"$set": fields}])
        .return_document(ReturnDocument::After);
    let mut run = action.session(&mut *session).await?;
    if let Some(run) = &mut run {
        notification_delivery::notice_in_session(db, run, frontend, session).await?;
        Box::pin(
            super::assistant_notification_service::record_run_terminal_in_session(db, session, run),
        )
        .await?;
        Box::pin(record_terminal_in_session(
            db, session, run, reason, frontend,
        ))
        .await?;
        run.terminal_result_recorded = true;
        if run.coordinator.as_ref().is_some_and(|c| c.protocol == 2) {
            continuation::retire_work_in_session(
                db,
                run,
                reason.unwrap_or("coordinator_completed"),
                session,
            )
            .await?;
        }
    }
    Ok(run)
}

async fn finish_record(db: &Database, run: &TriggerRun) -> AppResult<()> {
    db.collection::<Document>(WORK)
        .delete_one(doc! { "_id": &run.id })
        .await?;
    project_last_run(db, run, None).await?;
    audit(
        db,
        &run.user_id,
        "trigger_run_outcome",
        doc! {
            "trigger_id": &run.trigger_id,
            "run_id": &run.id,
            "outcome": run.outcome.as_str(),
            "reason": &run.reason,
        },
    )
    .await;
    trim_history(db, &run.trigger_id).await
}

/// The list/tool projection also shows pending delivery, without changing the
/// authored trigger generation or deleting its recovery work.
pub(super) async fn project_last_run(
    db: &Database,
    run: &TriggerRun,
    session: Option<&mut ClientSession>,
) -> AppResult<()> {
    let last_run = bson::to_bson(run)
        .map_err(|error| AppError::Internal(format!("Serialize trigger run: {error}")))?;
    let collection = db.collection::<Trigger>(TRIGGERS);
    let action = collection.update_one(
        doc! {
            "_id": &run.trigger_id,
            "$or": [
                { "schedule_state.last_run": null },
                { "schedule_state.last_run.scheduled_at": { "$lte": date(run.scheduled_at) } },
            ],
        },
        doc! {
            "$set": {
                "schedule_state.last_run": last_run,
            },
        },
    );
    if let Some(session) = session {
        action.session(session).await?;
    } else {
        action.await?;
    }
    Ok(())
}

async fn trim_history(db: &Database, trigger_id: &str) -> AppResult<()> {
    // One projected point read on the common path. Inserts increment this
    // counter transactionally; TTL deletion may overestimate, never underestimate.
    let Some(trigger) = db
        .collection::<Document>(TRIGGERS)
        .find_one(doc! { "_id": trigger_id })
        .projection(doc! { "history_count": 1 })
        .await?
    else {
        return Ok(());
    };
    let count = trigger
        .get_i64("history_count")
        .ok()
        .or_else(|| trigger.get_i32("history_count").ok().map(i64::from));
    if count.is_some_and(|count| count <= HISTORY_LIMIT as i64) {
        return Ok(());
    }
    let db = db.clone();
    let trigger_id = trigger_id.to_owned();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            let result: AppResult<()> = async {
                db.collection::<Document>(TRIGGERS)
                    .update_one(
                        doc! { "_id": &trigger_id },
                        doc! { "$inc": {"history_version": 1} },
                    )
                    .session(&mut *session)
                    .await?;
                let count = db
                    .collection::<Document>(RUNS)
                    .count_documents(doc! { "trigger_id": &trigger_id })
                    .session(&mut *session)
                    .await?;
                let mut deleted = 0;
                if count > HISTORY_LIMIT {
                    let mut cursor = db
                        .collection::<Document>(RUNS)
                        .find(doc! {
                            "trigger_id": &trigger_id,
                            "outcome": {
                                "$in": [
                                    RunOutcome::Completed.as_str(),
                                    RunOutcome::Failed.as_str(),
                                    RunOutcome::Skipped.as_str(),
                                ],
                            },
                        })
                        .sort(doc! { "scheduled_at": 1, "_id": 1 })
                        .limit((count - HISTORY_LIMIT).min(HISTORY_LIMIT) as i64)
                        .projection(doc! { "_id": 1 })
                        .session(&mut *session)
                        .await?;
                    let mut ids = Vec::new();
                    while let Some(row) = cursor.next(&mut *session).await.transpose()? {
                        if let Ok(id) = row.get_str("_id") {
                            ids.push(id.to_owned());
                        }
                    }
                    if !ids.is_empty() {
                        deleted = db
                            .collection::<Document>(RUNS)
                            .delete_many(doc! { "_id": {"$in": ids} })
                            .session(&mut *session)
                            .await?
                            .deleted_count;
                    }
                }
                db.collection::<Document>(TRIGGERS)
                    .update_one(
                        doc! { "_id": &trigger_id },
                        doc! { "$set": {"history_count": (count - deleted) as i64} },
                    )
                    .session(session)
                    .await?;
                Ok(())
            }
            .await;
            transactions::transaction_result(result)
        })
        .await
        .map_err(transactions::map_transaction_error)
}

pub async fn audit(db: &Database, owner: &str, event: &str, metadata: Document) {
    let _ = super::audit_service::log_actor_event(
        db.clone(),
        &super::audit_service::AuditActor {
            user_id: owner.into(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        },
        event,
        Some(serde_json::to_value(metadata).unwrap_or_default()),
    )
    .await;
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_BUDGET_NOW: DateTime<Utc>;
}

/// Debit one automation admission while committing its owned turn.
pub(crate) async fn charge_owner_budget_in_session(
    db: &Database,
    owner: &str,
    now: DateTime<Utc>,
    session: &mut ClientSession,
) -> AppResult<()> {
    #[cfg(test)]
    let now = TEST_BUDGET_NOW.try_with(|at| *at).unwrap_or(now);
    let settings = db
        .collection::<crate::models::assistant_settings::AssistantSettings>(
            crate::models::assistant_settings::COLLECTION_NAME,
        )
        .find_one(doc! { "_id": owner })
        .session(&mut *session)
        .await?
        .unwrap_or_else(|| crate::models::assistant_settings::AssistantSettings::defaults(owner));
    let hour = now.timestamp().div_euclid(3600);
    let day = now.timestamp().div_euclid(86400);
    let current = db
        .collection::<Document>(BUDGETS)
        .find_one(doc! { "_id": owner })
        .session(&mut *session)
        .await?
        .unwrap_or_default();
    let hourly = if current.get_i64("hour").ok() == Some(hour) {
        current.get_i32("hourly").unwrap_or_default()
    } else {
        0
    };
    let daily = if current.get_i64("day").ok() == Some(day) {
        current.get_i32("daily").unwrap_or_default()
    } else {
        0
    };
    if hourly >= settings.trigger_runs_per_hour || daily >= settings.trigger_runs_per_day {
        return Err(AppError::TriggerRateLimited);
    }
    db.collection::<Document>(BUDGETS)
        .update_one(
            doc! { "_id": owner },
            doc! {
                "$set": {
                    "hour": hour,
                    "day": day,
                    "hourly": hourly+1,
                    "daily": daily+1,
                    "expires_at": date(now+Duration::days(2)),
                },
            },
        )
        .upsert(true)
        .session(&mut *session)
        .await?;
    Ok(())
}

#[derive(Clone, Debug)]
pub struct TurnClaim {
    /// Server readiness decision; only first admission may enroll.
    pub enroll_v2: bool,
    pub run_id: String,
    pub fence: String,
    pub trigger_updated_at: DateTime<Utc>,
    pub continuation: bool,
}

/// Used inside begin_turn or a frozen reminder publication. A committed
/// turn and its run barrier cannot be separated by a crash or a lease expiry.
pub fn admit_turn<'a>(
    db: &'a Database,
    owner: &'a str,
    claim: &'a TurnClaim,
    thread: &'a str,
    turn: &'a str,
    member_use: crate::models::org_membership::MemberUse,
    session: &'a mut ClientSession,
) -> futures::future::BoxFuture<'a, AppResult<Option<crate::models::trigger_run::AutomationWork>>> {
    // Keep the schedule's transaction state out of the enclosing owner-turn
    // admission future, which also carries the assistant's authority fences.
    Box::pin(admit_turn_inner(
        db, owner, claim, thread, turn, member_use, session,
    ))
}

async fn admit_turn_inner(
    db: &Database,
    owner: &str,
    claim: &TurnClaim,
    thread: &str,
    turn: &str,
    member_use: crate::models::org_membership::MemberUse,
    session: &mut ClientSession,
) -> AppResult<Option<crate::models::trigger_run::AutomationWork>> {
    let now = Utc::now();
    let mut run_filter = doc! {
        "_id": &claim.run_id,
        "user_id": owner,
        "outcome": if claim.continuation {
        RunOutcome::Waiting.as_str()
    } else {
        RunOutcome::Pending.as_str()
    },
    };
    if !claim.continuation {
        run_filter.insert("deadline", doc! { "$gte": date(now) });
    }
    let run = db
        .collection::<TriggerRun>(RUNS)
        .find_one(run_filter)
        .session(&mut *session)
        .await?
        .ok_or_else(|| AppError::Conflict("trigger_run_unavailable".into()))?;
    let mut trigger = db
        .collection::<Trigger>(TRIGGERS)
        .find_one_and_update(
            doc! {
                "_id": &run.trigger_id,
                "user_id": owner,
                "status": "active",
                "updated_at": date(claim.trigger_updated_at),
            },
            doc! { "$inc": {"run_version":1} },
        )
        .session(&mut *session)
        .await?
        .ok_or_else(|| AppError::Conflict("trigger_paused".into()))?;
    if trigger.reminder.is_some() {
        if turn != run.id || !reminder::valid_run(&trigger, &run) {
            return Err(AppError::TriggerDeliveryUnsupported);
        }
        reminder::project(&mut trigger);
    }
    let (key, lease) = if trigger.reminder.is_some() {
        (reminder::DUE, LEASE_SECONDS)
    } else {
        ("at", super::assistant_nyxagent::ACTIVE_TURN_TTL_SECS)
    };
    if db
        .collection::<Document>(WORK)
        .update_one(
            doc! { "_id": &run.id, "fence": &claim.fence, key: {"$gt":date(now)} },
            doc! { "$set": {key: date(now+Duration::seconds(lease))} },
        )
        .session(&mut *session)
        .await?
        .matched_count
        == 0
    {
        return Err(AppError::Conflict("trigger_lease_lost".into()));
    }
    if run.member_use != member_use || run.reason.as_deref() == Some("target_unavailable") {
        return Err(AppError::Forbidden("Specialist use access changed".into()));
    }
    if let Some(blocking_run_id) = find_running_blocker(db, &run, Some(session)).await? {
        return Err(match trigger.overlap {
            crate::models::trigger_schedule::OverlapPolicy::Skip => {
                AppError::TriggerOverlapSkip { blocking_run_id }
            }
            _ => AppError::Conflict("trigger_overlap_queue".into()),
        });
    }
    if !claim.continuation {
        let oldest = db
            .collection::<TriggerRun>(RUNS)
            .find_one(doc! {
                "trigger_id": &run.trigger_id,
                "user_id": owner,
                "outcome": RunOutcome::Pending.as_str(),
                "reason": { "$nin": ["overlap_skip", "queue_full"] },
            })
            .sort(doc! { "scheduled_at": 1, "_id": 1 })
            .session(&mut *session)
            .await?;
        if oldest.is_some_and(|oldest| oldest.id != run.id) {
            return Err(AppError::Conflict("trigger_overlap_queue".into()));
        }
    }
    let owner_row = db
        .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! { "_id": owner, "is_active": true })
        .session(&mut *session)
        .await?
        .ok_or_else(|| AppError::Forbidden("Automation owner unavailable".into()))?;
    if !owner_row.user_type.is_person() {
        return Err(AppError::Forbidden("Automations belong to a person".into()));
    }
    if !claim.continuation {
        charge_owner_budget_in_session(db, owner, now, session).await?;
    }
    let mut coordinator = run.coordinator.clone();
    if !claim.continuation && claim.enroll_v2 {
        coordinator = Some(continuation::state(now, run.expires_at));
    }
    if let Some(state) = coordinator.as_mut() {
        if state.protocol != 2 || state.deadline <= now {
            return Err(AppError::Conflict("coordinator_timeout".into()));
        }
        if claim.continuation {
            if state.continuations >= continuation::CONTINUATION_LIMIT {
                return Err(AppError::Conflict("continuation_limit_exceeded".into()));
            }
            state.continuations += 1;
        }
        state.closed = false;
        state.wait_kind = None;
        db.collection::<Document>(WORK)
            .update_one(
                doc! {"_id": &run.id},
                doc! {"$set": {"automation_v2": true, "at": date(state.deadline.min(now + continuation::backstop(0)))}, "$unset": {"admission_lease_until": ""}},
            )
            .session(&mut *session)
            .await?;
    }
    let mut set = doc! {
        "outcome": RunOutcome::Started.as_str(),
        "reason": null,
        "thread_id": thread,
        "turn_id": turn,
        "waiting_for": [],
    };
    if !claim.continuation {
        set.insert("trigger_generation", date(trigger.updated_at));
        set.insert("started_at", date(now));
        if let TriggerDelivery::Assistant {
            agent_id,
            deliver_to,
            confirmation_policy,
            ..
        } = &trigger.delivery
        {
            if trigger.source == TriggerSource::Webhook {
                set.insert(
                    "confirmation_policy",
                    bson::to_bson(confirmation_policy).map_err(|error| {
                        AppError::Internal(format!("Serialize confirmation policy: {error}"))
                    })?,
                );
            }
            set.insert("agent_id", agent_id);
            set.insert(
                "deliver_to",
                bson::to_bson(deliver_to).map_err(|error| {
                    AppError::Internal(format!("Serialize trigger delivery: {error}"))
                })?,
            );
        }
    }
    if let Some(coordinator) = coordinator.as_ref() {
        set.insert(
            "coordinator",
            bson::to_bson(coordinator)
                .map_err(|_| AppError::Internal("Encode coordinator state".into()))?,
        );
    }
    db.collection::<TriggerRun>(RUNS)
        .update_one(doc! { "_id": &run.id }, doc! { "$set": set })
        .session(session)
        .await?;
    Ok(coordinator.map(|_| {
        let mut work = continuation::context(&run, thread);
        if !claim.continuation
            && trigger.source == TriggerSource::Webhook
            && let TriggerDelivery::Assistant {
                confirmation_policy,
                ..
            } = trigger.delivery
        {
            work.confirmation_policy = Some(confirmation_policy);
        }
        work
    }))
}

/// Webhook data stays out of the owner-facing home context unless explicitly chosen.
pub fn default_thread_policy(
    source: TriggerSource,
    agent: &crate::models::assistant_agent::AssistantAgent,
) -> ThreadPolicy {
    if source == TriggerSource::Schedule && agent.is_nyxbot() {
        ThreadPolicy::Home
    } else {
        ThreadPolicy::Dedicated
    }
}

/// Choose and reserve the run thread transactionally, so competing/recovering
/// workers never create a second dedicated or per-run thread.
pub fn run_thread<'a>(
    db: &'a Database,
    keys: &'a std::sync::Arc<crate::crypto::aes::EncryptionKeys>,
    run: &'a TriggerRun,
    trigger: &'a Trigger,
) -> futures::future::BoxFuture<
    'a,
    AppResult<crate::models::assistant_conversation::AssistantConversation>,
> {
    // Thread creation and its authority transaction precede a full assistant
    // turn; do not embed their state in the scheduler's polling frame.
    Box::pin(run_thread_inner(db, keys, run, trigger))
}

async fn run_thread_inner(
    db: &Database,
    keys: &std::sync::Arc<crate::crypto::aes::EncryptionKeys>,
    run: &TriggerRun,
    trigger: &Trigger,
) -> AppResult<crate::models::assistant_conversation::AssistantConversation> {
    use crate::models::trigger_schedule::ThreadPolicy;
    let TriggerDelivery::Assistant {
        agent_id,
        thread_policy,
        ..
    } = &trigger.delivery
    else {
        return Err(AppError::TriggerDeliveryUnsupported);
    };
    let agent = super::assistant_team_service::agent(db, &trigger.user_id, agent_id).await?;
    let policy = thread_policy.unwrap_or_else(|| default_thread_policy(trigger.source, &agent));
    let home = if policy == ThreadPolicy::Home && run.org_specialist_owner_id.is_none() {
        Some(
            super::assistant_team_service::home_thread_for(db, keys, &trigger.user_id, &agent)
                .await?,
        )
    } else {
        None
    };
    let db = db.clone();
    let keys = keys.clone();
    let run = run.clone();
    let trigger = trigger.clone();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            transactions::transaction_result(
                run_thread_in_session(&db, &keys, &run, &trigger, &agent, home.as_ref(), session)
                    .await,
            )
        })
        .await
        .map_err(transactions::map_transaction_error)
}

pub(crate) async fn run_thread_in_session(
    db: &Database,
    keys: &std::sync::Arc<crate::crypto::aes::EncryptionKeys>,
    run: &TriggerRun,
    trigger: &Trigger,
    agent: &crate::models::assistant_agent::AssistantAgent,
    home: Option<&crate::models::assistant_conversation::AssistantConversation>,
    session: &mut ClientSession,
) -> AppResult<crate::models::assistant_conversation::AssistantConversation> {
    use crate::models::{
        assistant_conversation::{AssistantConversation, COLLECTION_NAME as THREADS},
        trigger_schedule::ThreadPolicy,
    };
    let TriggerDelivery::Assistant { thread_policy, .. } = &trigger.delivery else {
        return Err(AppError::TriggerDeliveryUnsupported);
    };
    let policy = thread_policy.unwrap_or_else(|| default_thread_policy(trigger.source, agent));
    let current = db
        .collection::<TriggerRun>(RUNS)
        .find_one(doc! { "_id": &run.id })
        .session(&mut *session)
        .await?
        .ok_or(AppError::TriggerDeliveryRecordNotFound)?;
    if current.member_use.org_use_revision != agent.org_use_revision
        || current.reason.as_deref() == Some("target_unavailable")
    {
        return Err(AppError::Forbidden("Specialist use access changed".into()));
    }
    if let Some(org) = &current.org_specialist_owner_id
        && super::org_agent_service::fence_member_use(
            db,
            session,
            &current.user_id,
            org,
            &agent.id,
            false,
        )
        .await?
            != current.member_use
    {
        return Err(AppError::Forbidden("Specialist use access changed".into()));
    }
    // This write serializes simultaneous first runs and fences edited targets.
    let current_trigger = db
        .collection::<Trigger>(TRIGGERS)
        .find_one_and_update(
            doc! { "_id": &trigger.id, "status": "active", "updated_at": date(trigger.updated_at) },
            doc! { "$inc": {"run_version":1} },
        )
        .session(&mut *session)
        .await?
        .ok_or(AppError::TriggerNotFound)?;
    let id = current.thread_id.as_ref().or_else(|| {
        (policy == ThreadPolicy::Dedicated)
            .then_some(current_trigger.schedule_state.dedicated_thread_id.as_ref())
            .flatten()
    });
    let existing = if let Some(id) = id {
        db.collection::<AssistantConversation>(THREADS)
            .find_one(doc! {
                "_id": id,
                "user_id": &run.user_id,
                "agent_id": &agent.id,
                "channel": null,
                "group_id": null,
            })
            .session(&mut *session)
            .await?
    } else {
        None
    };
    let row = if let Some(row) = existing.or_else(|| home.cloned()) {
        row
    } else if policy == ThreadPolicy::Home && current.org_specialist_owner_id.is_some() {
        super::assistant_team_service::member_home_in_session(
            db,
            keys,
            &run.user_id,
            agent,
            session,
        )
        .await?
    } else {
        super::assistant_team_service::create_automation_thread(
            db,
            keys,
            &run.user_id,
            agent,
            &trigger.label,
            session,
        )
        .await?
    };
    db.collection::<TriggerRun>(RUNS)
        .update_one(
            doc! { "_id": &run.id },
            doc! { "$set": {"thread_id":&row.id} },
        )
        .session(&mut *session)
        .await?;
    if policy == ThreadPolicy::Dedicated {
        db.collection::<Trigger>(TRIGGERS)
            .update_one(
                doc! { "_id": &trigger.id },
                doc! { "$set": {"schedule_state.dedicated_thread_id":&row.id} },
            )
            .session(&mut *session)
            .await?;
    }
    Ok(row)
}

pub async fn pause_target(db: &Database, trigger: &Trigger, reason: &str) -> AppResult<()> {
    let mut session = db.client().start_session().await?;
    let work_db = db.clone();
    let saved = trigger.clone();
    let saved_reason = reason.to_owned();
    let changed = session
        .start_transaction()
        .and_run2(async move |session| {
            let result: AppResult<_> = async {
                let modified =
                    pause_target_in_session(&work_db, &saved, &saved_reason, session).await?;
                Ok(modified)
            }
            .await;
            transactions::transaction_result(result)
        })
        .await
        .map_err(transactions::map_transaction_error)?;
    if changed {
        audit(
            db,
            &trigger.user_id,
            "trigger_paused",
            doc! { "trigger_id": &trigger.id, "reason": reason },
        )
        .await;
    }
    Ok(())
}

async fn pause_target_in_session(
    db: &Database,
    trigger: &Trigger,
    reason: &str,
    session: &mut ClientSession,
) -> AppResult<bool> {
    let modified = db
        .collection::<Trigger>(TRIGGERS)
        .update_one(
            doc! {"_id": &trigger.id, "status": "active", "updated_at": date(trigger.updated_at)},
            doc! {"$set": {"status": "disabled", "schedule_state.pause_reason": reason,
            "updated_at": date(Utc::now().max(trigger.updated_at + Duration::milliseconds(1)))}},
        )
        .session(&mut *session)
        .await?
        .modified_count
        == 1;
    if modified {
        db.collection::<Document>(WORK)
            .delete_one(doc! {"_id": format!("schedule:{}", trigger.id)})
            .session(session)
            .await?;
    }
    Ok(modified)
}

/// Offset only dispatch eligibility; occurrence identity and missed history use
/// the original UTC instant, including cron occurrences around DST transitions.
pub fn dispatch_offset(
    trigger: &str,
    spec: &crate::models::trigger_schedule::ScheduleSpec,
    at: DateTime<Utc>,
) -> AppResult<Duration> {
    use sha2::{Digest, Sha256};
    if matches!(
        spec.timing,
        crate::models::trigger_schedule::ScheduleKind::At { .. }
    ) {
        return Ok(Duration::zero());
    }
    let grace = compute::grace(spec, at)?;
    if grace < Duration::from_std(policy::DISPATCH_JITTER_MIN_GRACE).expect("bounded grace") {
        return Ok(Duration::zero());
    }
    let next_bound = compute::next(spec, at)?.map_or(
        Duration::from_std(policy::DISPATCH_JITTER_MAX).expect("bounded jitter"),
        |next| (next - at) / policy::DISPATCH_JITTER_WINDOW_DIVISOR,
    );
    let cap = Duration::from_std(policy::DISPATCH_JITTER_MAX)
        .expect("bounded jitter")
        .min(grace / policy::DISPATCH_JITTER_WINDOW_DIVISOR)
        .min(next_bound)
        .num_milliseconds()
        .max(0) as u64;
    let hash = Sha256::digest(trigger.as_bytes());
    let value = u64::from_be_bytes(hash[..8].try_into().expect("SHA256 prefix"));
    Ok(Duration::milliseconds((value % (cap + 1)) as i64))
}

pub fn failure_streak(
    previous: Option<&str>,
    count: u32,
    result: Option<&str>,
) -> (Option<String>, u32, bool) {
    match result {
        Some(
            code @ ("insufficient_credits" | "wallet_suspended" | "plan_entitlement_required"),
        ) => (Some(code.into()), 1, true),
        Some(code @ ("credential_invalid" | "model_unavailable" | "model_not_configured")) => {
            let count = if previous == Some(code) {
                count.saturating_add(1)
            } else {
                1
            };
            (
                Some(code.into()),
                count,
                count >= policy::PERSISTENT_FAILURE_PAUSE_THRESHOLD,
            )
        }
        _ => (None, 0, false),
    }
}

pub fn pause_notice(reason: &str, frontend: &str) -> String {
    use super::assistant_links::AssistantPage;
    let remedy = match reason {
        "insufficient_credits" => "Top up your credits in Billing & Usage",
        "wallet_suspended" => {
            "Contact support about your suspended wallet or review Billing & Usage"
        }
        "plan_entitlement_required" => {
            "Review your plan and service entitlement in Billing & Usage"
        }
        "credential_invalid" => "Check the assistant credential and reconnect if needed",
        "model_unavailable" | "model_not_configured" => {
            "Choose an available model in the assistant model selector"
        }
        _ => "Review the failed run in its thread",
    };
    let page = if matches!(
        reason,
        "insufficient_credits" | "wallet_suspended" | "plan_entitlement_required"
    ) {
        AssistantPage::Billing {
            tab: "overview",
            section: None,
        }
    } else {
        AssistantPage::NyxBotSettings { section: None }
    };
    format!(
        "Automation paused: {} {}: {}. After fixing it, open {} and select Resume. Missed runs will not be replayed.",
        super::assistant_nyxagent::TurnError::new(reason).message,
        remedy,
        page.url(frontend),
        AssistantPage::Automations {
            setup: None,
            agent: None,
        }
        .url(frontend)
    )
}

/// Run identity, authored generation, streak, pause, durable owner notice and
/// external delivery work commit together. Replays cannot increment the streak.
pub async fn terminal_result(
    db: &Database,
    run: &TriggerRun,
    result: Option<&str>,
    frontend: &str,
) -> AppResult<()> {
    if !matches!(run.outcome, RunOutcome::Started | RunOutcome::Waiting) {
        return Ok(());
    }
    let db = db.clone();
    let run = run.clone();
    let result = result.map(str::to_owned);
    let frontend = frontend.to_owned();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            let operation: AppResult<()> = async {
                db.collection::<Document>(RUNS).update_one(
                    doc! {"_id":&run.id,"user_id":&run.user_id,"turn_id":&run.turn_id,
                        "outcome":{"$in":["started","waiting"]},"execution_outcome":{"$exists":false}},
                    doc! {"$set":{"execution_outcome":if result.is_some() {"failed"} else {"completed"}}},
                ).session(&mut *session).await?;
                record_terminal_in_session(&db, session, &run, result.as_deref(), &frontend).await
            }.await;
            transactions::transaction_result(operation)
        })
        .await
        .map_err(transactions::map_transaction_error)
}

async fn record_terminal_in_session(
    db: &Database,
    session: &mut ClientSession,
    run: &TriggerRun,
    result: Option<&str>,
    frontend: &str,
) -> AppResult<()> {
    super::erasure_admission::fence_in_session(db, &run.user_id, session).await?;
    let Some(run) = db
        .collection::<TriggerRun>(RUNS)
        .find_one_and_update(
            doc! {"_id": &run.id, "outcome": run.outcome.as_str(), "turn_id": &run.turn_id,
            "terminal_result_recorded": {"$ne": true}},
            doc! {"$set": {"terminal_result_recorded": true}},
        )
        .session(&mut *session)
        .await?
    else {
        return Ok(());
    };
    let Some(generation) = run.trigger_generation else {
        return Ok(());
    };
    let Some(trigger) = db
        .collection::<Trigger>(TRIGGERS)
        .find_one(doc! {
            "_id": &run.trigger_id, "user_id": &run.user_id,
            "status": "active", "updated_at": date(generation),
        })
        .session(&mut *session)
        .await?
    else {
        return Ok(());
    };
    let (code, count, pause) = failure_streak(
        trigger.schedule_state.terminal_failure_code.as_deref(),
        trigger.schedule_state.terminal_failure_count,
        result,
    );
    db.collection::<Document>(TRIGGERS)
        .update_one(
            doc! {"_id": &trigger.id, "updated_at": date(generation)},
            doc! {"$set": {
                "schedule_state.terminal_failure_code": &code,
                "schedule_state.terminal_failure_count": i64::from(count),
            }},
        )
        .session(&mut *session)
        .await?;
    if !pause {
        return Ok(());
    }
    let reason = code.as_deref().expect("pause code");
    if !pause_target_in_session(db, &trigger, reason, session).await? {
        return Ok(());
    }
    let notice_id = Uuid::new_v4().to_string();
    let text = pause_notice(reason, frontend);
    if let Some(thread) = &run.thread_id {
        use crate::models::{
            assistant_conversation::{AssistantConversation, COLLECTION_NAME as CONVERSATIONS},
            assistant_message::{AssistantMessage, COLLECTION_NAME as MESSAGES},
        };
        let now = Utc::now();
        if let Some(conversation) = db
            .collection::<AssistantConversation>(CONVERSATIONS)
            .find_one_and_update(
                doc! {"_id": thread, "user_id": &run.user_id},
                doc! {"$inc": {"message_count": 1}, "$set": {"updated_at": date(now)}},
            )
            .return_document(ReturnDocument::After)
            .session(&mut *session)
            .await?
        {
            let message = AssistantMessage {
                supplemental_result_claims: Vec::new(),
                automation_work: None,
                execution_task: None,
                delegated_images: Default::default(),
                media_event_ids: Vec::new(),
                media_queue_notice_id: None,
                media_pending: None,
                media_bound: None,
                platform_delivery_recovery_queued: false,
                platform_reply: None,
                platform_origin: None,
                author: None,
                retry_claimed_by: None,
                activity_count: None,
                activity_total: 0,
                report_to: None,
                id: notice_id.clone(),
                conversation_id: thread.clone(),
                user_id: run.user_id.clone(),
                seq: conversation.message_count,
                turn_id: notice_id.clone(),
                role: "event".into(),
                text,
                status: "completed".into(),
                error_code: None,
                upstream_error_code: None,
                error_detail: None,
                turn_metadata: None,
                created_at: now,
                activities: vec![],
                attachments: vec![],
                origin: None,
                via: None,
                continuation_of: None,
                retry_of: None,
                specialist_id: None,
                steering: None,
                voice: None,
                execution_pending: false,
            };
            db.collection::<AssistantMessage>(MESSAGES)
                .insert_one(message)
                .session(&mut *session)
                .await?;
        }
    }
    db.collection::<Document>(WORK)
        .insert_one(doc! {
            "_id": &notice_id, "kind": "pause_notice", "trigger_id": &run.trigger_id,
            "run_id": &run.id, "user_id": &run.user_id, "reason": reason,
            "at": date(Utc::now()), "fence": "", "external_claimed": false,
        })
        .session(&mut *session)
        .await?;
    Box::pin(
        super::assistant_notification_service::record_run_paused_in_session(
            db, session, &run, &notice_id, reason,
        ),
    )
    .await?;
    Ok(())
}
