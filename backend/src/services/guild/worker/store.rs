use super::super::capacity::{self, Budget, Wait};
use super::*;
use crate::models::assistant_agent;
use crate::services::{erasure_admission, transaction_service};
use futures::TryStreamExt;
use mongodb::{
    IndexModel,
    options::{IndexOptions, ReturnDocument},
};

pub(crate) async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    authorization::reviews::ensure_indexes(db).await?;
    let index = |keys| IndexModel::builder().keys(keys).build();
    let unique = |keys, partial| {
        IndexModel::builder()
            .keys(keys)
            .options(
                IndexOptions::builder()
                    .unique(true)
                    .partial_filter_expression(partial)
                    .build(),
            )
            .build()
    };
    jobs(db)
        .create_indexes([
            capacity::wait_index(),
            IndexModel::builder()
                .keys(doc! {"workspace_id":1,"runtime_id":1,"remote_id":1,"item":1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(
                            doc! {"phase":"waiting","owner_kind":"organization"},
                        )
                        .build(),
                )
                .build(),
            super::super::credit::index(),
            index(doc! {"user_id":1,"_id":1}),
            index(doc! {"runtime_id":1,"due_at":1}),
            IndexModel::builder()
                .keys(doc! {"runtime_id":1,"synthesis_due_at":1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(doc! {"synthesis_due_at":{"$type":"date"}})
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! {"runtime_id":1,"resume_due_at":1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(doc! {"resume_due_at":{"$type":"date"}})
                        .build(),
                )
                .build(),
            index(doc! {"user_id":1,"admitted_at":1}),
            index(doc! {"user_id":1,"workspace_id":1,"root":1,"admitted_at":1}),
            index(doc! {"user_id":1,"active":1}),
            index(doc! {"user_id":1,"runtime_id":1,"phase":1,"created_at":1,"sequence":1,"_id":1}),
            index(doc! {"user_id":1,"workspace_id":1,"sent_at":-1}),
            unique(
                doc! {"workspace_id":1,"item":1,"offer":1,"remote_id":1},
                None,
            ),
            unique(doc! {"workspace_id":1,"item":1}, Some(doc! {"active":true})),
            unique(doc! {"agent_id":1,"parked":1}, Some(doc! {"active":true})),
            unique(
                doc! {"workspace_id":1,"run_id":1},
                Some(doc! {"run_id":{"$type":"string"}}),
            ),
            IndexModel::builder()
                .keys(doc! {"expires_at":1})
                .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
                .build(),
        ])
        .await?;
    Ok(())
}

pub(super) fn jobs(db: &Database) -> mongodb::Collection<Run> {
    db.collection(COLLECTION_NAME)
}

fn leaders(owner: &str) -> Document {
    doc! {"user_id":owner,"$or":[{"kind":"nyxbot"},{"coordinator_workspaces.0":{"$exists":true}}]}
}

// A lead's turns need distinct keys in the active (agent_id, parked) index.
// Bare row IDs are reserved for waits between turns.
const TURN_PREFIX: &str = "turn:";

fn turn_marker(row: &Run) -> String {
    format!("{TURN_PREFIX}{}", row.id)
}

// The appointment can end while goals run. Their markers still hold the
// single turn of an ordinary specialist.
fn holds_turn() -> Vec<Document> {
    vec![
        doc! {"parked":{"$exists":false}},
        doc! {"parked":{"$regex":format!("^{TURN_PREFIX}")}},
    ]
}

pub(in crate::services::guild) async fn leads(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    owner: &str,
    agent: &str,
) -> AppResult<bool> {
    let mut filter = leaders(owner);
    filter.insert("_id", agent);
    Ok(db
        .collection::<Document>(assistant_agent::COLLECTION_NAME)
        .find_one(filter)
        .projection(doc! {"_id":1})
        .session(tx)
        .await?
        .is_some())
}

async fn allow_another_goal(db: &Database, row: &Run) -> AppResult<bool> {
    if row.phase != "offered"
        || db
            .collection::<Document>(COLLECTION_NAME)
            .find_one(doc! {"agent_id":&row.agent_id,"active":true})
            .projection(doc! {"_id":1})
            .await?
            .is_none()
        || !registration::capability_ready(db, super::super::OPEN_GOALS_READINESS).await?
    {
        return Ok(false);
    }
    let db = transaction_service::durable_database(db);
    let runs = jobs(&db);
    let mut indexes = runs.list_indexes().await?;
    let mut compound = false;
    let mut legacy = false;
    while let Some(index) = indexes.try_next().await? {
        let options = index.options.unwrap_or_default();
        if options.unique == Some(true)
            && options.partial_filter_expression == Some(doc! {"active":true})
        {
            compound |= index.keys.iter().eq(doc! {"agent_id":1,"parked":1}.iter());
            legacy |=
                options.name.as_deref() == Some("agent_id_1") && index.keys == doc! {"agent_id":1};
        }
    }
    if !compound {
        return Ok(false);
    }
    if !legacy {
        return Ok(true);
    }

    // Older replicas neither parked a settled goal nor cleared the marker
    // on admission. Repair both while the old index still excludes peers.
    runs.update_many(
        doc! {"active":true,"phase":"settled","has_children":true,"reason":null,"parked":{"$exists":false}},
        vec![doc! {"$set":{"parked":"$_id"}}],
    )
    .await?;
    runs.update_many(
        doc! {"active":true,"parked":{"$exists":true},"$nor":[{"phase":"settled","has_children":true}],
        "$expr":{"$ne":["$parked",{"$concat":[TURN_PREFIX,"$_id"]}]}},
        doc! {"$unset":{"parked":1}},
    )
    .await?;
    if !registration::capability_ready(&db, super::super::OPEN_GOALS_READINESS).await? {
        return Ok(false);
    }
    if let Err(error) = runs.drop_index("agent_id_1").await
        && !matches!(error.kind.as_ref(), mongodb::error::ErrorKind::Command(e) if e.code == 27)
    {
        return Err(error.into());
    }
    Ok(true)
}

// Older workers would permanently fail round 2 or a large batch. Route
// parents by a separate date in the same lease update. Use the stored
// phase because a lease renewal can race either turn transition.
pub(in crate::services::guild) fn schedule() -> Document {
    let synthesis = doc! {"$and":[{"$not":["$reason"]},
    {"$in":["$phase",["running","settled"]]},
    {"$or":["$has_children",{"$gte":["$round",2]}]}]};
    doc! {"$set":{
        "synthesis_due_at":{"$cond":[&synthesis,"$due_at","$$REMOVE"]},
        "due_at":{"$cond":[&synthesis,null,"$due_at"]}
    }}
}

#[cfg(test)]
pub(super) async fn acquire(db: &Database, runtime: &str) -> AppResult<Option<Run>> {
    take(db, runtime, false).await
}

pub(super) async fn take(
    db: &Database,
    runtime: &str,
    parents_only: bool,
) -> AppResult<Option<Run>> {
    // Older workers never acquire this queue. The finish transaction
    // frees capacity and records the obligation on the same receipt.
    if !parents_only && let Some(job)=jobs(db).find_one_and_update(
        doc!{"runtime_id":runtime,"phase":"ended","resume_due_at":{"$type":"date","$lte":DateTime::now()}},
        vec![doc!{"$set":{"epoch":{"$add":["$epoch",1_i64]},"resume_due_at":{"$add":["$$NOW",limits::LOCAL_LEASE_MS]}}}])
        .sort(doc!{"resume_due_at":1}).return_document(ReturnDocument::After).await? {
        return Ok(Some(job));
    }
    for field in ["synthesis_due_at", "due_at"] {
        let mut filter = doc! {"runtime_id":runtime,
        "$expr":{"$lte":[{"$ifNull":["$lease_until",null]},"$$NOW"]}};
        if parents_only {
            filter.extend(doc!{"phase":"settled","active":true,"reason":null,
                "$or":[{"has_children":true},{"finish_attempt":{"$gt":0},"owner_kind":{"$ne":"organization"},"sealed":null}]});
        }
        filter.insert(field, doc! {"$type":"date","$lte":DateTime::now()});
        if field == "synthesis_due_at" {
            filter.insert("active", true);
        }
        if let Some(job) = jobs(db)
            .find_one_and_update(
                filter,
                vec![
                    doc! {"$set":{"epoch":{"$add":["$epoch",1_i64]},
                    "lease_until":{"$add":["$$NOW",limits::LOCAL_LEASE_MS]},
                    "due_at":{"$add":["$$NOW",limits::LOCAL_LEASE_MS]}}},
                    schedule(),
                ],
            )
            .sort(doc! {field:1})
            .return_document(ReturnDocument::After)
            .await?
        {
            return Ok(Some(job));
        }
    }
    Ok(None)
}

// A personal save can move the same live lease. Only renewal and a
// fresh read can follow it. Writes still check the exact generation.
pub(super) fn lease(row: &Run) -> Document {
    let mut filter = local(row);
    if row.owner_kind.is_person() {
        filter.remove("generation");
        filter.insert("$or",vec![
            doc!{"generation":row.generation},
            doc!{"generation":{"$gt":row.generation},"record_generation":{"$lte":row.generation},"owner_kind":{"$ne":"organization"}}
        ]);
    }
    filter
}
pub(super) async fn owned(db: &Database, row: &Run) -> AppResult<Run> {
    jobs(db).find_one(lease(row)).await?.ok_or_else(invalid)
}

pub(super) fn local(row: &Run) -> Document {
    doc! {"_id":&row.id,"generation":row.generation,"epoch":row.epoch,
    "$expr":{"$gt":["$lease_until","$$NOW"]}}
}

pub(in crate::services::guild) fn live(id: &str, epoch: i64, generation: i64) -> Document {
    leased(id, epoch, generation, true)
}

fn leased(id: &str, epoch: i64, generation: i64, timed: bool) -> Document {
    let mut fences = vec![
        doc! {"$gt":["$lease_until","$$NOW"]},
        doc! {"$gt":["$remote_until","$$NOW"]},
    ];
    if timed {
        fences.push(before_deadline());
    }
    doc! {"_id":id,"epoch":epoch,"generation":generation,"active":true,"revoked":{"$ne":true},"reason":null,
    "$expr":{"$and":fences}}
}

// This fence only seals a finished result. It never admits another turn or tool.
pub(super) fn delivery(row: &Run) -> Document {
    if completed_organization_turn(row) {
        let mut filter = leased(&row.id, row.epoch, row.generation, false);
        filter.extend(
            doc! {"owner_kind":"organization","has_children":{"$ne":true},"phase":"settled"},
        );
        filter
    } else {
        live(&row.id, row.epoch, row.generation)
    }
}

// The first wait can precede an open-parts refusal, including at upgrade.
pub(super) fn delivery_deadline() -> Document {
    doc! {"$ifNull":["$delivery_deadline",
    {"$add":[{"$ifNull":["$delivery_wait_at","$$NOW"]},limits::CHILD_WAIT.num_milliseconds()]}]}
}

// Give back the replica worker. Reacquisition heartbeats this same claim.
pub(super) async fn wait_to_deliver(db: &Database, row: &Run) -> AppResult<()> {
    let mut filter = delivery(row);
    if row.phase == "finishing" {
        filter = leased(&row.id, row.epoch, row.generation, false);
        filter.extend(
            doc! {"owner_kind":"organization","has_children":{"$ne":true},"phase":"finishing"},
        );
    }
    let delay = limits::HEARTBEAT_SECONDS as i64 * 1000;
    let half_lease = doc! {"$divide":[{"$subtract":["$remote_until","$$NOW"]},2]};
    let mut fields = doc! {
        "delivery_wait_at":{"$ifNull":["$delivery_wait_at","$$NOW"]},
        "wait_signal":"$workspace_id","lease_until":null,
        "due_at":{"$add":["$$NOW",{"$min":[delay,half_lease]}]}
    };
    if row.delivery_deadline.is_none()
        && registration::capability_ready(db, super::super::PART_REVISIONS_READINESS).await?
    {
        fields.insert("delivery_deadline", delivery_deadline());
    }
    if jobs(db)
        .update_one(filter, vec![doc! {"$set":fields}, schedule()])
        .await?
        .matched_count
        != 1
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) async fn change(db: &Database, row: &Run, set: Document) -> AppResult<Run> {
    let mut filter = local(row);
    filter.insert("phase", &row.phase);
    jobs(db)
        .find_one_and_update(filter, doc! {"$set":set})
        .return_document(ReturnDocument::After)
        .await?
        .ok_or(AppError::AssistantTurnRequired)
}

pub(super) async fn renew(db: &Database, row: &Run) -> AppResult<()> {
    let next = doc! {"$add":["$$NOW",limits::LOCAL_LEASE_MS]};
    let result = jobs(db)
        .update_one(
            lease(row),
            vec![doc! {"$set":{"lease_until":&next,"due_at":&next,
            // A busy model need not dispatch another call for its approval to expire.
            "pending_arguments":{"$cond":[{"$lte":["$arguments_until","$$NOW"]},"$$REMOVE","$pending_arguments"]}}}, schedule()],
        )
        .await?;
    if result.matched_count != 1 {
        return Err(AppError::AssistantTurnRequired);
    }
    Ok(())
}

pub(super) async fn leads_another(db: &Database, row: &Run) -> AppResult<bool> {
    Ok(db
        .collection::<Document>(COLLECTION_NAME)
        .find_one(doc! {"active":true,"agent_id":&row.agent_id,"_id":{"$ne":&row.id}})
        .projection(doc! {"_id":1})
        .await?
        .is_some())
}

pub(super) async fn defer(db: &Database, row: &Run, delay: Duration) -> AppResult<()> {
    jobs(db)
        .update_one(
            local(row),
            vec![
                doc! {"$set":{"lease_until":null,"capacity_wait":false,"local_wait":null,"wait_signal":Wait::clear_signal(),
                "due_at":{"$add":["$$NOW",delay.as_millis().min(i64::MAX as u128) as i64]}}},
                schedule(),
            ],
        )
        .await?;
    Ok(())
}

pub(super) async fn end(db: &Database, row: &Run, reason: &str) -> AppResult<()> {
    if row.phase == "finishing" && row.reason.is_none() {
        // A refused submission can still need this idle execution key.
        turn::cleanup(db, row).await?;
    }
    finish(db, row, reason).await?;
    wake_next(db, row).await;
    Ok(())
}

async fn finish(db: &Database, row: &Run, reason: &str) -> AppResult<()> {
    if row.reason.as_deref() == Some(authorization::WAIT) {
        authorization::retire(db, row).await?;
    }
    let mut set = doc! {"synthesis_wait":null,"synthesis_due_at":null,"active":false,"phase":"ended","credit_wait":false,"credit_need":null,"local_wait":null,"reason":reason,"sealed":null,"pending_arguments":null,
    "expires_at":DateTime::from_chrono(Utc::now()+limits::RECEIPT_TTL),"lease_until":null,"due_at":null};
    if row.reason.as_deref() == Some(authorization::WAIT)
        && row.card.is_some()
        && !row.restart_pause
        && !row.resume_sent
        && matches!(row.phase.as_str(), "waiting" | "finishing")
    {
        set.insert("resume_due_at", DateTime::now());
        set.insert("expires_at", bson::Bson::Null);
    }
    if row.phase == "offered" {
        let mut filter = local(row);
        filter.insert("phase", "offered");
        let mut fields = set;
        fields.insert("wait_signal", Wait::clear_signal());
        if jobs(db)
            .update_one(filter, vec![doc! {"$set":fields}])
            .await?
            .matched_count
            != 1
        {
            return Err(invalid());
        }
        return Ok(());
    }
    if !row.has_children && row.round == 0 && row.communication_revision == 0 {
        change(db, row, set).await?;
        return Ok(());
    }
    transaction_service::run_db_only(db,&(db,row,set),|tx,(db,row,set)|{
        Box::pin(async move {
            let mut filter=local(row);
            filter.insert("phase",&row.phase);
            if jobs(db).update_one(filter,doc!{"$set":set}).session(&mut *tx).await?.matched_count!=1 {
                return Err(invalid());
            }
            db.collection::<Document>(crate::models::guild_link::COLLECTION_NAME)
                .update_many(doc!{"parent.run":&row.id,"user_id":&row.user_id,"workspace_id":&row.workspace_id},
                    doc!{"$set":{"phase":"ended","sealed":null,"pending":[],"ack":[],"due_at":null,
                        "lease_until":null,"expires_at":DateTime::from_chrono(Utc::now()+limits::RECEIPT_TTL)}})
                .session(tx).await?;
            Ok(())
        })
    }).await
}

pub(super) async fn pending(db: &Database, row: &Run) -> AppResult<bool> {
    Ok(!row.owner_kind.is_person() && super::super::organization::pending(db, choice(row)).await?)
}

pub(in crate::services::guild) async fn share(
    db: &Database,
    row: &Run,
) -> AppResult<Option<Share>> {
    Ok(observed(db, row)
        .await?
        .filter(|s| s.status == guild_share::Status::Active))
}

// A single read distinguishes a refresh from withdrawal even if sync
// completes during the check. Only share() grants authority for new work.
pub(super) async fn observed(db: &Database, row: &Run) -> AppResult<Option<Share>> {
    let mut filter = choice(row);
    filter.insert("status", doc! {"$in":["active","pending","retrying"]});
    filter.insert("ended_generation", doc! {"$ne":row.generation});
    let binding = db
        .collection::<Share>(guild_share::COLLECTION_NAME)
        .find_one(filter)
        .await?
        .filter(Share::continues_registration);
    if let Some(share) = binding.as_ref()
        && !super::super::organization::eligible(db, share).await?
    {
        return Ok(None);
    }
    Ok(binding)
}

pub(super) fn share_filter(row: &Run) -> Document {
    let mut filter = choice(row);
    filter.extend(doc! {"status":"active","observed_generation":row.generation});
    filter
}

fn choice(row: &Run) -> Document {
    let mut filter = doc! {"user_id":&row.user_id,"agent_id":&row.agent_id,"generation":row.generation,
    "runtime_id":&row.runtime_id,"workspace_id":&row.workspace_id,"remote_id":&row.remote_id,
    "desired":true};
    super::super::organization::select(row.owner_kind, &mut filter);
    filter
}

pub(super) async fn refreshing(db: &Database, row: &Run) -> AppResult<bool> {
    let mut filter = choice(row);
    filter.insert("status", doc! {"$in":["pending","retrying"]});
    Ok(db
        .collection::<Share>(guild_share::COLLECTION_NAME)
        .find_one(filter)
        .await?
        .is_some())
}

pub(super) async fn superseded(db: &Database, row: &Run) -> AppResult<bool> {
    Ok(jobs(db)
        .find_one(doc! {"workspace_id":&row.workspace_id,"item":&row.item,
        "remote_id":&row.remote_id,"offer":{"$gt":row.offer}})
        .await?
        .is_some())
}

pub(super) async fn revoked(db: &Database, row: &Run) -> AppResult<bool> {
    if row.revoked {
        return Ok(true);
    }
    let Some(id) = &row.run_id else {
        return Ok(false);
    };
    Ok(db
        .collection::<Document>(guild_event::COLLECTION_NAME)
        .find_one(doc! {
            "workspace_id":&row.workspace_id,"runtime_id":&row.runtime_id,"route.item":&row.item,
            "route.run":id,"route.fence":row.fence,"route.lost":true
        })
        .projection(doc! {"_id":1})
        .await?
        .is_some())
}

// What running work and full goals rule out for the whole line. Read once,
// so the cost does not grow with every waiting offer.
struct Taken {
    holders: Vec<bson::Bson>,
    agents: Vec<bson::Bson>,
    items: Vec<bson::Bson>,
    goals: Vec<bson::Bson>,
}

async fn first(
    db: &Database,
    pipeline: Vec<Document>,
    tx: Option<&mut mongodb::ClientSession>,
) -> AppResult<Option<Document>> {
    let jobs = jobs(db);
    let read = jobs.aggregate(pipeline);
    Ok(match tx {
        Some(tx) => read.session(&mut *tx).await?.next(tx).await.transpose()?,
        None => read.await?.next().await.transpose()?,
    })
}

fn returning_parent() -> Document {
    doc! {"phase":"settled","active":true,"has_children":true,"reason":null,"stop_check":null,
    "revoked":{"$ne":true},"synthesis_wait.since":{"$type":"date"},
    "$expr":{"$and":[{"$eq":["$epoch","$synthesis_wait.epoch"]},
        {"$gt":["$lease_until","$$NOW"]},{"$gt":["$remote_until","$$NOW"]},before_deadline()]}}
}

async fn taken(
    db: &Database,
    owner: &str,
    mut tx: Option<&mut mongodb::ClientSession>,
) -> AppResult<Taken> {
    let since = DateTime::from_chrono(Utc::now() - chrono::TimeDelta::days(1));
    let text = doc! {"$type":"string"};
    let running = vec![
        doc! {"$match":{"user_id":owner,"active":true,"item":&text}},
        doc! {"$facet":{
            "items":[{"$project":{"_id":0,"workspace_id":1,"item":1}}],
            "holders":[{"$match":{"$or":holds_turn()}},{"$project":{"agent_id":1}}],
            "returning":[{"$match":returning_parent()},{"$project":{"agent_id":1}}],
            "counts":[{"$group":{"_id":"$agent_id","n":{"$sum":1}}}]
        }},
        doc! {"$set":{"busy":{"$setUnion":["$holders.agent_id","$returning.agent_id"]}}},
        doc! {"$lookup":{"from":assistant_agent::COLLECTION_NAME,"localField":"busy","foreignField":"_id",
        "pipeline":[{"$match":leaders(owner)},{"$project":{"_id":1}}],"as":"leads"}},
        doc! {"$project":{
            "items":1,"holders":{"$setDifference":["$holders.agent_id","$leads._id"]},"active":"$counts._id",
            "agents":{"$setUnion":[{"$setDifference":["$busy","$leads._id"]},
                {"$map":{"input":{"$filter":{"input":"$counts","cond":{"$gte":["$$this.n",limits::OPEN_GOALS_PER_AGENT]}}},"in":"$$this._id"}}]}
        }},
    ];
    let full = vec![
        doc! {"$match":{"user_id":owner,"root":&text,"continuation":{"$ne":true},
        "$or":[{"admitted_at":{"$gt":since}},{"active":true,"admitted_at":null}]}},
        doc! {"$group":{"_id":{"workspace_id":"$workspace_id","root":"$root"},"starts":{"$sum":1}}},
        doc! {"$match":{"starts":{"$gte":limits::STARTS_PER_ROOT}}},
        doc! {"$group":{"_id":null,"goals":{"$push":"$_id"}}},
    ];
    let list = |found: &Option<Document>, field: &str| {
        found
            .as_ref()
            .and_then(|f| f.get_array(field).ok())
            .cloned()
            .unwrap_or_default()
    };
    let running = first(db, running, tx.as_deref_mut()).await?;
    let full = first(db, full, tx).await?;
    let active = list(&running, "active");
    let mut agents = list(&running, "agents");
    if agents.len() < active.len() && registration::open_goals(db).await? == limits::TURNS_PER_AGENT
    {
        agents = active;
    }
    Ok(Taken {
        holders: list(&running, "holders"),
        agents,
        items: list(&running, "items"),
        goals: list(&full, "goals"),
    })
}

// The same eligibility rules apply when checking contention and waking a
// waiter. A temporary remote failure has its own retry time and does not
// hold a place in this line.
fn eligible(
    row: &Run,
    taken: Taken,
    waking: bool,
    continuing: bool,
    only_continuations: bool,
) -> Vec<Document> {
    let mut filter = doc! {"user_id":&row.user_id,"runtime_id":&row.runtime_id,
    "phase":"offered","revoked":{"$ne":true},"agent_id":{"$nin":taken.agents}};
    if waking {
        filter.extend(doc! {"capacity_wait":true,"lease_until":null});
    } else {
        filter.extend(doc! {"$or":[{"_id":&row.id},{"capacity_wait":true},{"capacity_wait":{"$exists":false}}]});
    }
    if !taken.items.is_empty() {
        filter.insert("$nor", taken.items);
    }
    // Waiting hints affect ordering only. Reservation classifies the
    // attempt again under the owner fence before granting any capacity.
    let mut resumed = vec![doc! {"wait_continuation":true,"_id":{"$ne":&row.id}}];
    if continuing {
        resumed.push(doc! {"_id":&row.id});
    }
    let resumed = doc! {"$or":resumed};
    if only_continuations {
        filter.insert("$and", vec![resumed]);
    } else if !taken.goals.is_empty() {
        filter.insert("$and", vec![doc! {"$or":[resumed,{"$nor":taken.goals}]}]);
    }
    // A wake can only make an offer due. The parent already has a worker
    // and still competes in turn() when the offer checks its place.
    if !waking {
        let mut parent = returning_parent();
        parent.extend(doc! {"user_id":&row.user_id,"runtime_id":&row.runtime_id,
        "$or":[{"parked":{"$exists":false}},{"agent_id":{"$nin":taken.holders}}]});
        filter = doc! {"$or":[filter,parent]};
    }
    vec![
        doc! {"$match":filter},
        doc! {"$project":{"workspace_id":1,"sequence":1,"created_at":{"$ifNull":["$synthesis_wait.since","$created_at"]}}},
        doc! {"$sort":{"created_at":1,"sequence":1,"_id":1}},
    ]
}

fn ordered(row: &Run, mut offers: Vec<Document>) -> Vec<Document> {
    // The first offer joins at arrival. Subsequent offers cannot predate
    // their workspace's last reservation, even after a burst of arrivals.
    offers.extend([
        doc!{"$group":{"_id":"$workspace_id","candidate":{"$first":"$_id"},"created":{"$first":"$created_at"}}},
        doc!{"$lookup":{"from":COLLECTION_NAME,"localField":"_id","foreignField":"workspace_id",
            "pipeline":[{"$match":{"user_id":&row.user_id,"sent_at":{"$type":"date"}}},
            {"$sort":{"sent_at":-1}},{"$limit":1},{"$project":{"sent_at":1}}],"as":"prior"}},
        doc!{"$set":{"waiting_since":{"$max":["$created",{"$first":"$prior.sent_at"}]}}},
        doc!{"$sort":{"waiting_since":1,"created":1,"_id":1}},
        doc!{"$limit":1}
    ]);
    offers
}

/// Whose turn it is once capacity is free. `None` leaves it to a later wake.
enum Turn {
    Mine,
    Other(Option<String>),
}

async fn turn(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    row: &Run,
    free: i64,
    continuing: bool,
    only_continuations: bool,
) -> AppResult<Turn> {
    let taken = taken(db, &row.user_id, Some(&mut *tx)).await?;
    let offers = eligible(row, taken, false, continuing, only_continuations);
    // Stop counting at the first offer that would not fit.
    let mut excess = offers.clone();
    excess.extend([
        doc! {"$skip":free},
        doc! {"$limit":1},
        doc! {"$project":{"_id":1}},
    ]);
    if first(db, excess, Some(&mut *tx)).await?.is_none() {
        return Ok(Turn::Mine);
    }
    let Some(next) = first(db, ordered(row, offers), Some(tx)).await? else {
        return Ok(Turn::Other(None));
    };
    let id = next.get_str("candidate").map_err(|_| invalid())?;
    Ok(if id == row.id {
        Turn::Mine
    } else {
        Turn::Other(Some(id.to_owned()))
    })
}

// A wake is a scheduling hint after a committed transition. It cannot
// undo a claim or a finish. The original retry covers a missed wake.
pub(super) async fn wake_next(db: &Database, row: &Run) {
    if wake_waiter(db, row).await.is_err() {
        tracing::warn!("Workspace capacity wake deferred");
    }
}

// Run only after the transition commits. Failed hints leave the original
// retry intact and cannot roll back a paid response or an owner's setting.
pub(crate) async fn wake_after_settlement(db: &Database, marker: &Execution) {
    let filter = doc! {"_id":&marker.run_id,"phase":"settled","has_children":true,"reason":null,"round":marker.round};
    wake_matching(db, filter).await;
}

pub(crate) async fn slots_raised(db: &Database, owner: &str) {
    let filter = doc! {"user_id":owner,"phase":"offered","capacity_wait":true,"lease_until":null,"revoked":{"$ne":true}};
    wake_matching(db, filter).await;
}

async fn wake_matching(db: &Database, filter: Document) {
    match jobs(db).find_one(filter).await {
        Ok(Some(row)) => wake_next(db, &row).await,
        Ok(None) => {}
        Err(_) => tracing::warn!("Workspace capacity wake deferred"),
    }
}

async fn wake_waiter(db: &Database, row: &Run) -> AppResult<()> {
    let offers = eligible(
        row,
        taken(db, &row.user_id, None).await?,
        true,
        false,
        false,
    );
    if let Some(next) = first(db, ordered(row, offers), None).await? {
        wake(db, next.get_str("candidate").map_err(|_| invalid())?).await?;
    }
    Ok(())
}

async fn wake(db: &Database, id: &str) -> AppResult<()> {
    jobs(db).update_one(
        doc!{"_id":id,"phase":"offered","capacity_wait":true,"lease_until":null,"revoked":{"$ne":true}},
        doc!{"$currentDate":{"due_at":true},"$unset":{"capacity_wait":""}},
    )
    .await?;
    Ok(())
}

/// What the rest of the line needs after this offer went back to waiting.
enum Line {
    Quiet,
    /// Running work was in the way. It may have ended since that read.
    Busy,
    /// Another offer comes first. It may still be in backoff.
    After(String),
    /// Only this offer is blocked. The next one can use the slot.
    Pass,
}

enum Attempt {
    Reserved {
        row: Box<Run>,
        more: bool,
    },
    /// Everything allows a start. Only an attempt that holds the owner's
    /// write row may take the slot.
    Ready {
        leads: bool,
    },
    Waits(Line),
}

async fn wait_for_capacity(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    row: &Run,
    wait: Wait,
    continuing: bool,
    line: Line,
) -> AppResult<Attempt> {
    let mut fields = wait.fields(&row.workspace_id);
    // Spread the retries of a long line over the last quarter of the wait.
    let millis = limits::CAPACITY_WAIT_SECONDS * 1000;
    let retry = doc! {"$add":["$$NOW",millis*3/4,{"$multiply":[{"$rand":{}},millis/4]}]};
    let due = match wait.until {
        Some(at) => doc! {"$min":[retry,at]},
        None => retry,
    };
    // An offer that only waits for its own goal or item leaves the line.
    fields.extend(
        doc! {"capacity_wait":!matches!(line, Line::Pass), "lease_until":null,
        "wait_continuation":continuing,"due_at":due},
    );
    jobs(db)
        .update_one(local(row), vec![doc! {"$set":fields}])
        .session(tx)
        .await?;
    Ok(Attempt::Waits(line))
}

// Mirror recovery's latest actual admission, ignoring unsuccessful claims.
// This is only an accounting decision. The new claim must still prove the
// checkpoint, share and fence before it can run.
async fn continuing(db: &Database, tx: &mut mongodb::ClientSession, row: &Run) -> AppResult<bool> {
    let prior = db
        .collection::<Document>(COLLECTION_NAME)
        .find_one(doc! {"workspace_id":&row.workspace_id,"item":&row.item,
        "phase":{"$in":["waiting","ended"]},"admitted_at":{"$type":"date"}})
        .sort(doc! {"fence":-1})
        .projection(
            doc! {"user_id":1,"runtime_id":1,"remote_id":1,"generation":1,"agent_id":1,
            "root":1,"sequence":1,"reason":1,"answered":1,"question_id":1,"credit_wait":1,"owner_kind":1,"revoked":1},
        )
        .session(tx)
        .await?;
    // During overlap a legacy pause may have watches but no saved IDs.
    // Defer before reserving capacity or taking a remote lease.
    if row.owner_kind.is_person()
        && let Some(p) = &prior
        && p.get_str("reason").ok() == Some(authorization::WAIT)
        && p.get_str("user_id").ok() == Some(row.user_id.as_str())
        && !registration::capability_ready(db, super::super::JOB_CONTINUATION_READINESS).await?
        && let Some(parked) = jobs(db)
            .find_one(doc! {"_id":p.get_str("_id").map_err(|_|invalid())?, "phase":"waiting","revoked":{"$ne":true}})
            .await?
    {
        service_jobs::require_support(db, &parked).await?;
    }
    Ok(prior.is_some_and(|p| {
        p.get_str("user_id").ok() == Some(row.user_id.as_str())
            && p.get_str("runtime_id").ok() == Some(row.runtime_id.as_str())
            && p.get_str("agent_id").ok() == Some(row.agent_id.as_str())
            && p.get_str("remote_id").ok() == Some(row.remote_id.as_str())
            && p.get_str("root").ok() == Some(row.root.as_str())
            && p.get_i64("generation").ok() == Some(row.generation)
            && p.get_i64("sequence").is_ok_and(|s| s < row.sequence)
            && match p.get_str("reason").ok() {
                Some(authorization::WAIT) => {
                    (p.get_bool("answered").ok() == Some(true) || p.get_str("question_id").is_ok())
                        && p.get_bool("revoked").ok() != Some(true)
                }
                Some(
                    "released" | "lost" | "restart_required" | "finish_unknown" | "finish_refused"
                    | "authority_lost",
                ) => true,
                _ => false,
            }
    }))
}

pub(super) async fn synthesis_turn(db: &Database, row: &Run) -> AppResult<bool> {
    if row
        .synthesis_wait
        .as_ref()
        .is_none_or(|w| w.epoch != row.epoch)
    {
        let mut filter = live(&row.id, row.epoch, row.generation);
        filter.extend(
            doc! {"phase":"settled","round":row.round,"has_children":true,"stop_check":null},
        );
        if jobs(db)
            .update_one(
                filter,
                vec![doc! {"$set":{"synthesis_wait":{"epoch":"$epoch","since":"$$NOW"}}}],
            )
            .await?
            .matched_count
            != 1
        {
            return Ok(false);
        }
    }
    Ok(matches!(
        attempt(db, row, false).await?,
        Attempt::Ready { .. }
    ))
}

// Recheck inside the admission transaction, before consuming any receipts.
// A competing reservation writes the same owner fence. The chat adapter
// treats this race exactly like a busy team pool.
pub(super) async fn admit_synthesis(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    row: &Run,
) -> AppResult<Option<String>> {
    match attempt_in_session(db, tx, row, false, false).await? {
        Attempt::Ready { leads } => Ok(leads.then(|| turn_marker(row))),
        _ => Err(AppError::AssistantTurnActive),
    }
}

/// Whether this offer went back to waiting. Most offers of a long line only
/// learn that. Decide it from reads and the offer's own lease, so the line
/// never holds the owner's write row and cannot delay the owner's other
/// writes, sign-in among them.
pub(super) async fn keeps_waiting(db: &Database, row: &Run) -> AppResult<bool> {
    let Attempt::Waits(line) = attempt(db, row, false).await? else {
        return Ok(false);
    };
    follow(db, row, line).await;
    Ok(true)
}

/// Serialize reservations per owner with the same write used to exclude
/// erasure. Unadmitted reservations hold capacity without billing a start.
pub(super) async fn reserve(db: &Database, row: &Run) -> AppResult<Option<Run>> {
    match attempt(db, row, true).await? {
        Attempt::Reserved {
            row: reserved,
            more,
        } => {
            if more {
                wake_next(db, row).await;
            }
            Ok(Some(*reserved))
        }
        Attempt::Waits(line) => {
            follow(db, row, line).await;
            Ok(None)
        }
        Attempt::Ready { .. } => Err(invalid()),
    }
}

async fn attempt(db: &Database, row: &Run, admit: bool) -> AppResult<Attempt> {
    let open = allow_another_goal(db, row).await?;
    transaction_service::run_db_only(
        db,
        &(db, row, admit, open),
        |tx, &(db, row, admit, open)| Box::pin(attempt_in_session(db, tx, row, admit, open)),
    )
    .await
}

// Like any wake, a missed one is covered by the retry of the waiting offers.
async fn follow(db: &Database, row: &Run, line: Line) {
    let done = match line {
        Line::Quiet => Ok(()),
        Line::Busy => released(db, row).await,
        Line::After(id) => wake(db, &id).await,
        Line::Pass => wake_waiter(db, row).await,
    };
    if done.is_err() {
        tracing::warn!("Workspace capacity wake deferred");
    }
}

fn occupying(owner: &str) -> Document {
    doc! {"user_id":owner,"active":true,
    "$nor":[{"phase":"settled","has_children":true,"reason":null}]}
}

async fn released(db: &Database, row: &Run) -> AppResult<()> {
    let slots = capacity::slots(db, &row.user_id, None).await?;
    let active = jobs(db)
        .count_documents(occupying(&row.user_id))
        .limit(u64::from(slots))
        .await?;
    if active < u64::from(slots) {
        wake_waiter(db, row).await?;
    }
    Ok(())
}

async fn attempt_in_session(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    row: &Run,
    admit: bool,
    open: bool,
) -> AppResult<Attempt> {
    if admit {
        erasure_admission::fence_in_session(db, &row.user_id, tx).await?;
    }
    let jobs = jobs(db);
    let slots = capacity::slots(db, &row.user_id, Some(&mut *tx)).await?;
    let mut active = db
        .collection::<Document>(COLLECTION_NAME)
        .find(occupying(&row.user_id))
        .projection(doc! {"admitted_at":1,"continuation":1,"workspace_id":1,"root":1})
        .limit(i64::from(slots))
        .session(&mut *tx)
        .await?;
    let mut free = slots;
    let mut pending = 0;
    let mut pending_root = 0;
    while let Some(r) = active.next(&mut *tx).await.transpose()? {
        free -= 1;
        let here = r.get_str("workspace_id").ok() == Some(row.workspace_id.as_str());
        if r.get_datetime("admitted_at").is_err() && r.get_bool("continuation").ok() != Some(true) {
            pending += 1;
            if here && r.get_str("root").ok() == Some(row.root.as_str()) {
                pending_root += 1;
            }
        }
    }
    let leads = leads(db, &mut *tx, &row.user_id, &row.agent_id).await?;
    if row.phase == "settled" && row.has_children {
        if free == 0
            || (!leads
                && jobs
                    .count_documents(doc! {"active":true,"agent_id":&row.agent_id,
                    "_id":{"$ne":&row.id},"$or":holds_turn()})
                    .limit(1)
                    .session(&mut *tx)
                    .await?
                    != 0)
        {
            return Ok(Attempt::Waits(Line::Quiet));
        }
        let windows = Budget::Work
            .windows(
                db,
                tx,
                &row.user_id,
                row.owner_kind,
                Some((&row.workspace_id, &row.root)),
            )
            .await?;
        return Ok(
            match turn(
                db,
                tx,
                row,
                i64::from(free),
                true,
                windows.owner_available() <= pending,
            )
            .await?
            {
                Turn::Mine => Attempt::Ready { leads },
                Turn::Other(_) => Attempt::Waits(Line::Quiet),
            },
        );
    }
    let continuing = continuing(db, tx, row).await?;
    if free == 0 {
        return wait_for_capacity(db, tx, row, Wait::BUSY, continuing, Line::Busy).await;
    }
    // Check both active indexes independently of owner capacity. Another
    // person's agent can still hold the item after a reassignment.
    let mut conflicts = vec![doc! {"workspace_id":&row.workspace_id,"item":&row.item}];
    if !open {
        conflicts.push(doc! {"agent_id":&row.agent_id});
    } else if !leads {
        let mut busy = holds_turn();
        busy.push(returning_parent());
        conflicts.push(doc! {"agent_id":&row.agent_id,"$or":busy});
    }
    if let Some(holder) = db
        .collection::<Document>(COLLECTION_NAME)
        .find_one(doc! {"active":true,"$or":conflicts})
        .projection(doc! {"user_id":1})
        .session(&mut *tx)
        .await?
    {
        let line = if holder.get_str("user_id").ok() == Some(row.user_id.as_str()) {
            Line::Busy
        } else {
            Line::Pass
        };
        return wait_for_capacity(db, tx, row, Wait::BUSY, continuing, line).await;
    }
    if open
        && jobs
            .count_documents(doc! {"active":true,"agent_id":&row.agent_id})
            .limit(u64::from(limits::OPEN_GOALS_PER_AGENT))
            .session(&mut *tx)
            .await?
            >= u64::from(limits::OPEN_GOALS_PER_AGENT)
    {
        return wait_for_capacity(db, tx, row, Wait::BUSY, continuing, Line::Busy).await;
    }
    let windows = Budget::Work
        .windows(
            db,
            tx,
            &row.user_id,
            row.owner_kind,
            Some((&row.workspace_id, &row.root)),
        )
        .await?;
    let starts = windows.owner_available().saturating_sub(pending);
    if !continuing {
        if let Some(wait) = windows.blocked() {
            if admit {
                windows.notify(db, tx).await?;
            } else if !windows.notified(db, tx).await? {
                // The first notice of a window needs the owner's write row.
                return Ok(Attempt::Ready { leads });
            }
            let line = if wait.reason == capacity::Reason::Root {
                Line::Pass
            } else {
                Line::Quiet
            };
            return wait_for_capacity(db, tx, row, wait, false, line).await;
        }
        if starts == 0 || windows.root_available() <= pending_root {
            return wait_for_capacity(db, tx, row, Wait::BUSY, false, Line::Quiet).await;
        }
        free = free.min(starts);
    }
    match turn(db, tx, row, i64::from(free), continuing, starts == 0).await? {
        Turn::Mine => {}
        Turn::Other(next) => {
            let line = next.map_or(Line::Quiet, Line::After);
            return wait_for_capacity(db, tx, row, Wait::BUSY, continuing, line).await;
        }
    }
    if !admit {
        return Ok(Attempt::Ready { leads });
    }
    let mut filter = local(row);
    filter.insert("phase", "offered");
    let mut set = doc! {
        "phase":"claiming","active":true,"continuation":continuing,"local_wait":null,
        "wait_signal":Wait::clear_signal(),"capacity_wait":false,"sent_at":"$$NOW",
        "deadline":{"$add":["$$NOW",i64::from(limits::RUN_MINUTES)*60_000]}
    };
    if leads {
        set.insert("parked", turn_marker(row));
    }
    let reserved = jobs
        .find_one_and_update(filter, vec![doc! {"$set":set}])
        .session(tx)
        .return_document(ReturnDocument::After)
        .await?;
    Ok(match reserved {
        Some(reserved) => Attempt::Reserved {
            row: Box::new(reserved),
            more: free > 1,
        },
        // Another worker holds the offer by now.
        None => Attempt::Waits(Line::Quiet),
    })
}

pub(super) async fn seal(
    state: &AppState,
    row: &Run,
    purpose: &str,
    body: &impl serde::Serialize,
) -> AppResult<bson::Binary> {
    let bytes = zeroize::Zeroizing::new(serde_json::to_vec(body).map_err(|_| invalid())?);
    let generation = row.record_generation.unwrap_or(row.generation).to_string();
    let parts = super::super::record::path(purpose, &generation);
    let context =
        crate::crypto::aes::RecordContext::new(COLLECTION_NAME, &row.id, &row.user_id, &parts)?;
    Ok(bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic,
        bytes: state
            .encryption_keys
            .encrypt_record(&bytes, &context)
            .await?,
    })
}

pub(super) async fn open<T: serde::de::DeserializeOwned>(
    state: &AppState,
    row: &Run,
    purpose: &str,
) -> AppResult<T> {
    let generation = row.record_generation.unwrap_or(row.generation).to_string();
    let parts = super::super::record::path(purpose, &generation);
    let context =
        crate::crypto::aes::RecordContext::new(COLLECTION_NAME, &row.id, &row.user_id, &parts)?;
    let bytes = state
        .encryption_keys
        .decrypt_record(&row.sealed.as_ref().ok_or_else(invalid)?.bytes, &context)
        .await?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}
