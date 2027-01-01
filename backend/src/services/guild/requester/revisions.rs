//! A part has one high-water mark across pushes, reads and submission
//! reconciliation. Delivery verifies a pending observation. Admission records
//! which verified revision actually entered the model's input.
use super::*;

pub(super) const TERMINAL: &str = "terminal";

pub(super) fn receipt(link: &str, item: &str, key: &str) -> String {
    digest(&format!("{link}:{item}:{key}"))
}

fn end_receipt(row: &Link, item: &str, revision: i64) -> String {
    receipt(&row.id, item, &format!("terminal-{revision}"))
}

pub(super) fn terminal(status: Option<&str>) -> bool {
    matches!(
        status,
        Some("completed" | "failed" | "rejected" | "canceled" | "closed")
    )
}

pub(super) fn pending_end(row: &Link, item: &str) -> bool {
    row.terminal
        || row
            .pending
            .iter()
            .chain(&row.in_flight)
            .any(|d| d.item == item && d.kind == TERMINAL)
}

pub(super) fn newest(row: &Link, item: &str) -> i64 {
    row.pending
        .iter()
        .chain(&row.in_flight)
        .filter(|d| d.item == item && d.ask.is_none() && d.guidance.is_none())
        .filter_map(|d| d.revision)
        .fold(row.revision, i64::max)
}

#[derive(Clone, Copy)]
pub(super) enum Source<'a> {
    Push(&'a str),
    Read,
    Recheck,
}

/// A reserved head owns its slot until dispatch settles. Once released,
/// a deferred message must yield to the end that wakes synthesis.
pub(super) fn prioritize(pending: &mut [Delivery]) -> bool {
    let start = pending
        .iter()
        .take_while(|d| d.queued || d.turn.is_some())
        .count();
    let free = &mut pending[start..];
    if let Some(pos) = free
        .iter()
        .position(|d| d.kind == TERMINAL || (d.boundary_only && d.event.is_empty()))
        && pos > 0
    {
        free[..=pos].rotate_right(1);
        return true;
    }
    false
}

// During overlap an older worker could leave a terminal behind a message,
// even after clearing due_at. Repair only that exact queue on first read.
pub(super) async fn restore_order(db: &Database, row: &Link, leased: bool) -> AppResult<bool> {
    if row.pending.len() < 2 || row.communication.is_some() || row.phase != "linked" {
        return Ok(false);
    }
    let mut pending = row.pending.clone();
    if !prioritize(&mut pending) || (!leased && !ready_parts(db).await?) {
        return Ok(false);
    }
    let mut filter = if leased {
        owned(row)
    } else {
        doc! {"_id":&row.id,"phase":"linked","parent.run":&row.parent.as_ref().ok_or_else(invalid)?.run,
        "epoch":row.epoch,"lease_until":null,"due_at":null}
    };
    let receipts: Vec<_> = row.pending.iter().map(|p| &p.receipt).collect();
    filter.insert(
        "$and",
        vec![doc! {"$expr":{"$eq":["$pending.receipt",receipts]}}],
    );
    links(db)
        .update_one(
            filter,
            doc! {"$set":{
            "pending":bson::to_bson(&pending).map_err(|_|invalid())?,
            "due_at":DateTime::now(),"lease_until":null}},
        )
        .await?;
    Ok(true)
}

/// Build the entire replacement before writing. A pending push alone cannot
/// vouch for a return. Only the authorized read can set the terminal mark.
pub(super) fn observe(
    row: &Link,
    item: &str,
    revision: i64,
    status: Option<&str>,
    source: Source<'_>,
) -> AppResult<Option<Document>> {
    if revision <= newest(row, item) {
        return Ok(None);
    }
    let over = terminal(status);
    let verified = matches!(source, Source::Read) || (over && matches!(source, Source::Recheck));
    let mut set = Document::new();
    let mut consumed = row.consumed.clone();
    let mut pending = row.pending.clone();
    let obsolete = |d: &Delivery| d.item == item && d.kind == TERMINAL;
    if row.phase == "linked" {
        if row.item.as_deref() != Some(item) {
            return Err(invalid());
        }
        set.extend(doc! {"revision":revision,"terminal":verified && over,"due_at":DateTime::now()});
        let legacy = receipt(&row.id, item, TERMINAL);
        let prior = end_receipt(row, item, row.revision);
        consumed.retain(|key| {
            key != &legacy
                && key != &prior
                && !row
                    .pending
                    .iter()
                    .chain(&row.in_flight)
                    .any(|d| obsolete(d) && key == &d.receipt)
        });
        if verified && over {
            consumed.push(end_receipt(row, item, revision));
        }
        set.insert("consumed", consumed);
        if row.in_flight.as_ref().is_some_and(obsolete) {
            set.insert("in_flight", bson::Bson::Null);
        }
    }
    pending.retain(|d| {
        d.item != item
            || (!obsolete(d)
                && (d.queued
                    || d.turn.is_some()
                    || d.kind == "message"
                    || (d.kind == "question" && !over)))
    });
    if !verified
        && (over || pending.len() < limits::MAX_PENDING || matches!(source, Source::Recheck))
    {
        let (event, kind, key) = match source {
            Source::Recheck => ("", "update", format!("check-{revision}")),
            Source::Push(event) if over => (event, TERMINAL, format!("terminal-{revision}")),
            Source::Push(event) if status == Some("waiting") => {
                (event, "wait", format!("wait-{revision}"))
            }
            Source::Push(event) => (event, "update", event.to_owned()),
            Source::Read => unreachable!(),
        };
        let d = Delivery {
            event: event.into(),
            kind: kind.into(),
            receipt: receipt(&row.id, item, &key),
            item: item.into(),
            revision: Some(revision),
            status: status.map(str::to_owned),
            turn: None,
            queued: false,
            steering: false,
            boundary_only: event.is_empty(),
            ask: None,
            guidance: None,
        };
        pending.push(d);
        prioritize(&mut pending);
    }
    if row.phase == "linked"
        && row
            .pending
            .first()
            .is_some_and(|head| pending.first().is_none_or(|d| d.receipt != head.receipt))
    {
        set.insert("lease_until", bson::Bson::Null);
    }
    set.insert("pending", bson::to_bson(&pending).map_err(|_| invalid())?);
    Ok(Some(set))
}

pub(super) fn status(w: &WorkItem) -> Option<String> {
    if w.is_over() && !w.status.is_terminal() {
        Some("closed".into())
    } else {
        serde_json::to_value(w.status)
            .ok()?
            .as_str()
            .map(str::to_owned)
    }
}

pub(super) fn revision(w: &WorkItem) -> AppResult<i64> {
    i64::try_from(w.revision.0).map_err(|_| deferred())
}

pub(super) fn version(row: &Link) -> Document {
    doc! {"$eq":[{"$ifNull":["$revision",0]},row.revision]}
}

// Advancing the run in this same transaction serializes the return with
// admission, checkpoint transfer and sealing. Never change a sealed request.
// If it is definitively refused, the next unsealed state inherits the wait.
async fn rejoin(
    db: &Database,
    tx: &mut ClientSession,
    row: &Link,
    set: &mut Document,
) -> AppResult<()> {
    let parent = row.parent.as_ref().ok_or_else(invalid)?;
    let mut filter = doc! {"_id":&parent.run,"item":&parent.item,"user_id":&row.user_id,
    "workspace_id":&row.workspace_id,"runtime_id":&row.runtime_id,
    "agent_id":&row.agent_id,"remote_id":&row.remote_id,"conversation_id":&row.conversation_id,
    "generation":row.generation,"revoked":{"$ne":true},"round":{"$gte":parent.round},
    "$and":[{"$or":[
        {"active":true,"phase":{"$in":["running","settled","finishing"]},"reason":null},
        {"reason":worker::authorization::WAIT,"phase":{"$in":["running","settled","finishing","waiting","ended"]}}
    ]},{"$or":[{"turn_id":&row.turn_id},{"previous_turns":&row.turn_id},{"child_turns":&row.turn_id}]}]};
    filter.insert(
        "owner_kind",
        if row.owner_kind.is_person() {
            doc! {"$ne":"organization"}
        } else {
            doc! {"$eq":"organization"}
        },
    );
    let finishing = doc! {"$and":[{"$eq":["$phase","finishing"]},{"$not":["$reason"]}]};
    let waiting = doc! {"$and":[{"$eq":["$phase","settled"]},{"$not":["$reason"]},{"$not":["$has_children"]}]};
    // Preserve the live lease's due date. A released, newly waiting parent
    // can be taken immediately on the synthesis queue.
    let due = doc! {"$cond":[{"$and":[&waiting,{"$not":["$lease_until"]}]},
    "$$NOW",{"$ifNull":["$due_at","$synthesis_due_at"]}]};
    let update = doc! {"$set":{
            "due_at":due,
            "communication_revision":{"$add":[{"$ifNull":["$communication_revision",0]},1_i64]},
            "child_turns":{"$setUnion":[{"$ifNull":["$child_turns",[]]},[&row.turn_id]]},
            "has_children":{"$cond":[&finishing,"$has_children",true]},
            "parts_during_finish":{"$cond":[finishing,true,"$$REMOVE"]},
            "deadline":{"$cond":[&waiting,{"$add":["$$NOW",limits::CHILD_WAIT.num_milliseconds()]},"$deadline"]},
            "parked":{"$cond":[waiting,"$_id","$parked"]}
    }};
    let Some(run) = db
        .collection::<Run>(guild_run::COLLECTION_NAME)
        .find_one_and_update(filter, vec![update, worker::schedule()])
        .session(&mut *tx)
        .await?
    else {
        return Ok(());
    };
    set.insert("parent.round", run.round);
    if !row.owner_kind.is_person() {
        let thread = db
            .collection::<Document>(assistant_conversation::COLLECTION_NAME)
            .find_one(doc! {"_id":&row.conversation_id,"user_id":&row.user_id,
            "guild_run_id":&run.id,"agent_id":&row.agent_id})
            .projection(doc! {"credential_api_key_id":1})
            .session(&mut *tx)
            .await?;
        if let Some(thread) = thread {
            set.insert(
                "credential_id",
                thread
                    .get_str("credential_api_key_id")
                    .map_err(|_| invalid())?,
            );
        }
    }
    Ok(())
}

pub(super) async fn apply(
    db: &Database,
    tx: &mut ClientSession,
    row: &Link,
    mut set: Document,
) -> AppResult<()> {
    if row.terminal {
        rejoin(db, tx, row, &mut set).await?;
    }
    if links(db)
        .update_one(
            doc! {"_id":&row.id,"phase":&row.phase,"$expr":version(row)},
            doc! {"$set":set,"$inc":{"signals":1_i64}},
        )
        .session(tx)
        .await?
        .matched_count
        != 1
    {
        return Err(deferred());
    }
    Ok(())
}

/// Reads run outside the receipt transaction. Re-read only on a genuine
/// revision advance so a concurrent message, admission or push wins intact.
pub(super) async fn snapshot(
    db: &Database,
    row: &Link,
    w: &WorkItem,
    recheck: bool,
) -> AppResult<()> {
    let revision = revision(w)?;
    let status = status(w);
    transaction_service::run_db_only(
        db,
        &(db, row, revision, status, recheck),
        |tx, (db, row, revision, status, recheck)| {
            Box::pin(async move {
                let mut filter = doc! {"_id":&row.id,"phase":"linked","item":&row.item,
                "parent.run":&row.parent.as_ref().ok_or_else(invalid)?.run};
                if !*recheck {
                    filter.extend(owned(row));
                }
                if let Some(current) = links(db).find_one(filter).session(&mut *tx).await?
                    && let Some(set) = observe(
                        &current,
                        row.item.as_deref().ok_or_else(invalid)?,
                        *revision,
                        status.as_deref(),
                        if *recheck {
                            Source::Recheck
                        } else {
                            Source::Read
                        },
                    )?
                {
                    apply(db, tx, &current, set).await?;
                }
                Ok(())
            })
        },
    )
    .await
}

// Reconciliation also lists parts made by other runtimes. Only an exact
// local creator link can supply input to the model.
pub(in crate::services::guild) async fn reconcile_list(
    db: &Database,
    run: &Run,
    items: &[WorkItem],
) -> AppResult<()> {
    if run.round == 0 {
        return Ok(());
    }
    let filter = doc! {
                "parent.run":&run.id,"parent.item":&run.item,"phase":"linked","communication":null,
                "runtime_id":&run.runtime_id,"workspace_id":&run.workspace_id,
                "conversation_id":&run.conversation_id,"agent_id":&run.agent_id,"remote_id":&run.remote_id,
                "user_id":&run.user_id,"generation":run.generation,
    };
    transaction_service::run_db_only(
        db,
        &(db, run, items, filter),
        |tx, (db, run, items, filter)| {
            Box::pin(async move {
                let mut cursor = links(db).find(filter.clone()).session(&mut *tx).await?;
                while let Some(row) = cursor.next(&mut *tx).await.transpose()? {
                    let Some(w) = items
                        .iter()
                        .find(|w| Some(w.id.as_str()) == row.item.as_deref())
                    else {
                        continue;
                    };
                    if row.owner_kind != run.owner_kind {
                        return Err(invalid());
                    }
                    access::check_item(&row, w)?;
                    if let Some(set) = observe(
                        &row,
                        w.id.as_str(),
                        revision(w)?,
                        status(w).as_deref(),
                        Source::Recheck,
                    )? {
                        apply(db, tx, &row, set).await?;
                    }
                }
                Ok(())
            })
        },
    )
    .await
}
