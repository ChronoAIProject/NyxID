//! A link identifies an encrypted proposal. It carries no authority to see or send it.
use super::*;
use crate::{
    models::workspace_proposal::{COLLECTION_NAME, Proposal},
    services::{assistant_acknowledgement_service as acks, transaction_service},
};
use guild_client::contract::ids::WorkspaceId;

/// How long the link of a confirmed review can still say that it was confirmed.
const CONFIRMED_DAYS: i64 = 7;

fn deployment(state: &AppState) -> Result<String> {
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    Ok(crate::services::assistant_continuation::canonical_digest(
        &json!([config.base, config.client_id]),
    ))
}

pub(in crate::services::assistant_workspaces) async fn prepare(
    state: &AppState,
    chat: &ChatAuthority,
    ws: &WorkspaceId,
    command: &Value,
) -> Result<Value> {
    security_readiness_service::require_serving(&state.db, READINESS).await?;
    let mut row = store::initial(chat)?;
    row.id = format!("recurring-{}", row.id);
    row.proposal_id = row.id.clone();
    row.phase = "proposal".into();
    row.generation = 1;
    row.expires_at = row.created_at + chrono::Duration::minutes(10);
    let payload = json!({"workspace":ws,"command":command,"deployment":deployment(state)?});
    store::bind_intent(&mut row, &payload);
    store::seal(state, &mut row, &payload).await?;
    let inputs = (&state.db, chat, &row);
    transaction_service::run_db_only(&state.db, &inputs, |tx, &(db, chat, row)| {
        Box::pin(async move {
            let (thread, _, access) = Box::pin(acks::fence(db, chat, tx)).await?;
            if access.is_some()
                || thread.guild_continuation.is_some()
                || !thread.active_turn.is_some_and(|t| {
                    t.events.is_empty()
                        && matches!(t.origin, TurnOrigin::User | TurnOrigin::Channel)
                })
            {
                return Err(AppError::AssistantTurnRequired);
            }
            let rows = db.collection::<Proposal>(COLLECTION_NAME);
            let open = rows
                .count_documents(
                    doc! {"user_id":&row.user_id,"phase":"proposal","approved_at":null,
                    "_id":{"$regex":"^recurring-"},"expires_at":{"$gt":bson::DateTime::now()}},
                )
                .limit(store::MAX_OPEN)
                .session(&mut *tx)
                .await?;
            if open >= store::MAX_OPEN {
                return Err(AppError::AssistantTurnRequired);
            }
            rows.insert_one(row).session(&mut *tx).await?;
            store::audit(
                tx,
                db,
                Actor::Chat(chat),
                row,
                "workspace_recurring_requested",
            )
            .await
        })
    })
    .await?;
    let link = format!(
        "{}/assistant/workspaces?workspace={}&recurring={}",
        state.config.frontend_url.trim_end_matches('/'),
        ws.as_str(),
        row.id
    );
    Ok(
        json!({"review_url":link,"expires_at":row.expires_at,"status":"owner_click_required",
        "instructions":"Give this exact link. Explain the change in one line. Only the signed-in owner can apply it. Nothing has changed yet."}),
    )
}

/// Also returns a review that its owner already confirmed. Check `approved_at`
/// before treating it as open.
pub(in crate::services::assistant_workspaces) async fn load(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    id: &str,
) -> Result<(Proposal, Value)> {
    if !id
        .strip_prefix("recurring-")
        .is_some_and(|s| Uuid::parse_str(s).is_ok())
    {
        return Err(Error::Invalid);
    }
    person.check(state).await?;
    let row = state
        .db
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(doc! {
            "_id":id,"proposal_id":id,"user_id":person.user.to_string(),"phase":"proposal",
            "generation":1_i64,"expires_at":{"$gt":bson::DateTime::now()}
        })
        .await?
        .ok_or(Error::Missing)?;
    let mut payload = store::open_intent(state, &row).await?;
    if payload["workspace"] != ws.as_str() || payload["deployment"] != deployment(state)? {
        return Err(Error::Missing);
    }
    Ok((row, payload["command"].take()))
}

pub(in crate::services::assistant_workspaces) async fn consume(
    state: &AppState,
    person: Person,
    row: &Proposal,
) -> Result<()> {
    let actor = Actor::Human(person);
    let inputs = (&state.db, actor, row);
    transaction_service::run_db_only(&state.db, &inputs, |tx, &(db, actor, row)| {
        Box::pin(async move {
            store::recheck(tx, db, &row.user_id, actor).await?;
            let now = bson::DateTime::now();
            let keep = now.to_chrono() + chrono::Duration::days(CONFIRMED_DAYS);
            // The digest still covers the original expiry.
            let result = db
                .collection::<Proposal>(COLLECTION_NAME)
                .update_one(
                    doc! {"_id":&row.id,"user_id":&row.user_id,"digest":&row.digest,
                    "approved_at":null,"expires_at":{"$gt":now}},
                    doc! {"$set":{"approved_at":now,
                    "draft_expires_at":bson::DateTime::from_chrono(row.expires_at),
                    "expires_at":bson::DateTime::from_chrono(keep)}},
                )
                .session(&mut *tx)
                .await?;
            if result.modified_count != 1 {
                return Err(AppError::AssistantTurnRequired);
            }
            store::audit(tx, db, actor, row, "workspace_recurring_confirmed").await
        })
    })
    .await?;
    Ok(())
}
