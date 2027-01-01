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

async fn instructions(state: &AppState, row: &Template) -> Result<Value> {
    let mut content = library::open(state, row).await?;
    if !content["instructions"].is_string()
        || content["digest"] != canonical_digest(&content["instructions"])
    {
        return Err(Error::Unavailable);
    }
    Ok(content["instructions"].take())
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
    let text = instructions(state, &row)
        .await
        .map_err(|_| AppError::AssistantTurnRequired)?;
    if text != "" {
        work["role_guidance"] = text;
    }
    Ok(())
}

pub(in crate::services::assistant_workspaces::setup) async fn restore(
    state: &AppState,
    owner: &str,
    links: &Value,
    payload: &mut Value,
) -> Result<bool> {
    let links = links.as_object().ok_or(Error::Unavailable)?;
    let ids: Vec<_> = links.keys().collect();
    let mut restored = 0;
    let mut rows = state
        .db
        .collection::<Template>(COLLECTION_NAME)
        .find(doc! {"user_id":owner,"phase":PHASE,"_id":{"$in":ids}})
        .await?;
    while let Some(row) = rows.try_next().await? {
        let text = instructions(state, &row).await?;
        for path in links[&row.id].as_array().ok_or(Error::Unavailable)? {
            let agent = path
                .as_str()
                .and_then(|p| payload.pointer_mut(p))
                .ok_or(Error::Unavailable)?;
            agent["instructions"] = text.clone();
        }
        restored += 1;
    }
    Ok(restored == links.len())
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
