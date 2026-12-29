//! A page can have a continuation after scanning only non-matches.
//! Preserve that continuation even if the bounded read found nothing.
use super::*;
use guild_client::contract::work::WorkItemQuery;

pub(crate) struct Search {
    query: WorkItemQuery,
    seen: Vec<String>,
    room: u32,
}

impl Search {
    pub(crate) fn normalized(q: &str) -> String {
        let key = q.split_once('-').is_some_and(|(prefix, n)| {
            (1..=10).contains(&prefix.len())
                && prefix.as_bytes()[0].is_ascii_alphabetic()
                && prefix.bytes().all(|c| c.is_ascii_alphanumeric())
                && !n.is_empty()
                && n.bytes().all(|c| c.is_ascii_digit())
        });
        if key {
            q.to_ascii_uppercase()
        } else {
            q.to_owned()
        }
    }
    pub(crate) fn new(
        input: &str,
        limit: u32,
        cursor: Option<String>,
        involves_id: Option<String>,
    ) -> Result<Self> {
        let q = terms(input)?;
        Ok(Self {
            query: WorkItemQuery {
                q: Some(Self::normalized(q)),
                order: Some(EventOrder::Newest),
                limit: Some(limit),
                cursor,
                involves_id,
                ..Default::default()
            },
            seen: Vec::new(),
            room: limit,
        })
    }
    pub(crate) fn query(&self) -> &WorkItemQuery {
        &self.query
    }
    pub(crate) fn advance(&mut self, count: usize, next: Option<String>) -> Result<bool> {
        if count > self.room as usize {
            return Err(Error::Unavailable);
        }
        self.room -= count as u32;
        self.query.limit = Some(self.room);
        self.seen.push(self.query.cursor.take().unwrap_or_default());
        let Some(next) = next else { return Ok(false) };
        if next.is_empty() || next.len() > 512 || self.seen.contains(&next) {
            return Err(Error::Unavailable);
        }
        self.query.cursor = Some(next);
        Ok(self.room > 0 && self.seen.len() < 5)
    }
    pub(crate) fn cursor(self) -> Option<String> {
        self.query.cursor
    }
}

fn terms(input: &str) -> Result<&str> {
    let q = input.trim();
    if q.is_empty()
        || input.chars().count() > 200
        || input.chars().any(char::is_control)
        || crate::services::assistant_team_service::looks_secret(input)
    {
        return Err(Error::Invalid);
    }
    Ok(q)
}

// The cursor is bound to the discussion, its search and the starting
// comment. Never silently retry a rejected filter as an unfiltered read.
pub(super) async fn comments(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    item: &WorkItemId,
    q: Option<String>,
    from_comment_id: Option<CommentId>,
    cursor: Option<String>,
) -> Result<Value> {
    let mut query = guild_client::contract::work::CommentQuery {
        q: q.as_deref().map(terms).transpose()?.map(str::to_owned),
        cursor,
        from_comment_id,
        ..Default::default()
    };
    if !contract::available(state).await {
        return Err(Error::Changed);
    }
    let mut seen = Vec::new();
    loop {
        let mut req = call(state, "listComments", Some(ws), Some(Resource::Item(item)))?;
        query.limit = Some(PAGE_SIZE as u32);
        req.request = req.request.query(&query);
        let bytes = contract::checked(state, req.send(state, person).await).await?;
        let page = checked_page::<Comment>(&bytes)?;
        seen.push(query.cursor.take().unwrap_or_default());
        if let Some(next) = &page.next_cursor
            && (next.is_empty() || seen.contains(next))
        {
            return Err(Error::Unavailable);
        }
        if page.next_cursor.is_none() || !page.items.is_empty() || seen.len() >= 5 {
            return value(page);
        }
        query.cursor = page.next_cursor;
    }
}

pub(super) async fn board(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    q: &str,
    cursor: Option<String>,
) -> Result<Value> {
    let mut scan = Search::new(q, PAGE_SIZE as u32, cursor, None)?;
    let mut items = Vec::new();
    let mut as_of = None;
    loop {
        let mut req = call(state, "listWorkItems", Some(ws), None)?;
        req.request = req.request.query(scan.query());
        let page = checked_page::<Item>(&req.send(state, person).await?)?;
        if as_of.is_none() {
            as_of = page.as_of;
        }
        let more = scan.advance(page.items.len(), page.next_cursor)?;
        items.extend(page.items);
        if !more {
            break;
        }
    }
    let mut data = value(Page {
        items,
        next_cursor: scan.cursor(),
        as_of,
    })?;
    use crate::services::guild::capacity::{Surface, annotate};
    Box::pin(annotate(
        state,
        ws.as_str(),
        Some(&person.user.to_string()),
        Surface::Items,
        &mut data,
    ))
    .await?;
    Ok(data)
}

#[test]
fn search_fills_a_short_page_and_keeps_a_bounded_continuation() {
    let mut s = Search::new(" ops-42 ", 3, None, None).unwrap();
    assert_eq!(s.query().q.as_deref(), Some("OPS-42"));
    assert!(s.advance(1, Some("2".into())).unwrap());
    assert_eq!(s.query().limit, Some(2));
    for i in 3..=6 {
        assert_eq!(s.advance(0, Some(i.to_string())).unwrap(), i < 6);
    }
    assert_eq!(s.cursor().as_deref(), Some("6"));
    let mut s = Search::new("价格 问题", 2, Some("prev".into()), None).unwrap();
    assert_eq!(s.query().q.as_deref(), Some("价格 问题"));
    assert!(s.advance(0, Some("b".into())).unwrap());
    assert!(s.advance(1, Some("prev".into())).is_err());
}
