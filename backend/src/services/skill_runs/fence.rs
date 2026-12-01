//! Resume and Retry duplicate fence (#2331, review R4).
//!
//! An unticked step is not proof that nothing happened. When the owner
//! resumes or retries a run, the turn that continues it carries the existing
//! duplicate-action fence (`ActiveTurn::retry_digests`, enforced on every
//! chat-key tool call by `retry_duplicate_any`, which never reads
//! `retry_of`): a call identical to one that completed under the unfinished
//! work is refused with `retry_duplicate_action`.
//!
//! - Only activities that ended at or after the first unfinished step's
//!   `started_at` are considered; work done under steps already done is not
//!   fenced.
//! - The run's own bookkeeping and skill reads are never fenced.
//! - A definite failure is free to repeat. An activity whose outcome is not
//!   known (still running when its turn ended, or a provider 5xx) is not
//!   fenced; it is listed by label in the turn input so the agent checks the
//!   result or asks the owner before repeating it.
//!
//! Bound: the run remembers at most `MAX_TURN_IDS` (20) turns and each turn
//! records at most `MAX_TURN_ACTIVITIES` (40) activities with up to two
//! identities each (the exact call digest and its semantic retry identity),
//! so `retry_digests` holds at most 1,600 entries.

use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database,
    bson::{self, Document, doc},
};

use super::steps::first_unfinished;
use crate::{
    errors::AppResult,
    models::{
        assistant_conversation::{ToolFailure, TurnActivity},
        assistant_message::COLLECTION_NAME as MESSAGES,
        assistant_skill_run::AssistantSkillRun,
    },
};

/// Tools that only record or read the run and its skill.
pub const NEVER_FENCED: &[&str] = &[
    "skill_step",
    "start_skill",
    "propose_skill",
    "skill_read",
    "get_agent_skills",
    "read_tool_result",
];

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Fence {
    /// Identities of calls that completed under the unfinished work.
    pub digests: Vec<String>,
    pub business_identities: Vec<String>,
    /// Labels of calls whose outcome is unknown (listed, never fenced).
    pub unknown: Vec<String>,
}

fn bookkeeping(label: &str) -> bool {
    let name = label
        .strip_prefix("nyxid__")
        .or_else(|| label.strip_prefix("nyx__"))
        .unwrap_or(label);
    NEVER_FENCED.contains(&name)
}

/// A recorded failure the provider or tool reported definitively. A
/// provider 5xx may have taken effect, so it is not definite.
fn definite(failure: &ToolFailure) -> bool {
    failure.kind != "service_status" || failure.status.is_some_and(|status| status < 500)
}

enum Outcome {
    Completed,
    Failed,
    Unknown,
}

fn outcome(activity: &TurnActivity) -> Outcome {
    match activity.status.as_str() {
        "completed" => Outcome::Completed,
        "error"
            if activity
                .failure
                .as_ref()
                .is_some_and(|failure| definite(&failure.classification)) =>
        {
            Outcome::Failed
        }
        _ => Outcome::Unknown,
    }
}

/// The fence for continuing `run` at its first unfinished step.
pub async fn compute(
    db: &Database,
    session: Option<&mut ClientSession>,
    run: &AssistantSkillRun,
) -> AppResult<Fence> {
    let Some(since) = first_unfinished(run).and_then(|index| run.steps[index].started_at) else {
        return Ok(Fence::default());
    };
    if run.turn_ids.is_empty() {
        return Ok(Fence::default());
    }
    let messages = db.collection::<Document>(MESSAGES);
    let query = messages
        .find(
            doc! {"user_id": &run.user_id, "conversation_id": &run.conversation_id,
            "role": "assistant", "turn_id": {"$in": &run.turn_ids}},
        )
        .projection(doc! {"activities": 1});
    let replies: Vec<Document> = match session {
        Some(session) => {
            query
                .session(&mut *session)
                .await?
                .stream(session)
                .try_collect()
                .await?
        }
        None => query.await?.try_collect().await?,
    };
    let activities: Vec<TurnActivity> = replies
        .into_iter()
        .filter_map(|reply| reply.get("activities").cloned())
        .filter_map(|value| bson::from_bson::<Vec<TurnActivity>>(value).ok())
        .flatten()
        .collect();
    let mut fence = Fence::default();
    for activity in &activities {
        if bookkeeping(&activity.label) || activity.ended_at.unwrap_or(activity.started_at) < since
        {
            continue;
        }
        match outcome(activity) {
            Outcome::Completed => {
                if let Some(identity) = activity.business_identity.as_ref().or_else(|| {
                    activity
                        .retry_identity
                        .as_ref()
                        .filter(|value| value.starts_with("v2:"))
                }) {
                    if !fence.business_identities.contains(identity) {
                        fence.business_identities.push(identity.clone());
                    }
                }
                for identity in [
                    activity.digest.as_deref(),
                    activity.retry_identity.as_deref(),
                ]
                .into_iter()
                .flatten()
                .filter(|identity| !identity.is_empty())
                {
                    if !fence.digests.iter().any(|seen| seen == identity) {
                        fence.digests.push(identity.to_owned());
                    }
                }
            }
            Outcome::Failed => {}
            Outcome::Unknown => {
                if !fence.unknown.contains(&activity.label) {
                    fence.unknown.push(activity.label.clone());
                }
            }
        }
    }
    Ok(fence)
}
