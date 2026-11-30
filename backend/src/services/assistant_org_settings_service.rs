//! The organization's live-specialist cap. All execution preferences stay personal.
use std::collections::HashMap;

use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{self, doc},
    options::ReturnDocument,
};

use super::{
    api_key_mutation_service as transactions, assistant_settings_service as settings,
    assistant_team_service as team, org_agent_service, org_service,
};
use crate::{
    errors::{AppError, AppResult},
    models::{
        assistant_settings::{AssistantSettings, COLLECTION_NAME as SETTINGS},
        org_membership::{COLLECTION_NAME as MEMBERSHIPS, OrgMembership, OrgRole},
        user::{COLLECTION_NAME as USERS, User},
    },
};

pub struct OrganizationLimitRef {
    pub id: String,
    pub name: String,
    pub can_edit: bool,
}

/// Creation has already resolved maintenance authority; refusal metadata uses
/// the active resource owner and rechecks live Admin authority for the link.
pub async fn limit_organization(
    db: &Database,
    actor: &str,
    owner: &str,
) -> AppResult<Option<OrganizationLimitRef>> {
    if actor == owner {
        return Ok(None);
    }
    let org = db
        .collection::<User>(USERS)
        .find_one(doc! {"_id":owner,"user_type":"org","is_active":true})
        .await?
        .ok_or_else(|| AppError::NotFound("Organization not found".into()))?;
    let can_edit = org_agent_service::access(db, actor, owner)
        .await?
        .can_write();
    Ok(Some(OrganizationLimitRef {
        id: org.id.clone(),
        name: organization_name(&org),
        can_edit,
    }))
}

pub struct OrganizationLimit {
    pub org_id: String,
    pub name: String,
    pub slug: String,
    pub role: &'static str,
    pub can_edit: bool,
    pub live_specialists: u64,
    pub max_live_subagents: i32,
}

pub fn organization_name(org: &User) -> String {
    org.display_name
        .clone()
        .or_else(|| org.slug.clone())
        .unwrap_or_else(|| org.id.clone())
}

/// Memberships have no cardinality bound: join users/settings in batches and
/// aggregate all live counts in one query, independent of organization count.
pub async fn list(db: &Database, actor: &str) -> AppResult<Vec<OrganizationLimit>> {
    let memberships = org_service::list_memberships_for_member(db, actor, false).await?;
    let memberships: HashMap<_, _> = memberships
        .into_iter()
        .filter(|m| {
            org_agent_service::can_maintain(&org_service::access_for_membership(m.clone(), None))
        })
        .map(|m| (m.org_user_id.clone(), m))
        .collect();
    if memberships.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<_> = memberships.keys().collect();
    let orgs: Vec<User> = db
        .collection(USERS)
        .find(doc! {"_id":{"$in":ids},"user_type":"org","is_active":true})
        .await?
        .try_collect()
        .await?;
    let ids: Vec<_> = orgs.iter().map(|o| &o.id).collect();
    let settings: HashMap<_, _> = db
        .collection::<AssistantSettings>(SETTINGS)
        .find(doc! {"_id":{"$in":&ids}})
        .await?
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .map(|s| (s.user_id, s.max_live_subagents))
        .collect();
    let mut filter = team::live_specialists_filter("");
    filter.insert("user_id", doc! {"$in":ids});
    let counts: Vec<bson::Document> = db
        .collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .aggregate(vec![
            doc! {"$match":filter},
            doc! {"$group":{"_id":"$user_id","live":{"$sum":1_i64}}},
        ])
        .await?
        .try_collect()
        .await?;
    let counts: HashMap<_, _> = counts
        .into_iter()
        .filter_map(|d| {
            Some((
                d.get_str("_id").ok()?.to_owned(),
                d.get_i64("live").ok()? as u64,
            ))
        })
        .collect();
    let mut result: Vec<_> = orgs
        .into_iter()
        .map(|org| {
            let membership = &memberships[&org.id];
            let access = org_service::access_for_membership(membership.clone(), None);
            OrganizationLimit {
                name: organization_name(&org),
                slug: org.slug.unwrap_or_else(|| org.id.clone()),
                role: membership.role.as_str(),
                can_edit: access.can_write(),
                live_specialists: counts.get(&org.id).copied().unwrap_or_default(),
                max_live_subagents: settings
                    .get(&org.id)
                    .copied()
                    .unwrap_or_else(|| AssistantSettings::defaults(&org.id).max_live_subagents),
                org_id: org.id,
            }
        })
        .collect();
    result.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.org_id.cmp(&b.org_id))
    });
    Ok(result)
}

pub async fn update(
    db: &Database,
    actor: &super::audit_service::AuditActor,
    org_id: &str,
    limit: i32,
) -> AppResult<OrganizationLimit> {
    let missing = || AppError::NotFound("Organization not found".into());
    let id = uuid::Uuid::parse_str(org_id)
        .map_err(|_| missing())?
        .to_string();
    let mut session = db.client().start_session().await?;
    let db_owned = db.clone();
    let actor = actor.clone();
    let (org, role) = session
        .start_transaction()
        .and_run2(async move |session| {
            let db = &db_owned;
            let operation: AppResult<_> = async {
                let membership = db.collection::<OrgMembership>(MEMBERSHIPS)
                    .find_one(doc! {"org_user_id":&id,"member_user_id":&actor.user_id,"revoked_at":null})
                    .session(&mut *session).await?.ok_or_else(missing)?;
                let org = db.collection::<User>(USERS)
                    .find_one(doc! {"_id":&id,"user_type":"org","is_active":true})
                    .session(&mut *session).await?.ok_or_else(missing)?;
                if !membership.role.can_proxy() {
                    return Err(missing());
                }
                if membership.role != OrgRole::Admin {
                    return Err(AppError::Forbidden(
                        "Only organization Admins can change the organization's specialist limit".into(),
                    ));
                }
                settings::validate_max_live_subagents(limit)?;
                let mut defaults = bson::to_document(&AssistantSettings::defaults(&id))
                    .map_err(|_| AppError::Internal("Settings serialization failed".into()))?;
                for key in ["_id", "max_live_subagents", "updated_at"] {
                    defaults.remove(key);
                }
                let before = db.collection::<AssistantSettings>(SETTINGS)
                    .find_one_and_update(doc! {"_id":&id}, doc! {
                        "$set":{"max_live_subagents":limit,"updated_at":bson::DateTime::now()},
                        "$setOnInsert":defaults
                    })
                    .upsert(true).return_document(ReturnDocument::Before)
                    .session(&mut *session).await?;
                let previous = before.map_or_else(
                    || AssistantSettings::defaults(&id).max_live_subagents,
                    |row| row.max_live_subagents,
                );
                if previous != limit {
                    super::audit_service::log_actor_event_in_transaction(db, session, &actor,
                        "assistant_org_settings_updated", serde_json::json!({
                            "org_id":id,"max_live_subagents":limit,"previous_max_live_subagents":previous
                        })).await?;
                }
                Ok((org, membership.role))
            }.await;
            transactions::transaction_result(operation)
        })
        .await.map_err(transactions::map_transaction_error)?;
    let live_specialists = db
        .collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .count_documents(team::live_specialists_filter(&org.id))
        .await?;
    Ok(OrganizationLimit {
        name: organization_name(&org),
        slug: org.slug.unwrap_or_else(|| org.id.clone()),
        org_id: org.id,
        role: role.as_str(),
        can_edit: true,
        live_specialists,
        max_live_subagents: limit,
    })
}
