use super::*;

// Each pass visits at most eight connections, eight members on each and
// one page per scope per member. Rotate independently so a busy inbox
// cannot permanently hide later entries. Cursors never confer authority.
const PLACES: u32 = 8;
const MEMBERS: u32 = 8;
const ASKS: u32 = 24;
use feed::PUSH_WORKER_STATE as WORKERS;

async fn cursor(db: &Database, id: &str, personal: bool) -> AppResult<(Option<String>, usize)> {
    let collection = if personal { COLLECTION } else { WORKERS };
    let row = db
        .collection::<Document>(collection)
        .find_one(doc! {"_id":id})
        .projection(doc! {"cursor":1,"offset":1})
        .await?
        .unwrap_or_default();
    Ok((
        row.get_str("cursor").ok().map(str::to_owned),
        row.get_i32("offset")
            .ok()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or_default(),
    ))
}

fn next(previous: Option<&str>, value: Option<String>) -> Option<String> {
    value.filter(|s| !s.is_empty() && s.len() <= 512 && Some(s.as_str()) != previous)
}

async fn advance(db: &Database, id: &str, value: Option<&str>, offset: usize) -> AppResult<()> {
    if value.is_some() || offset > 0 {
        db.collection::<Document>(WORKERS)
            .update_one(
                doc! {"_id":id},
                doc! {"$set":{"cursor":value,"offset":offset as i32}},
            )
            .upsert(true)
            .await?;
    } else {
        db.collection::<Document>(WORKERS)
            .delete_one(doc! {"_id":id})
            .await?;
    }
    Ok(())
}

// Only a pair starting at the front of BOTH queues can rotate before
// I/O. A later workspace may have just milliseconds left for its first
// members. Keep both offsets on interrupted work until it gets a full pass.
async fn visit(
    db: &Database,
    id: &str,
    page: Option<&str>,
    after: Option<&str>,
    mut offset: usize,
    rotate_first: bool,
    jobs: Vec<impl Future<Output = AppResult<()>>>,
) -> AppResult<()> {
    let mut jobs = jobs.into_iter().skip(offset);
    let mut result = Ok(());
    let mut first = rotate_first;
    loop {
        let last = jobs.len() <= 2;
        let (cursor, resume) = if last { (after, 0) } else { (page, offset + 2) };
        if first {
            advance(db, id, cursor, resume).await?;
        }
        for done in futures::future::join_all(jobs.by_ref().take(2)).await {
            result = result.and(done);
        }
        if !first {
            advance(db, id, cursor, resume).await?;
        }
        if last {
            return result;
        }
        first = false;
        offset += 2;
    }
}

pub(super) async fn scan(state: &AppState, dir: &Directory) -> AppResult<()> {
    let db = &state.db;
    let cfg = state.guild.as_ref().ok_or_else(unavailable)?;
    let runtime = RuntimeId::try_from(cfg.runtime_id.clone()).map_err(|_| unavailable())?;
    let id = key(&format!("connections:{runtime}"));
    let (current, mut offset) = cursor(db, &id, false).await?;
    let mut q = PageQuery {
        limit: Some(PLACES),
        cursor: current,
    };
    let mut places = Vec::new();
    let mut page_cursor = None;
    for _ in 0..2 {
        let page = match dir.client.list_runtime_connections(&runtime, &q).await {
            Ok(page) => page,
            Err(e) => {
                dir.rejected(&e);
                advance(db, &id, None, 0).await?;
                return Err(unavailable());
            }
        };
        if page.items.len() > PLACES as usize {
            return Err(unavailable());
        }
        page_cursor = q.cursor.take();
        q.cursor = next(page_cursor.as_deref(), page.next_cursor);
        for c in page.items {
            if c.runtime_id == runtime
                && (c.scopes.contains(&Scope::WorkPerform)
                    || c.scopes.contains(&Scope::WorkspaceRead))
            {
                places.push(c.workspace_id);
            }
        }
        if !places.is_empty() || q.cursor.is_none() {
            break;
        }
        offset = 0;
    }
    let jobs =
        places
            .into_iter()
            .enumerate()
            .map(|(index, ws)| async move {
                Box::pin(members(state, dir, &ws, index < offset + 2)).await
            })
            .collect();
    visit(
        db,
        &id,
        page_cursor.as_deref(),
        q.cursor.as_deref(),
        offset,
        true,
        jobs,
    )
    .await
}

async fn members(
    state: &AppState,
    dir: &Directory,
    ws: &WorkspaceId,
    first_pair: bool,
) -> AppResult<()> {
    let db = &state.db;
    if workspace(dir, ws).await?.is_none() {
        return Ok(());
    }
    let id = key(&format!("members:{ws}"));
    let (current, mut offset) = cursor(db, &id, false).await?;
    let mut q = PageQuery {
        limit: Some(MEMBERS),
        cursor: current,
    };
    let mut people = Vec::new();
    let mut page_cursor = None;
    for _ in 0..2 {
        let page = match dir.client.list_members(ws, &q).await {
            Ok(page) => page,
            Err(e) => {
                dir.rejected(&e);
                advance(db, &id, None, 0).await?;
                return Err(unavailable());
            }
        };
        if page.items.len() > MEMBERS as usize {
            return Err(unavailable());
        }
        page_cursor = q.cursor.take();
        q.cursor = next(page_cursor.as_deref(), page.next_cursor);
        people.extend(page.items.into_iter().filter(|m| {
            m.active
                && matches!(
                    m.effective_role,
                    Some(Role::Member | Role::Owner | Role::Admin)
                )
        }));
        if !people.is_empty() || q.cursor.is_none() {
            break;
        }
        offset = 0;
    }
    let jobs = people
        .into_iter()
        .map(|m| async move { Box::pin(person(state, ws, &m.subject, &m.id)).await })
        .collect();
    visit(
        db,
        &id,
        page_cursor.as_deref(),
        q.cursor.as_deref(),
        offset,
        first_pair,
        jobs,
    )
    .await
}

async fn person(
    state: &AppState,
    ws: &WorkspaceId,
    user: &str,
    member: &MemberId,
) -> AppResult<()> {
    let Some(reader) = read(AskReader::open(state, user, ws, member).await)? else {
        return Ok(());
    };
    let db = &state.db;
    let runtime = &state.guild.as_ref().ok_or_else(unavailable)?.runtime_id;
    let mut result = Ok(());
    for wide in [false, true] {
        let id = key(&format!("cursor:{runtime}:{ws}:{member}:{user}:{wide}"));
        let current = cursor(db, &id, true).await?.0;
        let page = match reader.page(wide, current.clone(), ASKS).await {
            Ok(p) if p.items.len() <= ASKS as usize => p,
            Err(Error::Invalid) if current.is_some() => {
                db.collection::<Document>(COLLECTION)
                    .delete_one(doc! {"_id":&id,"user_id":user})
                    .await?;
                continue;
            }
            _ => {
                result = Err(unavailable());
                continue;
            }
        };
        let after = next(current.as_deref(), page.next_cursor);
        let mut rows = BTreeMap::new();
        for ask in page.items {
            if !addressed(&ask, member) || wide != ask.work_item_id.is_none() {
                continue;
            }
            let source = WorkspaceAsk {
                runtime: runtime.clone(),
                member: member.to_string(),
                ask: ask.id.to_string(),
                revision: i64::try_from(ask.revision.0).map_err(|_| unavailable())?,
                item: ask.work_item_id.as_ref().map(ToString::to_string),
            };
            // A late closure, read or push claim can affect only the
            // revision it checked, even after a newer one replaces it.
            let row_id = key(&format!(
                "{runtime}:{ws}:{member}:{user}:{}:{}",
                ask.id, source.revision
            ));
            rows.insert(source.ask.clone(), (row_id, source));
        }
        // Do not write a transaction or read preferences every time the same
        // open page is visited. Keep long-lived open requests ahead of TTL.
        if !rows.is_empty() {
            let ids = rows.values().map(|(id, _)| id.clone()).collect::<Vec<_>>();
            let mut seen = db
                .collection::<Document>(COLLECTION)
                .find(doc! {"_id":{"$in":ids},"$or":[{"resolved_at":{"$ne":null}},
                {"expires_at":{"$gte":DateTime::from_chrono(Utc::now()+TimeDelta::days(7))}}]})
                .projection(doc! {"_id":1})
                .await?;
            while let Some(row) = seen.try_next().await? {
                if let Ok(id) = row.get_str("_id") {
                    rows.retain(|_, (k, _)| k != id);
                }
            }
        }
        if rows.is_empty() && after.is_none() && current.is_none() {
            continue;
        }
        let preferences = settings::get(db, user).await?;
        let batch = Batch {
            user,
            workspace: ws.as_str(),
            rows,
            id,
            after,
            had_cursor: current.is_some(),
            chat: preferences.workspace_ask_chat,
            push: preferences.notifications.push,
        };
        transaction_service::run_db_only(db, &(db, batch), |tx, (db, batch)| {
            Box::pin(batch.commit(db, tx))
        })
        .await?;
    }
    result
}

struct Batch<'a> {
    user: &'a str,
    workspace: &'a str,
    rows: BTreeMap<String, (String, WorkspaceAsk)>,
    push: crate::models::assistant_settings::NotificationPushPreferences,
    id: String,
    after: Option<String>,
    had_cursor: bool,
    chat: bool,
}

impl Batch<'_> {
    async fn commit(&self, db: &Database, tx: &mut mongodb::ClientSession) -> AppResult<()> {
        let user = self.user;
        erasure_admission::fence_in_session(db, user, tx).await?;
        let queue = db.collection::<Document>(COLLECTION);
        let expires = DateTime::from_chrono(Utc::now() + TimeDelta::days(feed::RETENTION_DAYS));
        if let Some((_, first)) = self.rows.values().next() {
            // Recheck once behind the owner fence. This also recognizes
            // receipts written before IDs included the revision.
            let mut fresh = self.rows.clone();
            let mut previous = db
                .collection::<Row>(COLLECTION)
                .find(
                    doc! {"user_id":user,"source.id":self.workspace,"source.type":SOURCE,
                    "source.workspace_ask.runtime":&first.runtime,
                    "source.workspace_ask.member":&first.member,
                    "source.workspace_ask.ask":{"$in":self.rows.keys().collect::<Vec<_>>()}},
                )
                .session(&mut *tx)
                .await?;
            let mut replace = Vec::new();
            let mut renew = Vec::new();
            while let Some(row) = previous.stream(&mut *tx).try_next().await? {
                let old = row.source.workspace_ask.ok_or_else(unavailable)?;
                let revision = self.rows[&old.ask].1.revision;
                if old.revision < revision {
                    replace.push(row.id);
                } else {
                    fresh.remove(&old.ask);
                    if old.revision == revision && row.resolved_at.is_none() {
                        renew.push(row.id);
                    }
                }
            }
            if !replace.is_empty() {
                queue
                    .delete_many(doc! {"_id":{"$in":replace}})
                    .session(&mut *tx)
                    .await?;
            }
            if !renew.is_empty() {
                queue
                    .update_many(
                        doc! {"_id":{"$in":renew}},
                        doc! {"$set":{"expires_at":expires}},
                    )
                    .session(&mut *tx)
                    .await?;
            }
            let now = Utc::now();
            let mut documents = Vec::with_capacity(fresh.len());
            for (id, source) in fresh.into_values() {
                let mut row = feed::ask_document(
                    user,
                    id,
                    NotificationSource {
                        source_type: SourceType::WorkspaceAsk,
                        id: self.workspace.into(),
                        workspace_ask: Some(source),
                        ..Default::default()
                    },
                    &self.push,
                )?;
                row.insert("check_at", DateTime::from_chrono(now));
                if self.chat {
                    row.insert(
                        "chat_due",
                        DateTime::from_chrono(now + TimeDelta::seconds(60)),
                    );
                }
                documents.push(row);
            }
            if !documents.is_empty() {
                queue.insert_many(documents).session(&mut *tx).await?;
            }
        }
        let cursor = doc! {"_id":&self.id,"user_id":user};
        if let Some(c) = &self.after {
            queue
                .update_one(
                    cursor,
                    doc! {"$set":{"cursor":c,"kind":"workspace_ask_cursor","expires_at":expires}},
                )
                .upsert(true)
                .session(tx)
                .await?;
        } else if self.had_cursor {
            queue.delete_one(cursor).session(tx).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[tokio::test]
async fn notice_review_interrupted_later_pair_gets_a_full_pass() {
    let db = crate::test_utils::connect_transaction_test_database("notice_offset").await;
    let id = key("test_pairs");
    let stalled = &tokio::sync::Notify::new();
    let jobs = (0..8)
        .map(|index| async move {
            if index == 4 {
                stalled.notify_one();
                std::future::pending::<()>().await;
            }
            Ok(())
        })
        .collect();
    tokio::select! {
        result = visit(&db, &id, Some("page"), Some("next"), 0, true, jobs) => panic!("unexpected completion {result:?}"),
        _ = stalled.notified() => {}
    }
    let resume = cursor(&db, &id, false).await.unwrap();
    db.drop().await.unwrap();
    assert_eq!(resume, (Some("page".into()), 4));
}
