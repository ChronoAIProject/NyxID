use super::*;

// Each pass visits at most eight connections, eight members on each and
// one page per scope per member. Rotate independently so a busy inbox
// cannot permanently hide later entries. Cursors never confer authority.
const PLACES: u32 = 8;
const MEMBERS: u32 = 8;
const ASKS: u32 = 24;
use feed::PUSH_WORKER_STATE as WORKERS;

async fn cursor(db: &Database, id: &str, personal: bool) -> AppResult<Option<String>> {
    let collection = if personal { COLLECTION } else { WORKERS };
    let row = db
        .collection::<Document>(collection)
        .find_one(doc! {"_id":id})
        .projection(doc! {"cursor":1})
        .await?;
    Ok(row.and_then(|r| r.get_str("cursor").ok().map(str::to_owned)))
}

fn next(previous: Option<&str>, value: Option<String>) -> Option<String> {
    value.filter(|s| !s.is_empty() && s.len() <= 512 && Some(s.as_str()) != previous)
}

async fn advance(db: &Database, id: &str, value: Option<String>) -> AppResult<()> {
    if let Some(c) = value {
        db.collection::<Document>(WORKERS)
            .update_one(doc! {"_id":id}, doc! {"$set":{"cursor":c}})
            .upsert(true)
            .await?;
    } else {
        db.collection::<Document>(WORKERS)
            .delete_one(doc! {"_id":id})
            .await?;
    }
    Ok(())
}

pub(super) async fn scan(state: &AppState, dir: &Directory) -> AppResult<()> {
    let db = &state.db;
    let cfg = state.guild.as_ref().ok_or_else(unavailable)?;
    let runtime = RuntimeId::try_from(cfg.runtime_id.clone()).map_err(|_| unavailable())?;
    let id = key(&format!("connections:{runtime}"));
    let mut q = PageQuery {
        limit: Some(PLACES),
        cursor: cursor(db, &id, false).await?,
    };
    let mut places = Vec::new();
    for _ in 0..2 {
        let page = match dir.client.list_runtime_connections(&runtime, &q).await {
            Ok(page) => page,
            Err(e) => {
                dir.rejected(&e);
                advance(db, &id, None).await?;
                return Err(unavailable());
            }
        };
        if page.items.len() > PLACES as usize {
            return Err(unavailable());
        }
        q.cursor = next(q.cursor.as_deref(), page.next_cursor);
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
    }
    advance(db, &id, q.cursor).await?;
    let mut jobs = stream::iter(places)
        .map(|ws| async move { Box::pin(members(state, dir, &ws)).await })
        .buffer_unordered(2);
    let mut result = Ok(());
    while let Some(r) = jobs.next().await {
        result = result.and(r);
    }
    result
}

async fn members(state: &AppState, dir: &Directory, ws: &WorkspaceId) -> AppResult<()> {
    let db = &state.db;
    if workspace(dir, ws).await?.is_none() {
        return Ok(());
    }
    let id = key(&format!("members:{ws}"));
    let mut q = PageQuery {
        limit: Some(MEMBERS),
        cursor: cursor(db, &id, false).await?,
    };
    let mut people = Vec::new();
    for _ in 0..2 {
        let page = match dir.client.list_members(ws, &q).await {
            Ok(page) => page,
            Err(e) => {
                dir.rejected(&e);
                advance(db, &id, None).await?;
                return Err(unavailable());
            }
        };
        if page.items.len() > MEMBERS as usize {
            return Err(unavailable());
        }
        q.cursor = next(q.cursor.as_deref(), page.next_cursor);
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
    }
    advance(db, &id, q.cursor).await?;
    let mut jobs = stream::iter(people)
        .map(|m| async move { Box::pin(person(state, ws, &m.subject, &m.id)).await })
        .buffer_unordered(2);
    let mut result = Ok(());
    while let Some(r) = jobs.next().await {
        result = result.and(r);
    }
    result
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
        let current = cursor(db, &id, true).await?;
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
        let mut rows = Vec::new();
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
            let row_id = key(&format!("{runtime}:{ws}:{member}:{user}:{}", ask.id));
            rows.push((
                row_id,
                NotificationSource {
                    source_type: SourceType::WorkspaceAsk,
                    id: ws.to_string(),
                    workspace_ask: Some(source),
                    ..Default::default()
                },
            ));
        }
        // Do not write a transaction or read preferences every time the same
        // open page is visited. Keep long-lived open requests ahead of TTL.
        if !rows.is_empty() {
            let ids = rows.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
            let mut seen = db
                .collection::<Document>(COLLECTION)
                .find(doc! {"_id":{"$in":ids},"$or":[{"resolved_at":{"$ne":null}},
                {"expires_at":{"$gte":DateTime::from_chrono(Utc::now()+TimeDelta::days(7))}}]})
                .projection(doc! {"_id":1})
                .await?;
            while let Some(row) = seen.try_next().await? {
                if let Ok(id) = row.get_str("_id") {
                    rows.retain(|(k, _)| k != id);
                }
            }
        }
        if rows.is_empty() && after.is_none() && current.is_none() {
            continue;
        }
        let batch = Batch {
            user,
            rows,
            id,
            after,
            had_cursor: current.is_some(),
            chat: settings::get(db, user).await?.workspace_ask_chat,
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
    rows: Vec<(String, NotificationSource)>,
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
        for (row, source) in &self.rows {
            // The row remains the receipt after reading or closing it.
            let existing = queue
                .find_one(doc! {"_id":row})
                .projection(doc! {"resolved_at":1})
                .session(&mut *tx)
                .await?;
            if let Some(existing) = existing {
                if existing.get_datetime("resolved_at").is_err() {
                    queue
                        .update_one(doc! {"_id":row}, doc! {"$set":{"expires_at":expires}})
                        .session(&mut *tx)
                        .await?;
                }
                continue;
            }
            feed::record_ask(db, tx, user, row, source.clone()).await?;
            let mut set = doc! {"check_at":DateTime::now()};
            if self.chat {
                set.insert(
                    "chat_due",
                    DateTime::from_chrono(Utc::now() + TimeDelta::seconds(60)),
                );
            }
            queue
                .update_one(doc! {"_id":row}, doc! {"$set":set})
                .session(&mut *tx)
                .await?;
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
