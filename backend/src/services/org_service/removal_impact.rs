use crate::{
    errors::{AppError, AppResult},
    models::{api_key, assistant_agent, channel_bot, nyxbot_channel, trigger, user_service},
    services::org_role_scope_service,
};
use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{Bson, Document, doc},
};

pub(crate) struct Impact {
    pub bots: Vec<String>,
    pub connections: Vec<String>,
}

// Only the final owner-scoped queries project public names. In particular,
// cached labels on the member's links are never exposed to another person.
pub(crate) async fn preview(db: &Database, org: &str, member: &str) -> AppResult<Impact> {
    let membership = super::get_active_membership(db, org, member)
        .await?
        .ok_or_else(|| AppError::NotFound("active membership not found".into()))?;
    let mut bots = Vec::new();
    let mut connections = Vec::new();
    if membership.role.can_admin() {
        let specialists = db
            .collection::<Document>(assistant_agent::COLLECTION_NAME)
            .distinct(
                "_id",
                doc! {"user_id":member,"kind":"specialist","destroyed_at":null},
            )
            .await?;
        if !specialists.is_empty() {
            let overrides = db
                .collection::<Document>(nyxbot_channel::THREADS_COLLECTION_NAME)
                .distinct(
                    "channel_id",
                    doc! {"user_id":member,"agent_id":{"$in":&specialists}},
                )
                .await?;
            let ids = db
                .collection::<Document>(nyxbot_channel::COLLECTION_NAME)
                .distinct(
                    "channel_bot_id",
                    doc! {
                        "user_id":member,"bot_owner_id":org,"org_specialist":null,
                        "status":{"$in":["active","pending"]},
                        "$or":[{"agent_id":{"$in":specialists}},{"_id":{"$in":overrides}}]
                    },
                )
                .await?;
            let mut rows = db
                .collection::<Document>(channel_bot::COLLECTION_NAME)
                .find(doc! {"_id":{"$in":ids},"user_id":org,"is_active":true})
                .projection(doc! {"label":1})
                .await?;
            while let Some(row) = rows.try_next().await? {
                if let Ok(label) = row.get_str("label") {
                    bots.push(label.to_owned());
                }
            }
        }
    }

    if membership.role.can_proxy() {
        let scope = org_role_scope_service::effective_scope_for_membership(db, &membership).await?;
        let agents = db.collection::<Document>(assistant_agent::COLLECTION_NAME);
        let mut ids = agents
            .distinct(
                "grants.service_ids",
                doc! {"user_id":member,"destroyed_at":null},
            )
            .await?;
        ids.extend(
            agents
                .distinct(
                    "owner_model_route.connection_id",
                    doc! {"user_id":member,"destroyed_at":null},
                )
                .await?,
        );
        ids.extend(
            db.collection::<Document>(trigger::COLLECTION_NAME)
                .distinct("user_service_id", doc! {"user_id":member,"status":"active"})
                .await?,
        );
        ids.extend(
            db.collection::<Document>(api_key::COLLECTION_NAME)
                .distinct(
                    "allowed_service_ids",
                    doc! {"user_id":member,"is_active":true,
                    "$or":[{"expires_at":null},{"expires_at":{"$gt":bson::DateTime::now()}}]},
                )
                .await?,
        );
        let permitted: Vec<_> = ids
            .iter()
            .filter_map(Bson::as_str)
            .filter(|id| org_role_scope_service::scope_allows(&scope, id))
            .collect();
        let mut rows = db
            .collection::<Document>(user_service::COLLECTION_NAME)
            .find(doc! {"user_id":org,"_id":{"$in":permitted},"is_active":true,"deleted_at":null})
            .projection(doc! {"slug":1})
            .await?;
        while let Some(row) = rows.try_next().await? {
            if let Ok(slug) = row.get_str("slug") {
                connections.push(slug.to_owned());
            }
        }
    }
    bots.sort();
    connections.sort();
    Ok(Impact { bots, connections })
}
