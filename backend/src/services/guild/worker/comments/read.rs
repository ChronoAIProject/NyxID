//! A page of discussion, authorized and paged as the agent.
use super::*;
use crate::services::guild::directory::stopped_conflict;
use guild_client::contract::{
    common::Participant, error::ErrorCode, ids::CommentId, operation::EventOrder,
};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::Ordering;

pub(super) enum Failure {
    /// Evidence that the held run itself is no longer authorized.
    Lost,
    /// The referenced topic alone is closed or no longer visible.
    Hidden,
    Unavailable,
}

// Read under the agent's identity, even when its runtime can read the
// entire workspace. A topic needs a live participant grant as well.
pub(super) struct Reader<'a> {
    directory: &'a Directory,
    run: &'a Run,
    client: Client,
    held: Held,
    agent: AgentId,
}

impl<'a> Reader<'a> {
    pub(super) fn new(run: &'a Run, directory: &'a Directory) -> AppResult<Self> {
        let held = remote::held(run)?;
        let agent = AgentId::try_from(run.remote_id.clone()).map_err(|_| invalid())?;
        let client = directory.client.as_agent(&agent).during(&held);
        Ok(Self {
            directory,
            run,
            client,
            held,
            agent,
        })
    }

    fn failed(&self, e: &guild_client::Error, id: &WorkItemId) -> Failure {
        self.directory.rejected(e);
        if e.ends_run() || e.code() == Some(ErrorCode::StaleFence) || stopped_conflict(e) {
            Failure::Lost
        } else if remote::ends(e) {
            if id.as_str() == self.run.item {
                Failure::Lost
            } else {
                Failure::Hidden
            }
        } else {
            Failure::Unavailable
        }
    }

    async fn topic(&self, id: &WorkItemId) -> Result<(), Failure> {
        let ws = &self.held.workspace_id;
        let item = self
            .client
            .get_work_item(ws, id.as_str())
            .await
            .map_err(|e| self.failed(&e, id))?;
        if item.id != *id || item.workspace_id != *ws || item.is_over() || item.status.is_terminal()
        {
            return Err(Failure::Hidden);
        }
        if item
            .participants
            .contains(&Participant::Agent(self.agent.clone()))
        {
            return Ok(());
        }
        for entry in item.participants {
            if let Participant::Department(dept) = entry {
                let d = self
                    .client
                    .get_department(ws, &dept)
                    .await
                    .map_err(|e| self.failed(&e, id))?;
                if d.id == dept && requester::department_member(&d, &self.agent) {
                    return Ok(());
                }
            }
        }
        Err(Failure::Hidden)
    }

    async fn list(
        &self,
        id: &WorkItemId,
        search: Option<String>,
        from: Option<CommentId>,
        since: Option<&str>,
        people: bool,
    ) -> Result<Page, Failure> {
        let mut modern = !self.directory.legacy_comments.load(Ordering::Relaxed);
        let mut query = CommentQuery {
            order: modern.then_some(EventOrder::Newest),
            limit: Some(50),
            q: if modern { search } else { None },
            from_comment_id: if modern { from.clone() } else { None },
            cursor: None,
        };
        let mut seen = HashSet::new();
        let mut result = Page {
            search: query.q.is_some(),
            ..Default::default()
        };

        loop {
            let page = match self
                .client
                .list_comments(&self.held.workspace_id, id, &query)
                .await
            {
                Ok(p) => p,
                Err(e) => {
                    if modern && !e.ends_run() && e.code() == Some(ErrorCode::InvalidRequest) {
                        // Older replicas reject order, q and from_comment_id.
                        // Restart forward once. A refusal of access never falls back.
                        self.directory
                            .legacy_comments
                            .store(true, Ordering::Relaxed);
                        modern = false;
                        query = CommentQuery {
                            limit: Some(50),
                            ..Default::default()
                        };
                        result = Page::default();
                        seen.clear();
                        continue;
                    }
                    return Err(self.failed(&e, id));
                }
            };
            if page.items.len() > 50 || page.items.iter().any(|c| c.work_item_id != *id) {
                return Err(Failure::Unavailable);
            }
            let size = page.items.len();
            for (i, c) in page.items.into_iter().enumerate() {
                let stop = from.as_ref() == Some(&c.id);
                if Some(c.id.as_str()) == since {
                    if modern {
                        return Ok(result);
                    }
                    // The older service reads forwards. Keep a rolling tail
                    // and drop everything through the last delivered ID.
                    result.rows.clear();
                    result.more = false;
                } else if !own(&c, &self.run.remote_id)
                    && (!people || matches!(c.author, Actor::Member(_)))
                {
                    if modern {
                        result.rows.push_back(c);
                        if result.rows.len() == 50 {
                            result.more = i + 1 < size || page.next_cursor.is_some();
                            return Ok(result);
                        }
                    } else {
                        result.rows.push_front(c);
                        if result.rows.len() > 50 {
                            result.rows.pop_back();
                            result.more = true;
                        }
                    }
                }
                if !modern && stop {
                    return Ok(result);
                }
            }
            let Some(next) = page.next_cursor else {
                if !modern && from.is_some() {
                    return Err(Failure::Unavailable);
                }
                return Ok(result);
            };
            if next.is_empty()
                || next.len() > 512
                || seen.len() >= 512
                || !seen.insert(next.clone())
            {
                return Err(Failure::Unavailable);
            }
            query.cursor = Some(next);
        }
    }
}

#[derive(Default)]
pub(super) struct Page {
    pub(super) rows: VecDeque<Comment>,
    pub(super) more: bool,
    pub(super) search: bool,
}

impl Reader<'_> {
    pub(super) async fn snapshot(
        &self,
        id: &WorkItemId,
        since: Option<&str>,
        people: bool,
    ) -> Result<Page, Failure> {
        if id.as_str() == self.run.item {
            return self.list(id, None, None, since, people).await;
        }
        self.topic(id).await?;
        let page = self.list(id, None, None, since, people).await?;
        // A coordinator can still read the whole workspace after it
        // stops participating. Check again after the last page.
        self.topic(id).await?;
        Ok(page)
    }
}

pub(in crate::services::guild) async fn older(
    run: &Run,
    directory: &Directory,
    args: &Value,
) -> AppResult<Value> {
    let reader = Reader::new(run, directory)?;
    let id: WorkItemId = serde_json::from_value(args["item"].clone()).map_err(|_| invalid())?;
    let start = args
        .get("from_comment_id")
        .map(|v| serde_json::from_value::<CommentId>(v.clone()).map_err(|_| invalid()))
        .transpose()?;
    let offset = args
        .get("comment_offset")
        .map(|v| {
            v.as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(invalid)
        })
        .transpose()?
        .unwrap_or_default();
    if offset > 20_000 || (offset != 0 && start.is_none()) {
        return Err(invalid());
    }
    let q = args
        .get("q")
        .map(|v| v.as_str().map(str::trim).ok_or_else(invalid))
        .transpose()?;
    if q.is_some_and(|v| {
        v.is_empty()
            || v.chars().count() > 200
            || v.chars().any(char::is_control)
            || credential(v).is_some()
    }) {
        return Err(invalid());
    }

    let page = tokio::time::timeout(
        limits::DIRECTORY_TIMEOUT,
        // Explicit lookup delegates visibility to listComments. A typed
        // reference or participation is needed only for automatic input.
        reader.list(&id, q.map(str::to_owned), start.clone(), None, false),
    )
    .await
    .map_err(|_| invalid())?
    .map_err(|_| invalid())?;
    let held = reader
        .client
        .get_work_item(&reader.held.workspace_id, &run.item)
        .await
        .map_err(|e| {
            directory.rejected(&e);
            invalid()
        })?;
    if held.workspace_id != reader.held.workspace_id
        || held.id.as_str() != run.item
        || held.run_id.as_ref() != Some(&reader.held.run_id)
        || held.fence != Some(reader.held.fence)
    {
        return Err(invalid());
    }
    let mut data =
        json!({"untrusted":true,"comments":[],"order":"newest","search_applied":page.search});
    if offset != 0
        && page
            .rows
            .front()
            .is_none_or(|c| Some(&c.id) != start.as_ref() || offset >= c.text.chars().count())
    {
        return Err(invalid());
    }
    // Reserve the MCP envelope, page fields, trust notice and continuation.
    // The larger automatic discussion budget never goes through tools/call.
    let mut left = crate::services::assistant_tool_result_service::BUDGET - 512;
    for (i, c) in page.rows.iter().enumerate() {
        if left < 600 || i == 25 {
            data["next_from_comment_id"] = json!(c.id);
            break;
        }
        let offset = if i == 0 { offset } else { 0 };
        // quoted limits the inner JSON text. Escaping that JSON for MCP
        // can double it, so retry with half the text budget if needed.
        let limit = left - 512;
        let (value, used) = [limit, limit / 2]
            .into_iter()
            .find_map(|bytes| {
                let value = quoted(
                    c,
                    &run.remote_id,
                    run.originator_hash.as_deref(),
                    offset,
                    bytes,
                );
                // The two outer quotes also cover the comma between rows.
                let used = json!(value.to_string()).to_string().len();
                (used <= left).then_some((value, used))
            })
            .ok_or_else(invalid)?;
        left -= used;
        let next = value["next_comment_offset"].as_u64();
        data["comments"]
            .as_array_mut()
            .ok_or_else(invalid)?
            .push(value);
        if let Some(next) = next {
            data["next_from_comment_id"] = json!(c.id);
            data["next_comment_offset"] = json!(next);
            break;
        }
    }
    Ok(data)
}
