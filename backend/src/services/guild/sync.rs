//! One durable slot per agent and workspace. A MongoDB change stream wakes the worker.
//! The local sweep also recovers abandoned leases. No Guild status polling.
#[cfg(test)]
pub(super) mod tests;

use crate::services::job_health::mongo::DbJob;
use std::{sync::Arc, time::Duration};

use chrono::Utc;
use futures::{StreamExt, TryStreamExt};
use guild_client::contract::ids::WorkspaceId;
use mongodb::{
    ClientSession, Database,
    bson::{self, doc},
    options::ReturnDocument,
};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::{
    AppState,
    errors::AppResult,
    models::{
        assistant_agent,
        guild_share::{COLLECTION_NAME, Share, Status},
    },
    services::transaction_service,
};

use super::{
    card::{self, Card},
    directory::{Directory, DirectoryError, RegistrationState, Unavailable},
    limits, registration,
};

fn dirty() -> bson::Document {
    doc! {"$inc":{"sync_revision":1_i64}, "$set":{"status":"pending"},
    "$currentDate":{"due_at":true,"updated_at":true}}
}

/// Invalidate in the receipt transaction. A delayed event can only request
/// a fresh directory check, never restore authority from its payload.
pub(super) async fn workspace_changed(
    db: &Database,
    tx: &mut ClientSession,
    runtime: &str,
    workspace: &str,
) -> AppResult<()> {
    db.collection::<Share>(COLLECTION_NAME)
        .update_many(
            doc! {"runtime_id":runtime,"workspace_id":workspace,
            "$or":[{"desired":true},{"may_be_live":true}]},
            dirty(),
        )
        .session(tx)
        .await?;
    Ok(())
}

/// The workspace archived this agent, for example with its owner's
/// membership. Like every event, this only asks for a fresh check.
pub(super) async fn agent_archived(
    db: &Database,
    tx: &mut ClientSession,
    runtime: &str,
    workspace: &str,
    agent: &str,
) -> AppResult<()> {
    db.collection::<Share>(COLLECTION_NAME)
        .update_many(
            doc! {"runtime_id":runtime,"workspace_id":workspace,"agent_id":agent,"may_be_live":true},
            dirty(),
        )
        .session(tx)
        .await?;
    Ok(())
}

/// Register again without suspending the share meanwhile.
fn again() -> bson::Document {
    doc! {"$currentDate":{"due_at":true}, "$inc":{"sync_revision":1_i64}}
}

pub(crate) async fn replay(db: &Database, runtime: &str) -> AppResult<()> {
    db.collection::<Share>(COLLECTION_NAME)
        .update_many(
            doc! {"runtime_id":runtime,"$or":[{"desired":true},{"may_be_live":true}]},
            again(),
        )
        .await?;
    Ok(())
}

/// Guild reports a new coordinator only to a runtime that reads the whole
/// workspace. Ask for the registration that refreshes the local hint. The
/// appointment stands even if this fails, and a restart catches up.
pub(crate) async fn coordinator_changed(state: &AppState, workspace: &str) {
    let Some(config) = &state.guild else { return };
    let marked = state
        .db
        .collection::<Share>(COLLECTION_NAME)
        .update_many(
            doc! {"runtime_id":&config.runtime_id,"workspace_id":workspace,
            "organization":null,"desired":true},
            again(),
        )
        .await;
    if marked.is_err() {
        tracing::warn!("Workspace coordinator hint deferred");
    }
}

async fn claim(db: &Database, runtime: &str) -> AppResult<Option<Share>> {
    let time = bson::DateTime::now();
    Ok(db
        .collection(COLLECTION_NAME)
        .find_one_and_update(
            doc! {"runtime_id":runtime,"due_at":{"$lte":time},
            "$expr":{"$lte":[{"$ifNull":["$lease_until",null]},"$$NOW"]}},
            vec![doc! {"$set":{"lease_id":Uuid::new_v4().to_string(),
            "lease_until":{"$add":["$$NOW",limits::SYNC_LEASE.num_milliseconds()]}}}],
        )
        .sort(doc! {"due_at":1})
        .return_document(ReturnDocument::After)
        .await?)
}

fn fence(row: &Share) -> bson::Document {
    doc! {"_id":&row.id,"lease_id":&row.lease_id,"generation":row.generation,
    "sync_revision":row.sync_revision,"$expr":{"$gt":["$lease_until","$$NOW"]}}
}

struct Outcome {
    coordinates: bool,
    status: Status,
    remote_id: Option<String>,
    handle_hash: Option<String>,
    live: bool,
    ended: bool,
}

fn handle_hash(name: Option<&str>) -> Option<String> {
    name.map(|name| hex::encode(Sha256::digest(name.as_bytes())))
}

fn card_hash(card: Option<&Card>, values: bool, open_goals: u32) -> Option<String> {
    let card = card?;
    // Reconcile existing shares when fleet support changes, even without an edit.
    if values || open_goals == limits::OPEN_GOALS_PER_AGENT {
        let mut profile = serde_json::json!({"card":card,"expected_values":values});
        if open_goals == limits::OPEN_GOALS_PER_AGENT {
            profile["max_concurrent_runs"] = open_goals.into();
        }
        return Some(crate::services::assistant_continuation::canonical_digest(
            &profile,
        ));
    }
    // Preserve the existing digest on unchanged, private shares.
    if card.description == card::DEFAULT_DESCRIPTION
        && card.model.is_none()
        && card.skills.is_empty()
    {
        return handle_hash(Some(&card.name));
    }
    Some(crate::services::assistant_continuation::canonical_digest(
        &serde_json::json!(card),
    ))
}

async fn local_card(db: &Database, row: &Share) -> AppResult<Option<Card>> {
    if row.organization.is_some() {
        use super::organization::{self, Publication};
        let agent = match Box::pin(organization::publication(db, row)).await? {
            Publication::Available(current) => current.agent,
            Publication::Deferred if row.may_be_live => {
                return Err(crate::errors::AppError::SecurityReadinessUnavailable);
            }
            Publication::Confirmation => {
                organization::confirmation(db, row).await?;
                return Ok(None);
            }
            _ => return Ok(None),
        };
        return card::load(db, row, agent.name).await;
    }
    if !row.desired || !registration::enabled(db, &row.user_id).await? {
        return Ok(None);
    }
    let Some(agent) = registration::agent(db, &row.user_id, &row.agent_id).await? else {
        return Ok(None);
    };
    card::load(db, row, agent.name).await
}

async fn reconcile(state: &AppState, row: &Share) -> Result<Outcome, DirectoryError> {
    let db = transaction_service::durable_database(&state.db);
    if row
        .pending_request
        .as_ref()
        .is_some_and(|r| r.deadline <= bson::DateTime::now())
    {
        return Err(DirectoryError::Refused);
    }
    let card = local_card(&db, row).await.map_err(|_| Unavailable)?;
    let values = registration::capability_ready(&db, super::VALUES_READINESS)
        .await
        .map_err(|_| Unavailable)?;
    let open_goals = registration::open_goals(&db)
        .await
        .map_err(|_| Unavailable)?;
    let mut inactive = Outcome {
        coordinates: false,
        status: if row.desired {
            Status::Paused
        } else {
            Status::Archived
        },
        remote_id: row.remote_id.clone(),
        handle_hash: card_hash(card.as_ref(), values, open_goals),
        live: false,
        ended: false,
    };
    if card.is_none() && !row.may_be_live {
        return Ok(inactive);
    }
    if card.is_some() {
        inactive.status = Status::Blocked;
    }
    if !row.may_be_live && row.ended_generation == Some(row.generation) {
        return Ok(inactive);
    }
    let directory = Directory::connect(state).await?;
    let workspace = WorkspaceId::try_from(row.workspace_id.clone()).map_err(|_| Unavailable)?;
    // Returning members keep their identity and the archived registration.
    // Another PUT would restore the agent without its owner's review.
    let registration = if row.desired {
        directory.registration_state(row, &workspace).await?
    } else {
        RegistrationState::Other
    };
    if matches!(registration, RegistrationState::Ended) {
        if row.organization.is_some() {
            super::organization::confirmation(&db, row)
                .await
                .map_err(|_| Unavailable)?;
        }
        inactive.ended = true;
        return Ok(inactive);
    }
    let binding = directory.reconcile_binding(workspace, row).await?;
    // A restored runtime must not republish an organization specialist
    // on the old decision. A failed read or a temporary stop is not a leave.
    if row.desired
        && row.organization.is_some()
        && binding
            .as_ref()
            .is_none_or(|b| !b.matches(row) || (!b.stopped && !b.publish))
    {
        super::organization::confirmation(&db, row)
            .await
            .map_err(|_| Unavailable)?;
    }
    let Some(binding) = binding else {
        return Ok(inactive);
    };
    if !binding.matches(row) {
        // A missed leave can leave a cleanup duty against a former member.
        // DELETE targets only this runtime's external agent. Never PUT a
        // new member on the strength of the previous member's consent.
        if row.pending_request.is_some() {
            return Ok(inactive);
        }
        if !row.desired || row.organization.is_some() {
            if db
                .collection::<Share>(COLLECTION_NAME)
                .update_one(
                    fence(row),
                    doc! {"$set":{"observed_generation":null,"observed_publication":null}},
                )
                .await
                .map_err(|_| Unavailable)?
                .matched_count
                != 1
            {
                return Err(Unavailable);
            }
            directory.archive(row, &binding).await?;
            return Ok(inactive);
        }
        return Err(Unavailable);
    }
    let publish = card.is_some() && binding.publish;
    if !publish && !row.may_be_live {
        return Ok(inactive);
    }
    if !binding.manage {
        return Err(Unavailable);
    }

    // Preserve the cleanup duty. A removal suspends this registration until
    // an admin restores it. Revoking local consent must still reach the runtime.
    if publish && matches!(registration, RegistrationState::Removed) {
        inactive.status = Status::Disabled;
        inactive.live = true;
        return Ok(inactive);
    }
    if binding.stopped && publish {
        // Leave the last accepted registration intact and retry after resume.
        return Err(Unavailable);
    }

    // Mark even the first attempt before sending. A timeout, crash or
    // revocation between this write and the reply leaves a cleanup duty.
    if publish && local_card(&db, row).await.map_err(|_| Unavailable)? != card {
        return Err(Unavailable);
    }
    // Our own unconfirmed archive must not look like the workspace's.
    let mut attempt = doc! {"may_be_live":true};
    if !(publish && row.may_be_live) {
        attempt.insert("observed_generation", bson::Bson::Null);
        if row.organization.is_some() {
            attempt.insert("observed_publication", bson::Bson::Null);
        }
    }
    if db
        .collection::<Share>(COLLECTION_NAME)
        .update_one(fence(row), doc! {"$set":attempt})
        .await
        .map_err(|_| Unavailable)?
        .matched_count
        != 1
    {
        return Err(Unavailable);
    }
    if binding.stopped || binding.archive_only || (!publish && row.organization.is_some()) {
        directory.archive(row, &binding).await?;
        return Ok(inactive);
    }
    // Never emit a name-only skill or model on the strength of an earlier
    // consent check. A retry may run against a different serving fleet.
    if publish
        && card
            .as_ref()
            .is_some_and(|c| c.model.is_some() || !c.skills.is_empty())
        && !registration::capability_ready(&db, super::CARD_READINESS)
            .await
            .map_err(|_| Unavailable)?
    {
        return Err(Unavailable);
    }
    if publish
        && values
        && !registration::capability_ready(&db, super::VALUES_READINESS)
            .await
            .map_err(|_| Unavailable)?
    {
        return Err(Unavailable);
    }
    if open_goals == limits::OPEN_GOALS_PER_AGENT
        && !registration::capability_ready(&db, super::OPEN_GOALS_READINESS)
            .await
            .map_err(|_| Unavailable)?
    {
        return Err(Unavailable);
    }
    let (remote, registered, enabled) = directory
        .put(
            row,
            &binding,
            if publish { card.as_ref() } else { None },
            values,
            open_goals,
        )
        .await?;
    if !publish {
        inactive.remote_id = Some(remote);
        return Ok(inactive);
    }
    Ok(Outcome {
        coordinates: binding
            .info
            .coordinator
            .as_ref()
            .is_some_and(|id| id.as_str() == remote),
        status: if local_card(&db, row).await.map_err(|_| Unavailable)? != card {
            Status::Pending
        } else if enabled && registered == guild_client::contract::runtime::AgentState::Active {
            Status::Active
        } else {
            Status::Disabled
        },
        remote_id: Some(remote),
        handle_hash: inactive.handle_hash,
        live: true,
        ended: false,
    })
}

async fn settle(
    state: &AppState,
    db: &Database,
    row: &Share,
    result: Result<Outcome, DirectoryError>,
) -> AppResult<()> {
    let mut set = doc! {"lease_id":null, "lease_until":null, "due_at":null};
    let mut coordinates = None;
    let retry_at = bson::DateTime::from_chrono(Utc::now() + limits::SYNC_RETRY);
    let decision = match &result {
        Ok(outcome) if outcome.status != Status::Pending => Some(outcome.status == Status::Active),
        Err(DirectoryError::Refused) => Some(false),
        _ => None,
    };
    match result {
        Ok(outcome) => {
            if row.organization.is_none() && outcome.status != Status::Pending {
                coordinates = Some(
                    outcome.coordinates
                        && outcome.status == Status::Active
                        && row.tools != crate::models::guild_share::Tools::Off,
                );
            }
            set.insert(
                "status",
                bson::to_bson(&outcome.status).expect("unit variant"),
            );
            set.insert("may_be_live", outcome.live);
            set.insert("remote_id", outcome.remote_id);
            set.insert("handle_hash", outcome.handle_hash);
            if let Some(consent) = &row.organization {
                set.insert(
                    "observed_publication",
                    if outcome.live {
                        consent.publication_id.as_deref()
                    } else {
                        None
                    },
                );
            }
            if outcome.ended {
                set.insert("ended_generation", row.generation);
            }
            if outcome.status == Status::Pending {
                set.insert("due_at", bson::DateTime::now());
            } else {
                set.insert("observed_generation", row.generation);
            }
        }
        Err(_) => {
            set.insert("status", "retrying");
            set.insert("due_at", retry_at);
        }
    }
    let shares = db.collection::<Share>(COLLECTION_NAME);
    let written = if row.pending_request.is_some()
        && let Some(active) = decision
    {
        Box::pin(
            crate::services::assistant_workspaces::setup::requests::sharing::settle(
                state,
                row,
                fence(row),
                set,
                active,
                retry_at,
            ),
        )
        .await?
    } else if row.organization.is_none() && set.contains_key("ended_generation") {
        let update = doc! {"$set":set,"$currentDate":{"updated_at":true}};
        transaction_service::run_db_only(
            db,
            &(db, row, fence(row), update),
            |tx, (db, row, fence, update)| {
                Box::pin(registration::settle_in_session(db, tx, row, fence, update))
            },
        )
        .await?
    } else {
        shares
            .update_one(
                fence(row),
                doc! {"$set":set,"$currentDate":{"updated_at":true}},
            )
            .await?
            .matched_count
            == 1
    };
    if written && let Some(appointed) = coordinates {
        registration::coordinator_hint(
            db,
            &row.user_id,
            &row.agent_id,
            &row.workspace_id,
            appointed,
        )
        .await?;
    }
    if !written {
        // A newer choice won. Release only our own slot and keep the
        // pre-send obligation. The next claim compensates immediately.
        shares
            .update_one(
                doc! {"_id":&row.id,"lease_id":&row.lease_id},
                doc! {"$set":{"lease_id":null,"lease_until":null},"$currentDate":{"due_at":true}},
            )
            .await?;
    }
    Ok(())
}

pub(super) async fn one(state: &AppState, runtime: &str) -> AppResult<bool> {
    let db = transaction_service::durable_database(&state.db);
    let Some(row) = claim(&db, runtime).await? else {
        return Ok(false);
    };
    let result = tokio::time::timeout(limits::DIRECTORY_TIMEOUT, reconcile(state, &row))
        .await
        .unwrap_or(Err(Unavailable));
    if result.is_err() {
        tracing::warn!("Guild registration deferred");
    }
    settle(state, &db, &row, result).await?;
    Ok(true)
}

// Re-evaluate personal overrides and membership locally, including changes
// made while a stream was unavailable. A stable decision sends nothing.
async fn check_local(db: &Database, runtime: &str) -> AppResult<()> {
    let values = registration::capability_ready(db, super::VALUES_READINESS).await?;
    let open_goals = registration::open_goals(db).await?;
    let shares = db.collection::<Share>(COLLECTION_NAME);
    let mut after = String::new();
    loop {
        let rows: Vec<_> = shares
            .find(doc! {"runtime_id":runtime,"desired":true,
            "due_at":null,"_id":{"$gt":&after}})
            .sort(doc! {"_id":1})
            .limit(limits::ELIGIBILITY_BATCH)
            .await?
            .try_collect()
            .await?;
        let Some(last) = rows.last() else { break };
        after.clone_from(&last.id);
        let names = registration::eligible_names(db, &rows).await?;
        let mut changes = Vec::new();
        for row in &rows {
            let card = match names
                .get(&(row.user_id.clone(), row.agent_id.clone()))
                .cloned()
            {
                Some(name) => card::load(db, row, name).await?,
                None if row.organization.is_some() => match local_card(db, row).await {
                    Ok(card) => card,
                    Err(crate::errors::AppError::SecurityReadinessUnavailable) => continue,
                    Err(e) => return Err(e),
                },
                None => None,
            };
            if row.handle_hash != card_hash(card.as_ref(), values, open_goals) {
                changes.push(doc!{"_id":&row.id,"generation":row.generation,"sync_revision":row.sync_revision});
            }
        }
        if !changes.is_empty() {
            shares
                .update_many(doc! {"$or":changes,"due_at":null,"desired":true}, dirty())
                .await?;
        }
        if rows.len() < limits::ELIGIBILITY_BATCH as usize {
            break;
        }
    }
    Ok(())
}

async fn eligibility(state: &AppState, runtime: &str) -> AppResult<()> {
    use crate::services::coordination_service::{LeaseStore, cluster_lease_runtime};
    let lease = cluster_lease_runtime();
    let name = format!("guild-eligibility:{runtime}");
    let Some(token) = lease
        .acquire_background(&state.db, &name, &state.shutdown)
        .await?
    else {
        return Ok(());
    };
    // Retain leadership across ticks so staggered replicas cannot each scan
    // once a minute. Renewal failure cancels even a partially read page.
    let scan = async {
        let mut connections = tokio::time::interval(Duration::from_secs(3600));
        connections.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut local = tokio::time::interval(limits::ELIGIBILITY_INTERVAL);
        local.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                ()=state.shutdown.intake_stopped()=>break,
                _=connections.tick()=>{
                    if !state.pools.locally_stalled() &&
                       !matches!(tokio::time::timeout(limits::DIRECTORY_TIMEOUT, Directory::resume_suspended(state)).await,Ok(Ok(()))) {
                        tracing::warn!("Workspace connection check deferred");
                    }
                    continue;
                }
                _=local.tick()=>{}
            }
            if check_local(&state.db, runtime).await.is_err() {
                tracing::warn!("Guild registration eligibility check deferred");
            }
        }
    };
    lease.run_while_renewed(&state.db, &token, scan).await;
    LeaseStore::release(&state.db, &token).await?;
    Ok(())
}

async fn warn_unconfigured(db: Database) {
    match db
        .collection::<Share>(COLLECTION_NAME)
        .count_documents(doc! {"may_be_live":true})
        .await
    {
        Ok(0) => {}
        Ok(count) => tracing::warn!(
            count,
            "Guild configuration absent with outstanding shares. Account erasure awaits withdrawal"
        ),
        Err(_) => tracing::warn!("Guild outstanding share count unavailable"),
    }
}

// A private edit must not republish or temporarily suspend a healthy
// registration. Compare the same public fields as the recovery sweep.
pub(super) async fn agent_changed(db: &Database, id: &str) -> AppResult<()> {
    let values = registration::capability_ready(db, super::VALUES_READINESS).await?;
    let open_goals = registration::open_goals(db).await?;
    let shares = db.collection::<Share>(COLLECTION_NAME);
    let mut rows = shares
        .find(doc! {"agent_id":id, "desired":true, "due_at":null})
        .await?;
    while let Some(row) = rows.try_next().await? {
        let card = local_card(db, &row).await?;
        if row.handle_hash != card_hash(card.as_ref(), values, open_goals) {
            shares
            .update_one(
                doc! {"_id":&row.id, "generation":row.generation, "sync_revision":row.sync_revision,
                "desired":true, "due_at":null},
                dirty(),
            )
            .await?;
        }
    }
    Ok(())
}

async fn listen(db: &Database, wake: &Notify) -> AppResult<()> {
    let mut stream = db.watch().pipeline([
        doc! {"$match":{"$or":[
            {"ns.coll":COLLECTION_NAME, "operationType":{"$in":["replace","insert"]}},
            {"ns.coll":COLLECTION_NAME, "updateDescription.updatedFields.due_at":{"$type":"date"}},
            {"ns.coll":assistant_agent::COLLECTION_NAME, "$or":[
                {"updateDescription.updatedFields.name":{"$exists":true}},
                {"updateDescription.updatedFields.model":{"$exists":true}},
                {"updateDescription.updatedFields.model_choice":{"$exists":true}},
                {"updateDescription.updatedFields.skills_revision":{"$exists":true}}
            ]}
        ]}},
        doc! {"$project":{"ns":1,"operationType":1,"documentKey":1}},
    ]).await?;
    while let Some(change) = stream.next().await {
        let change = change?;
        if change.ns.as_ref().and_then(|ns| ns.coll.as_deref())
            == Some(assistant_agent::COLLECTION_NAME)
            && let Some(id) = change
                .document_key
                .as_ref()
                .and_then(|key| key.get_str("_id").ok())
        {
            agent_changed(db, id).await?;
        }
        wake.notify_one();
    }
    Ok(())
}

pub(crate) fn spawn(state: AppState, engine: Arc<dyn super::worker::Engine>) {
    if let Some(config) = &state.guild {
        super::organization::configure(&config.runtime_id);
        let _ = super::organization::model::RATE_TTL.set(state.config.billing_rate_cache_ttl_secs);
    }
    super::worker::spawn(state.clone(), engine);
    let Some(config) = &state.guild else {
        state
            .shutdown
            .spawn_recurring(DbJob::WorkspaceSync, warn_unconfigured(state.db.clone()));
        return;
    };
    let runtime = config.runtime_id.clone();
    let wake = Arc::new(Notify::new());
    let listener = wake.clone();
    let db = state.db.clone();
    let shutdown = state.shutdown.clone();
    state.shutdown.spawn_recurring(DbJob::WorkspaceListener, async move {
        loop {
            tokio::select! {
                () = shutdown.intake_stopped() => return,
                _ = listen(&db,&listener) => tracing::warn!("Guild registration listener restarting"),
            }
            tokio::select! {
                () = shutdown.intake_stopped() => return,
                () = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
        }
    });
    // Never let eligibility scans or a startup diagnostic delay revocation.
    let checks = state.clone();
    let shutdown = state.shutdown.clone();
    shutdown.spawn_recurring(DbJob::WorkspaceEligibility, async move {
        loop {
            let Some(config) = &checks.guild else { return };
            tokio::select! {
                () = checks.shutdown.intake_stopped() => return,
                result = eligibility(&checks, &config.runtime_id) => if result.is_err() {
                    tracing::warn!("Workspace registration eligibility check deferred");
                }
            }
            tokio::select! {
                () = checks.shutdown.intake_stopped() => return,
                () = tokio::time::sleep(limits::ELIGIBILITY_INTERVAL) => {}
            }
        }
    });
    shutdown.spawn_recurring(DbJob::WorkspaceSync, async move {
        let mut sweep = tokio::time::interval(limits::SYNC_SWEEP);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut startup = true;
        loop {
            tokio::select! {
                () = state.shutdown.intake_stopped() => return,
                _ = sweep.tick() => {
                    if startup {
                        startup = replay(&state.db,&runtime).await.is_err();
                        if startup {tracing::warn!("Guild registration replay deferred");}
                    }
                }
                () = wake.notified() => {}
            }
            while !state.shutdown.is_draining() {
                match Box::pin(one(&state, &runtime)).await {
                    Ok(true) => continue,
                    Ok(false) => break,
                    Err(_) => {
                        tracing::warn!("Guild registration sync deferred");
                        break;
                    }
                }
            }
        }
    });
}
