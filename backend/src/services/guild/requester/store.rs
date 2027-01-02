use super::*;
use mongodb::{Collection, IndexModel, options::IndexOptions};
use revisions::receipt;

pub(super) fn links(db: &Database) -> Collection<Link> {
    db.collection(guild_link::COLLECTION_NAME)
}

pub(in crate::services::guild) async fn ensure_indexes(
    db: &Database,
) -> mongodb::error::Result<()> {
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
    links(db)
        .create_indexes([
            index(doc! {"user_id":1,"_id":1}),
            index(doc! {"runtime_id":1,"due_at":1}),
            index(doc! {"runtime_id":1,"workspace_id":1,"ask_id":1}),
            index(doc! {"parent.run":1,"parent.round":1}),
            index(doc! {"user_id":1,"workspace_id":1,"root":1,"parent.item":1}),
            unique(
                doc! {"user_id":1,"conversation_id":1,"turn_id":1,"operation":1},
                None,
            ),
            unique(doc! {"runtime_id":1,"creator_hash":1}, None),
            unique(
                doc! {"workspace_id":1,"item":1},
                Some(doc! {"item":{"$type":"string"}}),
            ),
            IndexModel::builder()
                .keys(doc! {"expires_at":1})
                .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
                .build(),
        ])
        .await?;
    Ok(())
}

/// The first root and all its children share one local allowance. The
/// existing owner fence serializes simultaneous receipts on different links.
async fn message_capacity(db: &Database, tx: &mut ClientSession, row: &Link) -> AppResult<bool> {
    match erasure_admission::fence_in_session(db, &row.user_id, tx).await {
        Err(AppError::Conflict(_)) => return Ok(false),
        result => result?,
    }
    let filter = match &row.root {
        Some(root) => doc! {"user_id":&row.user_id,"workspace_id":&row.workspace_id,"root":root},
        None => doc! {"_id":&row.id},
    };
    let mut cursor = db
        .collection::<Document>(guild_link::COLLECTION_NAME)
        .find(filter)
        .projection(doc! {"messages":1})
        .session(&mut *tx)
        .await?;
    let mut total = 0;
    while let Some(link) = cursor.next(&mut *tx).await.transpose()? {
        total += link.get_i32("messages").unwrap_or(0);
        if total >= limits::MAX_LINE_MESSAGES as i32 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The link exists before the first POST. Even a push racing its reply
/// commits here. Delivery checks the item again after binding.
pub(in crate::services::guild) async fn signal(
    db: &Database,
    tx: &mut ClientSession,
    id: &Identity,
    r: &Route,
    ask: Option<&guild_client::contract::event::AskChanged>,
) -> AppResult<()> {
    let kind = match id.event_type.as_str() {
        "guidance.sent" if r.requester => "message",
        "work_item.moved" => match r.status.as_deref() {
            Some("completed" | "failed" | "rejected" | "canceled" | "closed") => "terminal",
            Some("waiting") => "wait",
            _ => "update",
        },
        "work_item.updated" => "update",
        "ask.created" | "ask.escalated" if r.ask.is_some() => "question",
        _ => return Ok(()),
    };
    let mut query = doc! {"runtime_id":&id.runtime_id,"workspace_id":&id.workspace_id,"phase":{"$in":["creating","linked"]}};
    if kind == "question" {
        query.insert("item", &r.item);
    } else if let Some(hash) = &r.creator_hash {
        query.insert("creator_hash", hash);
        query.insert(
            "$or",
            vec![doc! {"item":&r.item}, doc! {"phase":"creating"}],
        );
    } else {
        return Ok(());
    }
    let Some(mut row) = links(db).find_one(query).session(&mut *tx).await? else {
        return Ok(());
    };
    // A part's worker conversation is not the chat where its person
    // started the goal. Never search by agent, current chat or membership
    // alone. In-app chats have no channel destination.
    if kind == "question"
        && let Some(ask) = ask
        && ask.kind == guild_client::contract::event::AskKind::Question
        && let Party::Member(to) = &ask.to
        && row.parent.is_some()
        && row.owner_kind.is_person()
        && row.originator.as_deref() == Some(to.as_str())
        && let Some(root) = &row.root
        && let Some(chat) = links(db)
            .find_one(doc! {
                "runtime_id": &row.runtime_id, "workspace_id": &row.workspace_id,
                "item": root, "root": root, "user_id": &row.user_id, "member_id": to.as_str(),
                "parent": null, "communication": null, "phase":"linked", "terminal": {"$ne":true},
            })
            .session(&mut *tx)
            .await?
        && chat.owner_kind.is_person()
    {
        row = chat;
    }
    if kind == "message"
        && (r.guidance.is_none() || r.recipient_hash.as_deref() != Some(&digest(&row.remote_id)))
    {
        return Ok(());
    }
    if row.parent.is_some()
        && row.communication.is_none()
        && matches!(
            id.event_type.as_str(),
            "work_item.moved" | "work_item.updated"
        )
    {
        let Some(revision) = r.revision else {
            return Ok(());
        };
        if revision <= revisions::newest(&row, &r.item) {
            return Ok(());
        }
        // Ordinary moves retain the original one lookup and one write.
        // Replacement and priority over a reserved queue need fleet support.
        let replaces = revisions::pending_end(&row, &r.item);
        let priority = revisions::terminal(r.status.as_deref())
            && (kind == "update"
                || (row.pending.len() > 1
                    && row
                        .pending
                        .first()
                        .is_some_and(|p| p.turn.is_some() || p.queued)));
        if !(replaces || priority)
            || registration::capability_ready(db, super::super::PART_REVISIONS_READINESS).await?
        {
            if let Some(set) = revisions::observe(
                &row,
                &r.item,
                revision,
                r.status.as_deref(),
                revisions::Source::Push(&id.event_id),
            )? {
                revisions::apply(db, tx, &row, set).await?;
            }
            return Ok(());
        }
        if replaces {
            return Ok(());
        }
    }
    if row.terminal
        || row.in_flight.as_ref().is_some_and(|d| {
            d.kind == "terminal" || (d.kind == "wait" && kind == "wait" && d.revision >= r.revision)
        })
    {
        return Ok(());
    }
    let key = match kind {
        "terminal" => kind.to_owned(),
        "wait" => format!("wait-{}", r.revision.ok_or_else(invalid)?),
        _ => r
            .guidance
            .as_ref()
            .or(r.ask.as_ref())
            .unwrap_or(&id.event_id)
            .clone(),
    };
    let receipt = receipt(&row.id, &r.item, &key);
    if row.consumed.contains(&receipt)
        || row.in_flight.as_ref().is_some_and(|p| p.receipt == receipt)
        || row.pending.iter().any(|p| p.receipt == receipt)
    {
        return Ok(());
    }
    if kind == "message" && !message_capacity(db, tx, &row).await? {
        tracing::warn!("Workspace message allowance exhausted");
        return Ok(());
    }
    let mut pending = row.pending;
    if kind == "update" || kind == "wait" || kind == "terminal" {
        if r.revision.is_none()
            || (kind != "terminal" && r.revision.unwrap_or(0) <= row.revision)
            || pending.iter().any(|p| {
                p.item == r.item
                    && (p.kind == "terminal"
                        || (p.ask.is_none() && p.revision > r.revision && kind != "terminal"))
            })
        {
            return Ok(());
        }
        pending.retain(|p| {
            p.item != r.item
                || p.queued
                || p.turn.is_some()
                || p.kind == "message"
                || (p.kind == "question" && kind == "update")
                || (p.kind == "wait" && kind == "update")
        });
    }
    if pending.len() > limits::MAX_PENDING
        || (kind != "terminal" && pending.len() >= limits::MAX_PENDING)
    {
        // Never poison a signed batch because a recipient reached its local cap.
        tracing::warn!("Workspace requester input limit reached");
        return Ok(());
    }
    let next = Delivery {
        event: id.event_id.clone(),
        receipt,
        item: r.item.clone(),
        kind: kind.into(),
        guidance: r.guidance.clone(),
        ask: r.ask.clone(),
        revision: r.revision,
        status: r.status.clone(),
        turn: None,
        queued: false,
        steering: false,
        boundary_only: false,
    };
    if kind == "terminal"
        && pending
            .first()
            .is_some_and(|p| p.turn.is_none() && !p.queued)
    {
        pending.insert(0, next)
    } else {
        pending.push(next)
    }
    let mut set = doc! {"pending":bson::to_bson(&pending).map_err(|_|invalid())?};
    if row.phase == "linked" {
        set.insert("due_at", DateTime::now());
    }
    links(db)
        .update_one(
            doc! {"_id":&row.id},
            doc! {"$set":set,"$inc":{"signals":1_i64,"messages":i32::from(kind=="message")}},
        )
        .session(tx)
        .await?;
    Ok(())
}

// Commit the intent before I/O, after all checks for a first send. A
// directory retry alone never turns an unsent operation into a replay.
pub(super) async fn dispatch(db: &Database, row: &Link) -> AppResult<()> {
    let mut filter = owned(row);
    filter.insert("generation", row.generation);
    if links(db)
        .update_one(filter, doc! {"$set":{"dispatched":true}})
        .await?
        .matched_count
        != 1
    {
        return Err(deferred());
    }
    Ok(())
}

pub(super) fn owned(row: &Link) -> Document {
    doc! {"_id":&row.id,"epoch":row.epoch,"phase":&row.phase,"$expr":{"$gt":["$lease_until","$$NOW"]}}
}

pub(in crate::services::guild) async fn acquire(
    db: &Database,
    runtime: &str,
) -> AppResult<Option<Link>> {
    let next = doc! {"$add":["$$NOW",limits::LOCAL_LEASE_MS]};
    Ok(links(db).find_one_and_update(doc!{"runtime_id":runtime,"due_at":{"$lte":DateTime::now()},
        "$expr":{"$lte":[{"$ifNull":["$lease_until",null]},"$$NOW"]}},
        vec![doc!{"$set":{"lease_until":&next,"due_at":&next,"epoch":{"$add":[{"$ifNull":["$epoch",0_i64]},1_i64]},"signals":0_i64}}])
        .sort(doc!{"due_at":1}).return_document(ReturnDocument::After).await?)
}

pub(in crate::services::guild) async fn release(
    db: &Database,
    row: &Link,
    next: Option<Duration>,
) -> AppResult<()> {
    // A push racing a create is already durable. It cannot shorten Retry-After.
    let window = limits::REPLAY_DAYS as u128 * 86_400_000;
    let delay = next.map(|d| doc! {"$add":["$$NOW",d.as_millis().min(window) as i64]});
    links(db)
        .update_one(
            owned(row),
            vec![doc! {"$set":{"lease_until":null,
            "due_at":{"$cond":[{"$and":[{"$eq":["$phase","linked"]},{"$gt":["$signals",0]}]},"$$NOW",delay]}}}],
        )
        .await?;
    Ok(())
}

pub(super) async fn refuse(db: &Database, row: &Link, reason: &str, inline: bool) -> AppResult<()> {
    if inline || row.parent.is_some() {
        // The tool returns the refusal directly. A held parent also sees it in synthesis.
        return close(db, row, reason).await;
    }
    let message = create::refusal(Some(reason)).ok_or_else(invalid)?;
    transaction_service::run_db_only(
        db,
        &(db, row, reason, message),
        |tx, (db, row, reason, message)| {
            Box::pin(async move {
                if end(db, tx, row, owned(row), reason).await? {
                    delivery::append_notice(db, tx, row, message, false, None).await?;
                }
                Ok(())
            })
        },
    )
    .await
}

pub(super) async fn close(db: &Database, row: &Link, reason: &str) -> AppResult<()> {
    transaction_service::run_db_only(db, &(db, row, reason), |tx, (db, row, reason)| {
        Box::pin(async move { end(db, tx, row, owned(row), reason).await.map(|_| ()) })
    })
    .await
}

pub(super) async fn end_in_session(
    db: &Database,
    tx: &mut ClientSession,
    row: &Link,
    reason: &str,
) -> AppResult<()> {
    let delivery = row.in_flight.as_ref().ok_or_else(invalid)?;
    end(
        db,
        tx,
        row,
        doc! {"_id":&row.id,"in_flight.turn":&delivery.turn,"in_flight.receipt":&delivery.receipt},
        reason,
    )
    .await
    .map(|_| ())
}

async fn end(
    db: &Database,
    tx: &mut ClientSession,
    row: &Link,
    filter: Document,
    reason: &str,
) -> AppResult<bool> {
    let result = links(db)
        .update_one(
            filter,
            doc! {"$set":{"phase":"ended","reason":reason,
            "lease_until":null,"sealed":null,"pending":[],"in_flight":null,"ack":[],"due_at":null,
            "expires_at":DateTime::from_chrono(Utc::now()+limits::RECEIPT_TTL)}},
        )
        .session(&mut *tx)
        .await?;
    if result.matched_count == 1 && row.pending.iter().any(|p| p.queued) {
        db.collection::<Document>(assistant_conversation::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&row.conversation_id,"user_id":&row.user_id},
                doc! {"$pull":{"pending_events":{"guild_input.source_id":&row.id}}},
            )
            .session(tx)
            .await?;
    }
    Ok(result.matched_count == 1)
}
