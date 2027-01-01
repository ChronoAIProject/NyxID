use super::*;
use crate::models::{
    guild_share,
    workspace_template::{COLLECTION_NAME, Template},
};
use mongodb::ClientSession;

pub(crate) const PHASE: &str = "role_instructions";

fn key(agent: &str, workspace: &str) -> String {
    format!("role-{}", canonical_digest(&json!([agent, workspace])))
}

pub(crate) async fn prepare(
    state: &AppState,
    owner: &str,
    agent: &str,
    workspace: &str,
    generation: i64,
    text: &str,
) -> Result<Template> {
    let content = json!({"instructions":text, "digest":canonical_digest(&json!(text))});
    library::seal(
        state,
        owner,
        &key(agent, workspace),
        generation,
        PHASE,
        &content,
    )
    .await
}

pub(crate) async fn add_to_brief(
    state: &AppState,
    owner: &str,
    agent: &str,
    workspace: &str,
    generation: i64,
    work: &mut Value,
) -> AppResult<()> {
    let filter = doc! {
        "user_id":owner, "template_id":key(agent, workspace),
        "phase":PHASE, "generation":{"$lte":generation}
    };
    let Some(row) = state
        .db
        .collection::<Template>(COLLECTION_NAME)
        .find_one(filter)
        .sort(doc! {"generation":-1})
        .await?
    else {
        return Ok(());
    };
    let content = library::open(state, &row)
        .await
        .map_err(|_| AppError::AssistantTurnRequired)?;
    let text = content["instructions"]
        .as_str()
        .ok_or(AppError::AssistantTurnRequired)?;
    if content["digest"] != canonical_digest(&content["instructions"]) {
        return Err(AppError::AssistantTurnRequired);
    }
    if !text.is_empty() {
        work["role_guidance"] = json!(text);
    }
    Ok(())
}

pub(crate) async fn remove(
    db: &Database,
    tx: &mut ClientSession,
    share: &guild_share::Share,
) -> AppResult<()> {
    db.collection::<Template>(COLLECTION_NAME)
        .delete_many(doc! {"user_id":&share.user_id, "phase":PHASE,
        "template_id":key(&share.agent_id, &share.workspace_id)})
        .session(tx)
        .await?;
    Ok(())
}

pub(crate) async fn revoke(
    db: &Database,
    tx: &mut ClientSession,
    filter: &Document,
) -> AppResult<()> {
    let owner = filter
        .get_str("user_id")
        .map_err(|_| AppError::AssistantTurnRequired)?;
    let mut shares = db
        .collection::<Document>(guild_share::COLLECTION_NAME)
        .find(filter.clone())
        .projection(doc! {"agent_id":1,"workspace_id":1})
        .session(&mut *tx)
        .await?;
    let mut ids = Vec::new();
    while let Some(row) = shares.next(&mut *tx).await.transpose()? {
        if let (Ok(agent), Ok(workspace)) = (row.get_str("agent_id"), row.get_str("workspace_id")) {
            ids.push(key(agent, workspace));
        }
    }
    if !ids.is_empty() {
        db.collection::<Template>(COLLECTION_NAME)
            .delete_many(doc! {"user_id":owner, "phase":PHASE, "template_id":{"$in":ids}})
            .session(tx)
            .await?;
    }
    Ok(())
}
