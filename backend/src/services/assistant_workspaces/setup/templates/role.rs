use super::*;
use crate::models::{
    guild_share,
    workspace_proposal::{self, Proposal},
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
    let (history, ids): (Vec<_>, Vec<_>) = links.keys().partition(|id| links[*id].is_object());
    let mut restored = 0;
    if !history.is_empty() {
        let mut rows = state
            .db
            .collection::<Proposal>(workspace_proposal::COLLECTION_NAME)
            .find(doc! {"user_id":owner,"phase":"proposal","_id":{"$in":history}})
            .await?;
        while let Some(row) = rows.try_next().await? {
            let texts = store::open_intent(state, &row).await?;
            for (path, index) in links[&row.id].as_object().ok_or(Error::Unavailable)? {
                let (parent, field) = path.rsplit_once('/').ok_or(Error::Unavailable)?;
                let agent = payload.pointer_mut(parent).ok_or(Error::Unavailable)?;
                let i = index.as_u64().ok_or(Error::Unavailable)? as usize;
                agent[field] = json!(texts[i].as_str().ok_or(Error::Unavailable)?);
            }
            restored += 1;
        }
    }
    if ids.is_empty() {
        return Ok(restored == links.len());
    }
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
    remove_keys(
        db,
        tx,
        &share.user_id,
        vec![key(&share.agent_id, &share.workspace_id)],
    )
    .await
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
    remove_keys(db, tx, owner, ids).await
}

async fn remove_keys(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    ids: Vec<String>,
) -> AppResult<()> {
    if !ids.is_empty() {
        db.collection::<Proposal>(workspace_proposal::COLLECTION_NAME)
            .delete_many(doc! {"user_id":owner,"phase":"proposal","proposal_id":{"$in":&ids}})
            .session(&mut *tx)
            .await?;
        db.collection::<Template>(COLLECTION_NAME)
            .delete_many(doc! {"user_id":owner, "phase":PHASE, "template_id":{"$in":ids}})
            .session(tx)
            .await?;
    }
    Ok(())
}
