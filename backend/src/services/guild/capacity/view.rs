//! Enrich only visible, already projected rows. No counters, identities or
//! restart estimates from another person's queue cross the response boundary.
use super::*;
use crate::AppState;
use futures::TryStreamExt;
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(crate) enum Surface {
    Item,
    Items,
    Facts,
    Agents,
    Team,
    Activity,
    Questions,
}

impl Surface {
    pub(super) fn rows(self, page: &mut Value) -> &mut [Value] {
        if matches!(self, Self::Item) {
            return std::slice::from_mut(page);
        }
        let key = if matches!(self, Self::Team) {
            "agents"
        } else {
            "items"
        };
        page.get_mut(key)
            .and_then(Value::as_array_mut)
            .map_or(&mut [], Vec::as_mut_slice)
    }
    fn key(self) -> &'static str {
        match self {
            Self::Agents | Self::Team => "remote_id",
            Self::Questions => "ask",
            _ => "item",
        }
    }
    fn id(self, row: &Value) -> Option<&str> {
        match self {
            Self::Activity => row["item"]["id"].as_str(),
            Self::Item | Self::Items | Self::Facts
                if !matches!(
                    row["status"].as_str(),
                    Some("queued" | "waiting" | "in_review" | "working")
                ) =>
            {
                None
            }
            Self::Questions if row["state"] != "open" => None,
            _ => row["id"].as_str(),
        }
    }
}

#[derive(Deserialize)]
struct Stored {
    reason: Reason,
    until: Option<DateTime>,
}

fn project(wait: Stored, budget: Budget, kind: OwnerKind, own: bool) -> Value {
    let mut result = json!({"work":match budget {Budget::Work=>"start",Budget::Questions=>"question"},
        "reason":match wait.reason {
            Reason::Busy=>"busy",
            _ if !own=>"owner_limit",
            other=>other.code(),
        }
    });
    if own && wait.reason != Reason::Busy {
        result["limit"] = json!(budget.limit(kind, wait.reason));
        if let Some(t) = wait.until {
            result["resumes_at"] = json!(t.to_chrono());
        }
    }
    result
}

pub(crate) async fn annotate(
    state: &AppState,
    workspace: &str,
    viewer: Option<&str>,
    surface: Surface,
    page: &mut Value,
) -> AppResult<()> {
    let Some(config) = &state.guild else {
        return Ok(());
    };
    let rows = surface.rows(page);
    Box::pin(service_jobs(
        &state.db,
        &config.runtime_id,
        workspace,
        viewer,
        surface,
        rows,
    ))
    .await?;
    Box::pin(parts(
        &state.db,
        &config.runtime_id,
        workspace,
        surface,
        rows,
    ))
    .await?;
    let review_enabled = if let Some(viewer) = viewer
        && matches!(surface, Surface::Item | Surface::Items)
        && rows.iter().any(|row| permission_wait(row, None))
        && Box::pin(super::super::registration::enabled(&state.db, viewer)).await?
    {
        Box::pin(approvals(
            state,
            &config.runtime_id,
            workspace,
            viewer,
            surface,
            rows,
        ))
        .await?;
        true
    } else {
        false
    };
    let ids: Vec<_> = rows.iter().filter_map(|r| surface.id(r)).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let key = surface.key();
    let mut waits = HashMap::new();
    let mut administration = HashMap::new();
    for (budget, collection, phase) in [
        (Budget::Work, guild_run::COLLECTION_NAME, "offered"),
        (Budget::Questions, guild_answer::COLLECTION_NAME, "pending"),
    ] {
        if matches!((surface, budget), (Surface::Questions, Budget::Work)) {
            continue;
        }
        let filter = doc! {"runtime_id":&config.runtime_id,"workspace_id":workspace,"phase":phase,
        "revoked":{"$ne":true},"local_wait.reason":{"$type":"string"},key:{"$in":ids.clone()}};
        let mut cursor=state.db.collection::<Document>(collection).aggregate([
            doc!{"$match":filter},
            doc!{"$sort":{"sequence":-1}},
            doc!{"$group":{"_id":format!("${key}"),"agent":{"$first":"$remote_id"},"owner":{"$first":"$user_id"},"owner_kind":{"$first":"$owner_kind"},"wait":{"$first":"$local_wait"}}},
        ]).await?;
        while let Some(row) = cursor.try_next().await? {
            let (Ok(id), Ok(owner), Ok(wait)) = (
                row.get_str("_id"),
                row.get_str("owner"),
                row.get_document("wait"),
            ) else {
                continue;
            };
            let Ok(wait) = bson::from_document::<Stored>(wait.clone()) else {
                continue;
            };
            if wait.until.is_some_and(|until| until <= DateTime::now()) {
                continue;
            }
            let agent = row.get_str("agent").ok();
            let Some(visible) = rows.iter().find(|r| surface.id(r) == Some(id)) else {
                continue;
            };
            let assigned = match (surface, budget) {
                (Surface::Item | Surface::Items | Surface::Facts, Budget::Work) => {
                    if visible["status"] != "queued" || visible["assignee"]["type"] == "member" {
                        continue;
                    }
                    visible["assignee"]["id"]
                        .as_str()
                        .filter(|_| visible["assignee"]["type"] == "agent")
                        .or_else(|| visible["assigned_to"]["agent"].as_str())
                }
                (Surface::Questions, _) => visible["to"]["id"].as_str(),
                (Surface::Agents | Surface::Team, _) => {
                    if visible["runtime_id"]
                        .as_str()
                        .is_some_and(|id| id != config.runtime_id)
                    {
                        continue;
                    }
                    None
                }
                _ => None,
            };
            if assigned.is_some() && assigned != agent {
                continue;
            }
            let (kind, own) = if row.get_str("owner_kind").ok() == Some("organization") {
                let admin = match viewer {
                    Some(viewer) => match administration.entry(owner.to_owned()) {
                        std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                        std::collections::hash_map::Entry::Vacant(entry) => *entry.insert(
                            crate::services::org_service::is_admin(&state.db, viewer, owner)
                                .await?,
                        ),
                    },
                    None => false,
                };
                (OwnerKind::Organization, admin)
            } else {
                (OwnerKind::Person, viewer == Some(owner))
            };
            let detail = project(wait, budget, kind, own);
            let entry = waits.entry(id.to_owned()).or_insert_with(|| detail.clone());
            if entry["reason"] == "busy" {
                *entry = detail;
            }
        }
    }
    let mut pending = Vec::new();
    for (collection, work) in [
        (guild_run::COLLECTION_NAME, "start"),
        (guild_answer::COLLECTION_NAME, "question"),
    ] {
        if work == "start" && matches!(surface, Surface::Questions) {
            continue;
        }
        let mut filter = doc! {"workspace_id":workspace,"runtime_id":&config.runtime_id,"owner_kind":"organization",
        "revoked":{"$ne":true},key:{"$in":&ids}};
        if work == "start" {
            filter.extend(doc! {"$or":[
                {"phase":{"$in":["waiting","offered"]}},
                {"phase":{"$in":["settled","finishing"]},"delivery_wait_at":{"$type":"date"}}
            ]});
        } else {
            filter.extend(doc! {"phase":"pending"});
        }
        let mut cursor = state
            .db
            .collection::<Document>(collection)
            .find(filter)
            .projection(
                doc! {key:1,"answered":1,"delivery_wait_at":1,"card":1,"credit_wait":1,
                "credit_reason":1,"user_id":1,"remote_id":1,"agent_id":1,"generation":1},
            )
            .await?;
        while let Some(row) = cursor.try_next().await? {
            let Ok(id) = row.get_str(key) else { continue };
            let Some(visible) = rows.iter().find(|r| surface.id(r) == Some(id)) else {
                continue;
            };
            if (matches!(surface, Surface::Agents | Surface::Team)
                && visible["runtime_id"]
                    .as_str()
                    .is_some_and(|id| id != config.runtime_id))
                || visible["assignee"]["type"] == "member"
                || (visible["assignee"]["type"] == "agent"
                    && visible["assignee"]["id"].as_str() != row.get_str("remote_id").ok())
                || (visible["to"]["type"] == "agent"
                    && visible["to"]["id"].as_str() != row.get_str("remote_id").ok())
            {
                continue;
            }
            pending.push((row, work));
        }
    }
    // Offers and questions may arrive after a publication was suspended.
    // Read the decision for their exact share and generation on this page.
    let mut suspended = std::collections::HashSet::new();
    if !pending.is_empty() {
        let agents = pending
            .iter()
            .filter_map(|(row, _)| row.get_str("agent_id").ok())
            .collect::<Vec<_>>();
        let mut shares = state
            .db
            .collection::<Document>(crate::models::guild_share::COLLECTION_NAME)
            .find(
                doc! {"workspace_id":workspace,"runtime_id":&config.runtime_id,"desired":true,
                "agent_id":{"$in":agents},"organization.requires_confirmation":true},
            )
            .projection(doc! {"agent_id":1,"user_id":1,"remote_id":1,"generation":1})
            .await?;
        while let Some(s) = shares.try_next().await? {
            if let (Ok(agent), Ok(owner), Ok(remote), Ok(generation)) = (
                s.get_str("agent_id"),
                s.get_str("user_id"),
                s.get_str("remote_id"),
                s.get_i64("generation"),
            ) {
                suspended.insert((
                    agent.to_owned(),
                    owner.to_owned(),
                    remote.to_owned(),
                    generation,
                ));
            }
        }
    }
    let mut names = HashMap::new();
    let owners: Vec<_> = pending
        .iter()
        .filter_map(|(r, _)| r.get_str("user_id").ok())
        .collect();
    if !owners.is_empty() {
        let mut orgs = state
            .db
            .collection::<Document>(crate::models::user::COLLECTION_NAME)
            .find(doc! {"_id":{"$in":owners},"user_type":"org","is_active":true})
            .projection(doc! {"display_name":1})
            .await?;
        while let Some(row) = orgs.try_next().await? {
            if let (Ok(id), Ok(name)) = (row.get_str("_id"), row.get_str("display_name")) {
                names.insert(id.to_owned(), name.to_owned());
            }
        }
    }
    let deadline = tokio::time::Instant::now() + limits::DIRECTORY_TIMEOUT;
    let mut reviewers = HashMap::new();
    let mut review_locators = HashMap::new();
    for (row, work) in &pending {
        let (Ok(id), Ok(owner)) = (row.get_str(key), row.get_str("user_id")) else {
            continue;
        };
        let confirmation = match (
            row.get_str("agent_id"),
            row.get_str("remote_id"),
            row.get_i64("generation"),
        ) {
            (Ok(agent), Ok(remote), Ok(generation)) => suspended.contains(&(
                agent.to_owned(),
                owner.to_owned(),
                remote.to_owned(),
                generation,
            )),
            _ => false,
        };
        if *work == "question"
            && waits
                .get(id)
                .is_some_and(|wait| !confirmation || wait["work"] == "start")
        {
            continue;
        }
        let wait = if confirmation {
            json!({"work":work,"reason":"needs_confirmation"})
        } else if row.get_datetime("delivery_wait_at").is_ok()
            || row.get_str("credit_reason") == Ok("publication")
        {
            json!({"work":work,"reason":"organization_wait"})
        } else if row.get_bool("credit_wait") == Ok(true) {
            let mut wait =
                json!({"reason":"organization_credit","work":work,"organization":names.get(owner)});
            let code = row
                .get_str("credit_reason")
                .ok()
                .and_then(super::super::credit::Reason::parse);
            if code == Some(super::super::credit::Reason::Retry) {
                wait["reason"] = json!("provider_retry");
            } else if let (Some(viewer), Ok(agent), Some(code)) =
                (viewer, row.get_str("agent_id"), code)
            {
                let allowed = match reviewers.entry((owner, agent)) {
                    std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                    std::collections::hash_map::Entry::Vacant(entry) => *entry.insert(
                        super::super::registration::manager(&state.db, viewer, agent)
                            .await
                            .is_ok_and(|(a, _)| a.user_id == owner),
                    ),
                };
                if allowed {
                    wait["funding"] = json!(code.code())
                }
            }
            wait
        } else if row.get_bool("answered") == Ok(true) {
            continue;
        } else if let Ok(card) = row.get_str("card") {
            let mine = if let Some(viewer) = viewer {
                tokio::time::timeout_at(
                    deadline,
                    Box::pin(super::super::worker::authorization::reviews::can_review(
                        state, viewer, card,
                    )),
                )
                .await
                .unwrap_or(false)
            } else {
                false
            };
            if mine
                && review_enabled
                && *work == "start"
                && let (Ok(agent), Ok(remote)) = (row.get_str("agent_id"), row.get_str("remote_id"))
            {
                review_locators.insert(
                    id.to_owned(),
                    (
                        remote.to_owned(),
                        json!({"card":card,"agent_id":agent,"organization_id":owner}),
                    ),
                );
            }
            json!({"work":work,"reason":if mine{"review"}else{"approval"}})
        } else {
            continue;
        };
        waits.insert(id.to_owned(), wait);
    }
    for row in rows {
        if let Some(id) = surface.id(row)
            && let Some(wait) = waits.get(id)
        {
            if wait["reason"] == "review"
                && let Some((agent, locator)) = review_locators.get(id)
                && permission_wait(row, Some(agent))
            {
                row["approval_review"] = locator.clone();
            }
            row["local_wait"] = wait.clone();
        }
    }
    Ok(())
}

// Work trees have a last holder instead of a waiting_for field. Neither
// assignment nor holder alone identifies a request.
fn permission_wait(row: &Value, agent: Option<&str>) -> bool {
    row["status"] == "waiting"
        && (row["waiting_for"]["type"] == "authorization"
            || (row.get("waiting_for").is_none() && row.get("holder").is_some()))
        && matches!(
            row["assignee"]["type"].as_str(),
            Some("agent" | "department")
        )
        && agent.is_none_or(|id| {
            [&row["assignee"], &row["holder"]].into_iter().all(|party| {
                party["type"] != "member" && (party["type"] != "agent" || party["id"] == id)
            })
        })
}

async fn approvals(
    state: &AppState,
    runtime: &str,
    workspace: &str,
    viewer: &str,
    surface: Surface,
    rows: &mut [Value],
) -> AppResult<()> {
    let ids: Vec<_> = rows
        .iter()
        .filter(|row| permission_wait(row, None))
        .filter_map(|row| surface.id(row))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    // Join only a pending card for the exact receipt and share. Project the
    // private link only for the owner. The card endpoint rechecks authority.
    let mut cursor = state.db.collection::<Document>(guild_run::COLLECTION_NAME).aggregate([
        doc! {"$match":{"runtime_id":runtime,"workspace_id":workspace,"item":{"$in":ids},
            "owner_kind":{"$ne":"organization"},"phase":"waiting",
            "reason":super::super::worker::authorization::WAIT,"card":{"$type":"string"},
            "answered":{"$ne":true},"revoked":{"$ne":true}}},
        doc! {"$lookup":{"from":crate::models::assistant_acknowledgement::COLLECTION_NAME,
            "localField":"card","foreignField":"_id","as":"request",
            "let":{"run":"$_id","thread":"$conversation_id","owner":"$user_id","agent":"$agent_id","turn":"$turn_id"},
            "pipeline":[{"$match":{"status":"pending","decider":"user","expires_at":{"$gt":DateTime::now()},
                "$expr":{"$and":[{"$eq":["$continuation_receipt_id","$$run"]},{"$eq":["$creation_turn_id","$$turn"]},
                {"$eq":["$conversation_id","$$thread"]},{"$eq":["$requester_agent_id","$$agent"]},{"$eq":["$user_id","$$owner"]}]}}},
                {"$project":{"_id":1}}]}},
        doc! {"$unwind":"$request"},
        doc! {"$lookup":{"from":crate::models::guild_share::COLLECTION_NAME,
            "localField":"agent_id","foreignField":"agent_id","as":"share",
            "let":{"owner":"$user_id","remote":"$remote_id","generation":"$generation"},
            "pipeline":[{"$match":{"workspace_id":workspace,"runtime_id":runtime,"desired":true,
                "status":{"$in":["active","pending","retrying"]},"organization":null,
                "$expr":{"$and":[{"$eq":["$user_id","$$owner"]},{"$eq":["$remote_id","$$remote"]},
                    {"$eq":["$generation","$$generation"]},{"$eq":["$observed_generation","$$generation"]},
                    {"$ne":["$ended_generation","$$generation"]}]}}},{"$project":{"member_id":1}}]}},
        doc! {"$unwind":"$share"},
        doc! {"$project":{"item":1,"remote_id":1,"member":"$share.member_id",
            "link":{"$cond":[{"$eq":["$user_id",viewer]},{"conversation":"$conversation_id","card":"$card"},"$$REMOVE"]}}},
    ]).await?;
    let mut names = None;
    while let Some(run) = cursor.try_next().await? {
        let (Ok(item), Ok(agent)) = (run.get_str("item"), run.get_str("remote_id")) else {
            continue;
        };
        let Some(row) = rows
            .iter_mut()
            .find(|row| surface.id(row) == Some(item) && permission_wait(row, Some(agent)))
        else {
            continue;
        };
        if let Ok(link) = run.get_document("link") {
            if let (Ok(conversation), Ok(card)) =
                (link.get_str("conversation"), link.get_str("card"))
            {
                row["approval_agent"] = json!(agent);
                row["approval_review"] = json!({"conversation":conversation,"card":card});
            }
        } else if let Ok(member) = run.get_str("member") {
            if names.is_none() {
                names = Some(
                    Box::pin(super::super::owners::workspace_names(
                        state, viewer, workspace,
                    ))
                    .await,
                );
            }
            if let Some(name) = names
                .as_ref()
                .and_then(Option::as_ref)
                .and_then(|book| book.member(member))
            {
                row["approval_owner"] = json!(name);
            }
        }
    }
    Ok(())
}

// A hosted agent keeps its run open while others do the parts it handed out,
// so Guild still reports the work as `working`. Mark that no turn is running.
// One read covers the page, and only when it has such work.
async fn parts(
    db: &Database,
    runtime: &str,
    workspace: &str,
    surface: Surface,
    rows: &mut [Value],
) -> AppResult<()> {
    if !matches!(surface, Surface::Item | Surface::Items | Surface::Facts) {
        return Ok(());
    }
    let ids: Vec<_> = rows
        .iter()
        .filter(|row| row["status"] == "working" && row["local_working"] != true)
        .filter_map(|row| surface.id(row))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let mut cursor = db
        .collection::<Document>(guild_run::COLLECTION_NAME)
        .find(doc! {
            "workspace_id":workspace,"item":{"$in":ids},"active":true,"runtime_id":runtime,
            "phase":"settled","has_children":true,"reason":null,"stop_check":null,
            "revoked":{"$ne":true}
        })
        .projection(doc! {"_id":0,"item":1,"remote_id":1})
        .await?;
    while let Some(run) = cursor.try_next().await? {
        let (Ok(item), Ok(agent)) = (run.get_str("item"), run.get_str("remote_id")) else {
            continue;
        };
        if let Some(row) = rows.iter_mut().find(|row| surface.id(row) == Some(item))
            && row["assigned_to"] != "a person"
            && row["assigned_to"]["agent"]
                .as_str()
                .is_none_or(|id| id == agent)
            && ![&row["holder"], &row["assignee"]]
                .into_iter()
                .any(|a| a["type"] == "member" || (a["type"] == "agent" && a["id"] != agent))
        {
            row["waits_for_parts"] = json!(true);
        }
    }
    Ok(())
}

// Join only watches pinned by settlement. Never query for an item by an
// agent ID and return its identity if Guild omitted it from this page.
async fn service_jobs(
    db: &Database,
    runtime: &str,
    workspace: &str,
    viewer: Option<&str>,
    surface: Surface,
    rows: &mut [Value],
) -> AppResult<()> {
    let team = matches!(surface, Surface::Team);
    if !team && !matches!(surface, Surface::Item | Surface::Items | Surface::Facts) {
        return Ok(());
    }
    let ids: Vec<_> = rows.iter().filter_map(|row| surface.id(row)).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let key = surface.key();
    let now = DateTime::now();
    let mut cursor=db.collection::<Document>(guild_run::COLLECTION_NAME).aggregate([
        doc!{"$match":{"runtime_id":runtime,"workspace_id":workspace,key:{"$in":ids},
            "revoked":{"$ne":true},"stop_check":null,"owner_kind":{"$ne":"organization"},
            "service_jobs.0":{"$exists":true},"$or":[
                {"active":true,"reason":null,"phase":{"$in":["running","settled"]},
                "deadline":{"$gt":now},"remote_until":{"$gt":now},"lease_until":{"$gt":now}},
                {"phase":"waiting","active":false,"reason":super::super::worker::authorization::WAIT,
                    "$or":[{"question_id":{"$type":"string"}},{"card":{"$type":"string"}}]}
            ]}},
        doc!{"$lookup":{"from":crate::models::async_service_operation::COLLECTION_NAME,
            "localField":"service_jobs","foreignField":"_id","as":"job",
            "let":{"run":"$_id","thread":"$conversation_id","owner":"$user_id","agent":"$agent_id"},
            "pipeline":[{"$match":{"state":{"$in":["submitting","waiting"]},"deadline":{"$gt":now},
                "expires_at":{"$gt":now},"$expr":{"$and":[{"$eq":["$workspace_run_id","$$run"]},
                {"$eq":["$conversation_id","$$thread"]},{"$eq":["$agent_id","$$agent"]},{"$eq":["$user_id","$$owner"]}]}}},
                {"$sort":{"created_at":1,"_id":1}},{"$limit":1},{"$project":{"created_at":1,"workspace_service":1}}]}},
        doc!{"$unwind":"$job"},
        doc!{"$project":{"user_id":1,"remote_id":1,"item":1,"run_id":1,"phase":1,"has_children":1,"job":1}},
    ]).await?;
    while let Some(r) = cursor.try_next().await? {
        let (Ok(agent), Ok(item), Ok(job)) = (
            r.get_str("remote_id"),
            r.get_str("item"),
            r.get_document("job"),
        ) else {
            continue;
        };
        let Some(row) = rows
            .iter_mut()
            .find(|row| surface.id(row) == Some(if team { agent } else { item }))
        else {
            continue;
        };
        if !team
            && (!matches!(row["status"].as_str(), Some("working" | "waiting"))
                || row["guidance"]["run"]
                    .as_str()
                    .is_some_and(|id| r.get_str("run_id") != Ok(id))
                || [&row["holder"], &row["assignee"]]
                    .into_iter()
                    .any(|a| a["type"] == "member" || (a["type"] == "agent" && a["id"] != agent)))
        {
            continue;
        }
        row["local_working"] = json!(true);
        if viewer.is_some()
            && r.get_str("user_id").ok() == viewer
            && (r.get_str("phase") == Ok("waiting")
                || (r.get_str("phase") == Ok("settled") && r.get_bool("has_children") == Ok(true)))
            && (!team
                || row["work"]
                    .as_array()
                    .is_some_and(|work| work.iter().any(|w| w["id"] == item)))
            && let (Ok(name), Ok(since)) = (
                job.get_str("workspace_service"),
                job.get_datetime("created_at"),
            )
        {
            row["service_wait"] =
                json!({"service":name,"since":since.to_chrono(),"item":item,"agent":agent});
        }
    }
    Ok(())
}
