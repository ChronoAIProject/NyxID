//! Retryable deletion evidence and transactional credit-funding departure.
//! The audit marker is evidence; the funding flag closes financial admission.
use bson::{Bson, Document, doc};
use mongodb::{ClientSession, Database, options::ReturnDocument};

use crate::{
    errors::{AppError, AppResult},
    models::security_effect_intent::SecurityEffectIntent,
    services::{
        audit_service::{
            AuditActor,
            required::{self, TextField},
        },
        security_effect_service, transaction_service,
    },
};

const REQUESTED: &str = "org_deletion_requested";
const COMPLETED: &str = "org_deleted";

pub(super) fn occurrence(
    actor: &AuditActor,
    event: &str,
    org: &str,
) -> AppResult<SecurityEffectIntent> {
    required::intent_preserving_actor(
        actor,
        event,
        Some(serde_json::json!({
            "org_user_id": required::text(TextField::Identifier, org),
        })),
    )
}

struct Start<'a> {
    db: &'a Database,
    org: &'a str,
    intent: SecurityEffectIntent,
}

pub(super) async fn start(db: &Database, org: &str, actor: &AuditActor) -> AppResult<String> {
    let context = Start {
        db,
        org,
        intent: occurrence(actor, REQUESTED, org)?,
    };
    transaction_service::run_db_only(db, &context, |tx, context| {
        Box::pin(start_in_session(context, tx))
    })
    .await
}

async fn start_in_session(context: &Start<'_>, tx: &mut ClientSession) -> AppResult<String> {
    let Start { db, org, intent } = context;
    // Return the preimage in the same command that creates the marker. A
    // transaction retry sees a competing start's marker and emits no duplicate.
    let previous = db
        .collection::<Document>(super::USERS)
        .find_one_and_update(
            doc! {"_id": *org, "user_type": "org"},
            vec![
                doc! {"$set": {"deletion_audit": {"$ifNull": ["$deletion_audit", {
                    "event_id": {"$literal": &intent.id}, "requested_at": "$$NOW",
                }]}, "credit_funding_deleting": true}},
            ],
        )
        .projection(doc! {"deletion_audit": 1})
        .return_document(ReturnDocument::Before)
        .session(&mut *tx)
        .await?
        .ok_or_else(|| AppError::OrgNotFound((*org).to_owned()))?;
    // The marker write also fences financial admission on the org row. Keep
    // departure checks in this transaction so a conflict rolls back the marker.
    crate::services::billing::transfers::guard_owner_departure_in_session(db, tx, org).await?;
    crate::services::billing::funding_links::revoke_in_session(
        db,
        tx,
        doc! {"org_id": *org},
        "organization_deleted",
    )
    .await?;
    crate::services::guild::registration::revoke_in_session(db, tx, org, None).await?;
    crate::services::guild::organization::retire_in_session(db, tx, org).await?;
    db.collection::<Document>(crate::models::guild_review::COLLECTION_NAME)
        .delete_many(doc! {"user_id":*org})
        .session(&mut *tx)
        .await?;
    match previous.get("deletion_audit") {
        None | Some(Bson::Null) => {
            security_effect_service::enqueue_in_session(db, tx, std::slice::from_ref(intent))
                .await?;
            Ok(intent.id.clone())
        }
        Some(Bson::Document(marker)) => marker
            .get_str("event_id")
            .ok()
            .filter(|id| uuid::Uuid::parse_str(id).is_ok())
            .map(str::to_owned)
            .ok_or_else(|| AppError::Internal("Organization deletion evidence is invalid".into())),
        Some(_) => Err(AppError::Internal(
            "Organization deletion evidence is invalid".into(),
        )),
    }
}

struct Completion<'a> {
    db: &'a Database,
    org: &'a str,
    marker: &'a str,
    intent: SecurityEffectIntent,
}
pub(super) async fn complete(
    db: &Database,
    org: &str,
    marker: &str,
    actor: &AuditActor,
) -> AppResult<()> {
    let context = Completion {
        db,
        org,
        marker,
        intent: occurrence(actor, COMPLETED, org)?,
    };
    transaction_service::run_db_only(db, &context, |tx, context| {
        Box::pin(complete_in_session(context, tx))
    })
    .await
}
async fn complete_in_session(context: &Completion<'_>, tx: &mut ClientSession) -> AppResult<()> {
    let Completion {
        db,
        org,
        marker,
        intent,
    } = context;
    super::super::execution_permission_enrollment::jobs::delete_memberships_in_session(
        db, org, false, tx,
    )
    .await?;
    for collection in [
        crate::models::billing_country_tax_state::COLLECTION_NAME,
        crate::models::billing_lago_customer_claim::COLLECTION_NAME,
    ] {
        db.collection::<Document>(collection)
            .delete_many(doc! {"owner_id":*org})
            .session(&mut *tx)
            .await?;
    }
    db.collection::<Document>(crate::models::billing_profile::COLLECTION_NAME)
        .delete_many(doc! {"owner_id":*org})
        .session(&mut *tx)
        .await?;
    let deleted = db
        .collection::<Document>(super::USERS)
        .delete_one(doc! {
            "_id": *org, "user_type": "org", "deletion_audit.event_id": *marker,
        })
        .session(&mut *tx)
        .await?;
    if deleted.deleted_count != 1 {
        return Err(AppError::OrgNotFound((*org).to_owned()));
    }
    security_effect_service::enqueue_in_session(db, tx, std::slice::from_ref(intent)).await
}

fn workspace_threads(org: &str) -> Document {
    doc! {"user_id":org,"guild_run_id":{"$type":"string"}}
}

// Exclude only the key bound to this exact hidden thread. Independently
// owned keys still block before any destructive step.
pub(super) async fn independent_keys(db: &Database, org: &str) -> AppResult<i64> {
    use crate::models::{api_key, assistant_agent_credential, assistant_conversation};
    use futures::TryStreamExt;
    let count = db.collection::<Document>(api_key::COLLECTION_NAME).aggregate([
        doc!{"$match":{"user_id":org,"is_active":true}},
        doc!{"$lookup":{
            "from":assistant_agent_credential::COLLECTION_NAME,
            "localField":"_id","foreignField":"api_key_id",
            "pipeline":[
                {"$match":{"user_id":org}},
                {"$lookup":{"from":assistant_conversation::COLLECTION_NAME,
                    "localField":"conversation_id","foreignField":"_id",
                    "let":{"key":"$api_key_id"},
                    "pipeline":[{"$match":{"user_id":org,"guild_run_id":{"$type":"string"},
                        "$expr":{"$eq":["$credential_api_key_id","$$key"]}}},{"$project":{"_id":1}}],
                    "as":"thread"}},
                {"$match":{"thread.0":{"$exists":true}}},
                {"$project":{"_id":1}},
                {"$limit":1}
            ],
            "as":"workspace"
        }},
        doc!{"$match":{"workspace.0":{"$exists":false}}},
        doc!{"$count":"keys"},
    ]).await?.try_next().await?;
    match count {
        None => Ok(0),
        Some(row) => row
            .get("keys")
            .and_then(|v| v.as_i64().or_else(|| v.as_i32().map(i64::from)))
            .ok_or_else(|| AppError::Internal("Cannot count organization keys".into())),
    }
}

pub(super) async fn delete_workspace_threads(db: &Database, org: &str) -> AppResult<()> {
    use crate::{
        models::{api_key, assistant_conversation},
        services::assistant_nyxagent as engine,
    };
    let chats = db.collection::<assistant_conversation::AssistantConversation>(
        assistant_conversation::COLLECTION_NAME,
    );
    while let Some(thread) = chats.find_one(workspace_threads(org)).await? {
        if let Some(active) = &thread.active_turn {
            Box::pin(engine::request_stop_row_target(db, &thread)).await?;
            Box::pin(engine::force_stop(db, org, &thread.id, &active.turn_id)).await?;
        }
        match Box::pin(engine::delete(db, org, &thread.id)).await {
            Ok(_) => {}
            Err(AppError::NotFound(_))
                if chats
                    .find_one(doc! {"_id":&thread.id,"user_id":org})
                    .await?
                    .is_none() => {}
            Err(AppError::AssistantTurnActive) => {
                return Err(AppError::Conflict(
                    "Workspace work is still stopping. Try deletion again shortly.".into(),
                ));
            }
            Err(e) => return Err(e),
        }
    }
    if db
        .collection::<Document>(api_key::COLLECTION_NAME)
        .find_one(doc! {"user_id":org,"is_active":true})
        .projection(doc! {"_id":1})
        .await?
        .is_some()
    {
        return Err(AppError::Conflict(
            "Cannot delete the organization while it owns active NyxID API keys.".into(),
        ));
    }
    Ok(())
}
