//! Personal requests. Guild supplies the live recipient and visible work.
//! A local receipt alone never grants a Review link.
use super::*;
use crate::{
    models::{assistant_acknowledgement, guild_run, org_membership},
    services::{
        feature_flag_service as flags,
        guild::{self, capacity, requester::goals::label},
    },
};
use bson::{Document, doc};
use futures::TryStreamExt;
use guild_client::contract::{
    ask::{Ask, AskQuery, StopReason},
    inbox::{InboxEntry, InboxQuery, InboxReason, InboxState},
    view::Team,
    work::WorkItem,
};
use std::collections::{HashMap, HashSet};

pub(crate) async fn enabled(state: &AppState, viewer: &str) -> Result<bool> {
    Ok(state.guild.is_some()
        && flags::personal_flag_enabled(&state.db, viewer, flags::ASSISTANT_GUILD_FLAG_KEY).await?)
}

fn participant(role: Role) -> bool {
    matches!(role, Role::Owner | Role::Admin | Role::Member)
}

// Both scopes are necessary. A passed-on question can have no item.
// The default order is oldest first. Restrict busy pages to this recipient.
async fn asks(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    member: &MemberId,
    first: &[u8],
    partial: &mut bool,
) -> Result<Vec<Ask>> {
    let mut seen = HashSet::new();
    let mut rows = vec![];
    for wide in [false, true] {
        let mut query = AskQuery {
            to_id: Some(member.to_string()),
            to_coordinator: wide,
            state: Some(AskState::Open),
            limit: Some(200),
            ..Default::default()
        };
        // An unfiltered cursor cannot continue a recipient-filtered read.
        let mut page = (!wide)
            .then(|| checked_page::<Ask>(first))
            .transpose()?
            .filter(|page| page.next_cursor.is_none());
        for _ in 0..3 {
            let current: Page<Ask> = if let Some(page) = page.take() {
                page
            } else {
                let mut req = call(state, "listAsks", Some(ws), None)?;
                req.request = req.request.query(&query);
                parse(&req.send(state, person).await?)?
            };
            if current.items.len() > 200 {
                return Err(Error::Unavailable);
            }
            map::check_page(0, current.next_cursor.as_deref(), query.cursor.as_deref())?;
            for ask in current.items {
                if ask.state != AskState::Open
                    || !matches!(&ask.to, Party::Member(id) if id == member)
                    || !seen.insert(ask.id.clone())
                {
                    continue;
                }
                if matches!(ask.body, AskBody::Unknown)
                    || (ask.work_item_id.is_none() && !matches!(ask.body, AskBody::Question { .. }))
                {
                    *partial = true;
                    continue;
                }
                rows.push(ask);
            }
            query.cursor = current.next_cursor;
            if query.cursor.is_none() {
                break;
            }
        }
        *partial |= query.cursor.is_some();
    }
    rows.sort_by_key(|a| a.created_at);
    Ok(rows)
}

struct Card {
    item: WorkItemId,
    id: String,
    since: chrono::DateTime<chrono::Utc>,
    service: Option<String>,
    operation: Option<crate::models::assistant_acknowledgement::CardLine>,
}

// Fetch only candidate identifiers and display fields. Recheck each against
// the current work and the exact personal share or organization reviewer.
async fn candidates(
    state: &AppState,
    viewer: &str,
    ids: &[WorkspaceId],
    partial: &mut bool,
) -> Result<HashMap<WorkspaceId, Vec<Card>>> {
    let mut cards = HashMap::new();
    let Some(config) = &state.guild else {
        return Ok(cards);
    };
    let orgs = state
        .db
        .collection::<Document>(org_membership::COLLECTION_NAME)
        .distinct(
            "org_user_id",
            doc! {"member_user_id":viewer,"revoked_at":null},
        )
        .await
        .map_err(|_| Error::Unavailable)?;
    let mut cursor=state.db.collection::<Document>(guild_run::COLLECTION_NAME).aggregate([
        doc!{"$match":{"runtime_id":&config.runtime_id,"workspace_id":{"$in":ids.iter().map(WorkspaceId::as_str).collect::<Vec<_>>()},
            "phase":"waiting","reason":guild::worker::authorization::WAIT,"card":{"$type":"string"},
            "answered":{"$ne":true},"revoked":{"$ne":true},
            "$or":[{"user_id":viewer,"owner_kind":{"$ne":"organization"}},{"user_id":{"$in":orgs},"owner_kind":"organization"}]}},
        doc!{"$lookup":{"from":assistant_acknowledgement::COLLECTION_NAME,"localField":"card","foreignField":"_id",
            "as":"request","pipeline":[{"$match":{"status":"pending","expires_at":{"$gt":bson::DateTime::now()}}},
                {"$project":{"created_at":1,"service_name":1,"lines":{"$slice":[{"$ifNull":["$confirmation.presentation.lines",[]]},1]}}}]}},
        doc!{"$unwind":"$request"},
        doc!{"$project":{"item":1,"card":1,"workspace_id":1,"request":1}},
        doc!{"$sort":{"request.created_at":1,"_id":1}},
        doc!{"$limit":(PAGE_SIZE+1) as i64},
    ]).await.map_err(|_|Error::Unavailable)?;
    let mut seen = HashSet::new();
    while let Some(row) = cursor.try_next().await.map_err(|_| Error::Unavailable)? {
        if seen.len() == PAGE_SIZE {
            *partial = true;
            break;
        }
        let read = || {
            let ws = WorkspaceId::try_from(row.get_str("workspace_id").ok()?.to_owned()).ok()?;
            let request = row.get_document("request").ok()?;
            Some((
                ws,
                Card {
                    item: WorkItemId::try_from(row.get_str("item").ok()?.to_owned()).ok()?,
                    id: row.get_str("card").ok()?.to_owned(),
                    since: request.get_datetime("created_at").ok()?.to_chrono(),
                    operation: request
                        .get_array("lines")
                        .ok()?
                        .first()
                        .and_then(|v| bson::from_bson(v.clone()).ok()),
                    service: request.get_str("service_name").ok().map(str::to_owned),
                },
            ))
        };
        let Some((ws, card)) = read() else {
            *partial = true;
            continue;
        };
        if seen.insert(card.id.clone()) {
            cards.entry(ws).or_insert_with(Vec::new).push(card);
        }
    }
    Ok(cards)
}

enum Reader<'a> {
    Page(Person),
    Chat(&'a delegated::WorkspaceFacts<'a>),
}
impl Reader<'_> {
    async fn item(&self, state: &AppState, ws: &WorkspaceId, id: &WorkItemId) -> Result<WorkItem> {
        let w: WorkItem = match self {
            Self::Page(person) => parse(
                &call(state, "getWorkItem", Some(ws), Some(Resource::Item(id)))?
                    .send(state, *person)
                    .await?,
            )?,
            Self::Chat(m) => m.item(id.as_str()).await?,
        };
        if w.workspace_id != *ws || w.id != *id {
            return Err(Error::Unavailable);
        }
        Ok(w)
    }
}

async fn permissions(
    state: &AppState,
    viewer: &str,
    ws: &WorkspaceId,
    reader: Reader<'_>,
    cards: Vec<Card>,
    partial: &mut bool,
) -> Result<Vec<Value>> {
    if cards.is_empty() {
        return Ok(vec![]);
    }
    let mut work = vec![];
    let mut visible = vec![];
    for card in &cards {
        let Ok(w) = reader.item(state, ws, &card.item).await else {
            *partial = true;
            continue;
        };
        visible.push(
            json!({"id":w.id,"status":w.status,"waiting_for":w.waiting_for,"assignee":w.assignee}),
        );
        work.push(w);
    }
    let mut page = json!({"items":visible});
    Box::pin(capacity::annotate(
        state,
        ws.as_str(),
        Some(viewer),
        capacity::Surface::Items,
        &mut page,
    ))
    .await?;
    let mut rows = vec![];
    for (index, w) in work.iter().enumerate() {
        let review = &page["items"][index]["approval_review"];
        let Some(card) = cards
            .iter()
            .find(|c| c.item == w.id && review["card"] == c.id)
        else {
            continue;
        };
        let mut row = json!({"kind":"permission","created_at":card.since});
        let mut shortened = false;
        card_sentence(
            &mut row,
            None,
            card.service.as_deref(),
            card.operation.as_ref(),
            &mut shortened,
        );
        work_fields(&mut row, w, &mut shortened);
        match reader {
            Reader::Page(_) => row["approval_review"] = review.clone(),
            Reader::Chat(m) => {
                row["workspace_id"] = json!(ws);
                row["workspace_name"] = json!(label(&m.info().name, 100, &mut shortened));
                *partial |= shortened;
                row["review_url"] = json!(format!(
                    "{}/assistant/workspaces?workspace={ws}&item={}",
                    state.config.frontend_url.trim_end_matches('/'),
                    w.id
                ));
            }
        }
        rows.push(row);
    }
    Ok(rows)
}

pub(crate) async fn chat_permissions(
    state: &AppState,
    viewer: &str,
    m: &delegated::WorkspaceFacts<'_>,
    partial: &mut bool,
) -> Result<Vec<Value>> {
    let ws = &m.info().id;
    let mut pending = candidates(state, viewer, std::slice::from_ref(ws), partial).await?;
    Box::pin(permissions(
        state,
        viewer,
        ws,
        Reader::Chat(m),
        pending.remove(ws).unwrap_or_default(),
        partial,
    ))
    .await
}

// Both the page and workspace_answer use this projection. Only fixed copy
// becomes a translation key. The question and substitutions are plain data.
fn card_sentence(
    row: &mut Value,
    body: Option<&AskBody>,
    service: Option<&str>,
    operation: Option<&crate::models::assistant_acknowledgement::CardLine>,
    partial: &mut bool,
) {
    if let Some(op) =
        operation.filter(|op| matches!(op.template.as_str(), "{{name}} · {{detail}}" | "{{name}}"))
    {
        row["values"] = json!({"name":op.name,"detail":op.detail});
        row["template"] = json!(op.template);
        row["sentence"] = json!(crate::services::assistant_card_text::render(op));
        return;
    }
    let template = match body {
        Some(AskBody::Question { text, .. }) => {
            row["sentence"] = json!(label(text, 180, partial));
            return;
        }
        Some(AskBody::Review { .. }) => "Review the result",
        Some(AskBody::Routing { .. }) => "Choose a worker",
        Some(AskBody::Decision { reason, detail, .. }) => {
            row["reason"] = json!(reason);
            if let Some(text) = detail.as_deref().filter(|s| !s.trim().is_empty()) {
                row["detail"] = json!(label(text, 180, partial));
            }
            stop(*reason).unwrap_or("Decision needed")
        }
        Some(AskBody::Unknown) => "Review",
        None => {
            if let Some(name) = service.filter(|s| !s.trim().is_empty()) {
                row["values"] = json!({"name":label(name, 80, partial)});
                "Permission to use {{name}}"
            } else {
                "Review permission"
            }
        }
    };
    let mut sentence = template.to_owned();
    if let Some(name) = row["values"]["name"].as_str() {
        sentence = template.replace("{{name}}", name);
    }
    if let Some(detail) = row["detail"].as_str() {
        sentence.push(' ');
        sentence.push_str(detail);
    }
    if sentence != template {
        row["template"] = json!(template);
    }
    row["sentence"] = json!(sentence);
}

pub(crate) fn stop(reason: StopReason) -> Result<&'static str> {
    use guild::refusals;
    Ok(match reason {
        StopReason::BlockerFailed => "A task this work depends on failed.",
        StopReason::Declined => "The assignee declined this work.",
        StopReason::AssigneeGone => "The assignee is no longer available.",
        StopReason::NoReviewer => "No independent reviewer is available.",
        _ => refusals::message(refusals::code(Some(reason))).ok_or(Error::Invalid)?,
    })
}

pub(crate) fn ask_fields(row: &mut Value, ask: &Ask, partial: &mut bool) {
    row["created_at"] = json!(ask.created_at);
    card_sentence(row, Some(&ask.body), None, None, partial);
    if let Some(Party::Agent(id)) = &ask.escalated_from {
        row["previous_agent"] = json!(id);
    }
}
pub(crate) fn work_fields(row: &mut Value, w: &WorkItem, partial: &mut bool) {
    row["item"] = json!(w.id);
    row["key"] = json!(label(&w.key, 40, partial));
    row["title"] = json!(label(&w.title, 200, partial));
    if let Some(id) = w.department_id.as_ref().or(match &w.assignee {
        Some(Assignee::Department { id, .. }) => Some(id),
        _ => None,
    }) {
        row["department_id"] = json!(id);
    }
}

pub(crate) fn needs_team(row: &Value) -> bool {
    row["department_id"].is_string() || row["previous_agent"].is_string()
}
pub(crate) fn attribution(rows: &mut [Value], team: Option<&Team>, partial: &mut bool) {
    for row in rows.iter_mut().filter(|r| needs_team(r)) {
        let previous = row.as_object_mut().and_then(|r| r.remove("previous_agent"));
        let Some(team) = team else {
            *partial = true;
            continue;
        };
        let dept = team
            .departments
            .iter()
            .find(|d| row["department_id"] == d.id.as_str());
        if let Some(d) = dept {
            row["department"] = json!(label(&d.name, 100, &mut false));
        } else if row["department_id"].is_string() {
            *partial = true;
        }
        let Some(id) = previous else {
            continue;
        };
        let role = if team.coordinator.as_ref().is_some_and(|c| id == c.as_str()) {
            "coordinator"
        } else if dept
            .and_then(guild::team_leader)
            .as_ref()
            .and_then(|l| l.agent())
            .is_some_and(|a| id == a.as_str())
        {
            "lead"
        } else {
            continue;
        };
        if let Some(a) = team.agents.iter().find(|a| id == a.id.as_str()) {
            row["passed_by"] = json!(label(&a.name, 80, &mut false));
            row["passed_role"] = json!(role);
        } else {
            *partial = true;
        }
    }
}

pub(super) async fn page(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    bytes: &[u8],
) -> Result<Value> {
    let member = leave::membership(state, person, ws)
        .await?
        .filter(|m| m.role.is_some_and(participant))
        .ok_or(Error::Refused)?
        .member_id;
    let viewer = person.user.to_string();
    let mut partial = false;
    let mut pending = candidates(state, &viewer, std::slice::from_ref(ws), &mut partial).await?;
    let mut rows = Box::pin(permissions(
        state,
        &viewer,
        ws,
        Reader::Page(person),
        pending.remove(ws).unwrap_or_default(),
        &mut partial,
    ))
    .await?;
    let mine = asks(state, person, ws, &member, bytes, &mut partial).await?;
    let reader = Reader::Page(person);
    let mut ids = HashSet::new();
    let mut work = HashMap::new();
    let targets: Vec<_> = mine
        .iter()
        .filter_map(|a| a.work_item_id.as_ref())
        .filter(|id| ids.insert((*id).clone()))
        .take(PAGE_SIZE)
        .collect();
    for id in targets {
        if let Ok(w) = reader.item(state, ws, id).await {
            work.insert(w.id.clone(), w);
        } else {
            partial = true;
        }
    }
    // Shortened text is complete on the work page. It is not a failed check.
    let mut shortened = false;
    for ask in &mine {
        let kind = match ask.body {
            AskBody::Question { .. } => "question",
            AskBody::Review { .. } => "review",
            AskBody::Routing { .. } => "routing",
            AskBody::Decision { .. } => "decision",
            AskBody::Unknown => continue,
        };
        let mut row = json!({"kind":kind,"ask_id":ask.id});
        if let Some(id) = &ask.work_item_id {
            row["item"] = json!(id);
            if let Some(w) = work.get(id) {
                if matches!(
                    w.status,
                    Status::Completed | Status::Failed | Status::Canceled | Status::Rejected
                ) || (kind == "review"
                    && matches!(
                        w.review,
                        guild_client::contract::work::ReviewPolicy::Unknown
                    ))
                {
                    partial = true;
                    continue;
                }
                work_fields(&mut row, w, &mut shortened);
            } else {
                partial = true;
            }
        }
        ask_fields(&mut row, ask, &mut shortened);
        rows.push(row);
    }
    if rows.iter().any(needs_team) {
        let mut req = call(state, "getTeam", Some(ws), None)?;
        req.request = req.request.query(&[("limit", 200)]);
        let team: Result<Team> = req
            .send(state, person)
            .await
            .and_then(|bytes| parse(&bytes));
        attribution(&mut rows, team.as_ref().ok(), &mut partial);
    }
    sort(&mut rows);
    Ok(json!({"member":member,"partial":partial,"items":rows}))
}

pub(crate) fn sort(rows: &mut [Value]) {
    rows.sort_by_key(|r| {
        r["created_at"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    });
}

// The subject inbox spans all memberships. Read and unread asks both need
// an answer. Never visit a discoverable workspace to count its requests.
pub(super) async fn counts(state: &AppState, person: Person, places: &mut [Place]) -> Result<bool> {
    let mut query = InboxQuery {
        limit: Some(200),
        ..Default::default()
    };
    let mut asks = HashMap::<WorkspaceId, HashSet<AskId>>::new();
    let mut cursors = HashSet::new();
    for _ in 0..5 {
        let mut req = call(state, "listInbox", None, None)?;
        req.request = req.request.query(&query);
        let page: Page<InboxEntry> = parse(&req.send(state, person).await?)?;
        if page.items.len() > 200 {
            return Err(Error::Unavailable);
        }
        for notice in page.items {
            if notice.reason == InboxReason::Ask
                && matches!(notice.state, InboxState::Read | InboxState::Unread)
            {
                asks.entry(notice.workspace_id)
                    .or_default()
                    .insert(notice.ask_id.ok_or(Error::Unavailable)?);
            }
        }
        query.cursor = page.next_cursor;
        let Some(next) = &query.cursor else {
            break;
        };
        if next.is_empty() || next.len() > 512 || !cursors.insert(next.clone()) {
            return Err(Error::Unavailable);
        }
    }
    if query.cursor.is_some() {
        return Err(Error::Unavailable);
    }
    let viewer = person.user.to_string();
    let eligible = |p: &Place| p.entered && p.state == Lifecycle::Active && participant(p.role);
    let ids: Vec<_> = places
        .iter()
        .filter(|p| eligible(p))
        .map(|p| p.id.clone())
        .collect();
    let mut partial = false;
    let mut pending = candidates(state, &viewer, &ids, &mut partial).await?;
    if partial {
        return Err(Error::Unavailable);
    }
    for place in places.iter_mut().filter(|p| eligible(p)) {
        let mut count = asks.remove(&place.id).map_or(0, |ids| ids.len());
        if let Some(cards) = pending.remove(&place.id) {
            let mut cut = false;
            let reviews = Box::pin(permissions(
                state,
                &viewer,
                &place.id,
                Reader::Page(person),
                cards,
                &mut cut,
            ))
            .await?;
            if cut {
                partial = true;
                continue;
            }
            count += reviews.len();
        }
        place.needs_you = Some(count);
    }
    Ok(partial)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_sentences_keep_substitutions_and_untrusted_details_separate() {
        for (body, expected) in [
            (
                json!({"kind":"question","text":"Which branch?","choices":[]}),
                "Which branch?",
            ),
            (
                json!({"kind":"review","run_id":"run_00000000000000000000000000","round":1}),
                "Review the result",
            ),
            (json!({"kind":"routing"}), "Choose a worker"),
            (
                json!({"kind":"decision","reason":"revisions","options":["continue"],"detail":"Try again."}),
                "The revision limit was reached. Try again.",
            ),
        ] {
            let mut row = json!({});
            let mut partial = false;
            card_sentence(
                &mut row,
                Some(&serde_json::from_value(body).unwrap()),
                None,
                None,
                &mut partial,
            );
            assert_eq!(row["sentence"], expected);
            assert!(!partial);
        }
        let mut row = json!({});
        let mut partial = false;
        let op = crate::services::assistant_card_text::line(
            "{{name}} · {{detail}}",
            "List repository issues",
            "acme/docs",
        );
        card_sentence(&mut row, None, None, Some(&op), &mut partial);
        assert_eq!(row["sentence"], "List repository issues · acme/docs");
        assert_eq!(row["values"]["detail"], "acme/docs");
        let mut row = json!({});
        card_sentence(&mut row, None, Some("GitHub"), None, &mut partial);
        assert_eq!(row["sentence"], "Permission to use GitHub");
        assert_eq!(row["template"], "Permission to use {{name}}");
        assert_eq!(row["values"]["name"], "GitHub");
        card_sentence(
            &mut row,
            None,
            Some(&"a\nb".repeat(100)),
            None,
            &mut partial,
        );
        assert!(!row["sentence"].as_str().unwrap().contains('\n'));
        assert!(partial);
    }
}
