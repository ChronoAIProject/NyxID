//! Read-only action-card index for the signed-in person's Approvals page.
use std::collections::HashMap;

use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{self, doc},
};
use serde::Deserialize;
use uuid::Uuid;

use super::{assistant_links::AssistantPage, assistant_nyxagent as engine, org_group_service};
use crate::{
    errors::{AppError, AppResult},
    models::{
        assistant_acknowledgement::COLLECTION_NAME as ACKS,
        assistant_conversation::{AgentRole, AssistantConversation, COLLECTION_NAME as THREADS},
    },
};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Tab {
    Pending,
    History,
}

#[derive(Deserialize)]
struct Candidate {
    #[serde(rename = "_id")]
    id: String,
    conversation_id: String,
    api_key_id: String,
    tool_name: Option<String>,
    #[serde(skip)]
    lines: Vec<crate::models::assistant_acknowledgement::CardLine>,
    #[serde(default)]
    confirmation: Option<CandidateConfirmation>,
    status: String,
    decided_by: Option<String>,
    created_at: bson::DateTime,
    expires_at: bson::DateTime,
    decided_at: Option<bson::DateTime>,
}

#[derive(Deserialize)]
struct CandidateConfirmation {
    presentation: Option<crate::models::assistant_acknowledgement::CardPresentation>,
}

pub(crate) struct Card {
    pub lines: Vec<crate::models::assistant_acknowledgement::CardLine>,
    pub id: String,
    pub tool_name: Option<String>,
    pub agent: String,
    pub status: &'static str,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub decided_at: Option<DateTime<Utc>>,
    pub review_path: String,
}

async fn candidates(
    db: &Database,
    user: &str,
    tab: Tab,
    limit: i64,
    cursor: Option<&str>,
) -> AppResult<(Vec<Candidate>, Option<String>)> {
    let now = bson::DateTime::now();
    let mut filter = doc! {
        "user_id": user, "kind": "action", "decider": {"$in": ["user", null]},
    };
    let (field, direction, op) = match tab {
        Tab::Pending => {
            filter.extend(doc! {"status":"pending", "decided_by":null, "expires_at":{"$gt":now}});
            ("expires_at", 1, "$gt")
        }
        Tab::History => {
            filter.extend(doc! {"decided_by":{"$in":["user",null]}, "$or":[
                {"status":{"$in":["allowed","used","denied"]}, "decided_by":"user"},
                {"status":"expired"},
                {"status":"pending","expires_at":{"$lte":now}},
            ]});
            ("created_at", -1, "$lt")
        }
    };
    if let Some(cursor) = cursor {
        let (time, id) = cursor
            .split_once(':')
            .and_then(|(ms, id)| {
                Some((
                    bson::DateTime::from_millis(ms.parse().ok()?),
                    Uuid::parse_str(id).ok()?,
                ))
            })
            .ok_or_else(|| AppError::BadRequest("Invalid cursor".into()))?;
        // Give the planner a contiguous index range before the UUID tie-break.
        // Otherwise it can choose a blocking sort over the cursor's two branches.
        match tab {
            Tab::Pending => filter.insert(field, doc! {"$gt": now, "$gte": time}),
            Tab::History => filter.insert(field, doc! {"$lte": time}),
        };
        filter.insert(
            "$and",
            bson::bson!([{"$or":[
                {(field):{(op):time}}, {(field):time,"_id":{(op):id.to_string()}},
            ]}]),
        );
    }
    let mut rows: Vec<Candidate> = db
        .collection(ACKS)
        .find(filter)
        .projection(doc! {
            "conversation_id":1,"api_key_id":1,"tool_name":1,"status":1,
            "confirmation.presentation":1,
            "decided_by":1,"created_at":1,"expires_at":1,"decided_at":1,
        })
        .sort(doc! {(field):direction,"_id":direction})
        .limit(limit + 1)
        .await?
        .try_collect()
        .await?;
    for row in &mut rows {
        row.lines = row
            .confirmation
            .as_ref()
            .and_then(|confirmation| confirmation.presentation.as_ref())
            .map(|presentation| presentation.lines.clone())
            .unwrap_or_default();
    }
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    // Advance by candidates, even when the entire page fails current visibility checks.
    let next = rows.last().filter(|_| more).map(|row| {
        let time = match tab {
            Tab::Pending => row.expires_at,
            Tab::History => row.created_at,
        };
        format!("{}:{}", time.timestamp_millis(), row.id)
    });
    Ok((rows, next))
}

// Missing and revoked sources are invisible. Surface storage failures so
// the client can distinguish an unavailable list from an empty one.
fn visible<T>(result: AppResult<T>) -> AppResult<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if matches!(error.status_code().as_u16(), 403 | 404) => Ok(None),
        Err(error) => Err(error),
    }
}

async fn sources(
    db: &Database,
    user: &str,
    rows: &[Candidate],
) -> AppResult<HashMap<String, (AssistantConversation, String)>> {
    let ids: Vec<_> = rows
        .iter()
        .map(|row| row.conversation_id.as_str())
        .filter(|id| engine::valid_id(id) && engine::require_public_conversation(id).is_ok())
        .collect();
    let mut sources = HashMap::new();
    if ids.is_empty() {
        return Ok(sources);
    }
    let mut threads = db
        .collection::<AssistantConversation>(THREADS)
        .find(
            doc! {"_id":{"$in":ids},"user_id":user,"collaboration": null,
            "guest_model_setup":{"$ne":true}, "guest_turn":{"$ne":true}},
        )
        .await?;
    let mut names = HashMap::new();
    while let Some(thread) = threads.try_next().await? {
        if thread.guild_run_id.is_none()
            && visible(engine::authorize_thread_read(db, &thread).await)?.is_none()
        {
            continue;
        }
        if let Some(group) = &thread.group_id {
            let Some(membership) = visible(org_group_service::get(db, user, group, None).await)?
            else {
                continue;
            };
            if thread
                .agent_id
                .as_ref()
                .is_none_or(|id| !membership.group.member_agent_ids.contains(id))
            {
                continue;
            }
        }
        let label = match (&thread.agent_id, thread.role) {
            (_, AgentRole::Orchestrator) => "NyxBot".to_owned(),
            _ if thread.shared_agent_thread => "Shared agent".to_owned(),
            (Some(id), _) => {
                if !names.contains_key(id) {
                    let Some(agent) =
                        visible(super::assistant_team_service::agent(db, user, id).await)?
                    else {
                        continue;
                    };
                    names.insert(id.clone(), agent.display_name.unwrap_or(agent.name));
                }
                names[id].clone()
            }
            _ => continue,
        };
        sources.insert(thread.id.clone(), (thread, label));
    }
    Ok(sources)
}

pub(crate) async fn list(
    db: &Database,
    user: &str,
    tab: Tab,
    limit: i64,
    cursor: Option<&str>,
) -> AppResult<(Vec<Card>, Option<String>)> {
    let (rows, next) = candidates(db, user, tab, limit, cursor).await?;
    let sources = sources(db, user, &rows).await?;
    let mut cards = Vec::new();
    for row in rows {
        let Some((thread, agent)) = sources.get(&row.conversation_id) else {
            continue;
        };
        if thread.guild_run_id.is_some()
            && super::guild::worker::authorization::review(db, thread, &row.id)
                .await?
                .is_none()
        {
            continue;
        }
        let status = match tab {
            Tab::Pending if thread.credential_api_key_id != row.api_key_id => continue,
            Tab::Pending => "pending",
            Tab::History => match row.status.as_str() {
                "denied" => "denied",
                "allowed" | "used" => "approved",
                "expired" if row.decided_by.as_deref() == Some("user") => "approved",
                _ => "expired",
            },
        };
        let review_path = match &thread.group_id {
            Some(group) => AssistantPage::Group { group },
            None => AssistantPage::ReviewCard {
                conversation: &thread.id,
                card: &row.id,
            },
        }
        .path();
        cards.push(Card {
            id: row.id,
            lines: row.lines,
            tool_name: row.tool_name,
            agent: agent.clone(),
            status,
            created_at: row.created_at.to_chrono(),
            expires_at: row.expires_at.to_chrono(),
            decided_at: row.decided_at.map(|time| time.to_chrono()),
            review_path,
        });
    }
    Ok((cards, next))
}
