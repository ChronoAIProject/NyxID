//! Every recipient read resolves an opaque grant against the current
//! template. Link bookmarks never carry content or the publisher's identity.
use super::*;
use crate::crypto::token::{generate_random_token, hash_token};
use crate::models::org_membership;
use crate::models::workspace_template::{COLLECTION_NAME, Template, TemplateShare};
use crate::services::assistant_workspaces::refused;
use crate::services::{
    auth_service,
    organization_directory::{self, Audience as Directory, Membership},
    transaction_service,
};
use serde::Serialize;

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Section {
    Mine,
    Shared,
    Organizations,
    Builtin,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Operation {
    Link,
    Organization,
    Renew,
    Stop,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    template_id: String,
    version: i64,
    operation: Operation,
    organization_id: Option<String>,
}

async fn orgs(db: &Database, member: &str) -> Result<Vec<Membership>> {
    Ok(organization_directory::lookup(
        db,
        doc! {"member_user_id":member},
        Directory::Userinfo { names: true },
    )
    .await?)
}

async fn publisher(db: &Database, owner: &str) -> Result<String> {
    let features = flags::personal_feature_snapshot(db, owner).await?.enabled;
    if !features_enabled(&features) || !library_enabled(&features) {
        return Err(Error::Missing);
    }
    let user = db
        .collection::<Document>(user::COLLECTION_NAME)
        .find_one(auth_service::active_person_filter(owner))
        .projection(doc! {"display_name":1})
        .await?
        .ok_or(Error::Missing)?;
    Ok(user
        .get_str("display_name")
        .ok()
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && !s.contains('@')
                && !s.contains("#workspace-template=")
                && schema::visible_text(s, 100)
        })
        .unwrap_or("NyxID user")
        .to_owned())
}

fn references(member: &str) -> Document {
    doc! {"user_id":member,"visibility":"received","phase":"template","current":true}
}

pub(super) async fn read(
    state: &AppState,
    member: &str,
    id: &str,
    version: Option<i64>,
) -> Result<Value> {
    Ok(open(state, member, id, version).await?.0)
}

/// The template, and whether its words are this person's own. An
/// organization's list also shows a publisher their own template.
pub(super) async fn open(
    state: &AppState,
    member: &str,
    id: &str,
    version: Option<i64>,
) -> Result<(Value, bool)> {
    match library::read(state, member, id, version).await {
        Err(Error::Missing) => {}
        other => return other.map(|view| (view, true)),
    }
    security_readiness_service::require_serving(&state.db, SHARE_READY).await?;
    let db = &state.db;
    let source = db
        .collection::<Template>(COLLECTION_NAME)
        .find_one(doc! {"phase":"template","current":true,"visibility":"private","shares.id":id})
        .await?
        .ok_or(Error::Missing)?;
    let grant = source
        .shares
        .iter()
        .find(|s| s.id == id)
        .ok_or(Error::Missing)?;
    let name = publisher(db, &source.user_id).await?;
    let shared_by = if let Some(org) = &grant.organization_id {
        let membership = orgs(db, member)
            .await?
            .into_iter()
            .find(|m| &m.org_user_id == org)
            .ok_or(Error::Missing)?;
        if !orgs(db, &source.user_id)
            .await?
            .iter()
            .any(|m| &m.org_user_id == org && m.role.can_admin())
        {
            return Err(Error::Missing);
        }
        membership
            .name
            .filter(|name| !name.trim().is_empty())
            .ok_or(Error::Missing)?
    } else {
        let mut query = references(member);
        query.insert("template_id", id);
        if grant.secret_hash.is_none()
            || db
                .collection::<Document>(COLLECTION_NAME)
                .find_one(query)
                .projection(doc! {"_id":1})
                .await?
                .is_none()
        {
            return Err(Error::Missing);
        }
        name
    };
    if version.is_some_and(|v| v != source.generation) {
        return Err(Error::Changed);
    }
    let content = library::open(state, &source).await?;
    let mut view = library::summary(id, source.generation, &content)?;
    view["shared_by"] = json!(shared_by);
    view["content"] = content;
    Ok((view, source.user_id == member))
}

pub(super) async fn redeem(state: &AppState, person: Person, secret: &str) -> Result<Value> {
    let db = &state.db;
    security_readiness_service::require_serving(db, SHARE_READY).await?;
    if secret.len() != 64 || !secret.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Missing);
    }
    let hash = hash_token(secret);
    let lookup = doc! {
        "phase":"template","current":true,"visibility":"private","shares.secret_hash":&hash
    };
    let source = db
        .collection::<Template>(COLLECTION_NAME)
        .find_one(lookup)
        .await?
        .ok_or(Error::Missing)?;
    let grant = source
        .shares
        .iter()
        .find(|s| s.secret_hash.as_deref() == Some(hash.as_str()) && s.organization_id.is_none())
        .ok_or(Error::Missing)?;
    publisher(db, &source.user_id).await?;
    let actor = Actor::Human(person);
    let member = actor.owner();
    let mut bookmark =
        library::seal(state, &member, &grant.id, 1, "template", &Value::Null).await?;
    bookmark.visibility = "received".into();
    let input = (db, actor, &bookmark);
    transaction_service::run_db_only(db, &input, |tx, &(db, actor, row)| {
        Box::pin(async move {
            store::recheck(tx, db, &row.user_id, actor).await?;
            let rows = db.collection::<Template>(COLLECTION_NAME);
            let mut query = references(&row.user_id);
            query.insert("template_id", &row.template_id);
            if rows.find_one(query).session(&mut *tx).await?.is_none() {
                rows.insert_one(row).session(&mut *tx).await?;
            }
            Ok(())
        })
    })
    .await?;
    read(state, &member, &grant.id, None).await
}

pub(super) async fn gallery(
    state: &AppState,
    member: &str,
    section: Section,
    after: Option<String>,
) -> Result<Value> {
    let db = &state.db;
    let after = after.unwrap_or_default();
    if !after.is_empty() {
        Uuid::parse_str(&after).map_err(|_| Error::Invalid)?;
    }
    let rows = db.collection::<Document>(COLLECTION_NAME);
    let mut ids = vec![];
    match section {
        Section::Builtin => ids.push(library::BUILTIN.to_owned()),
        Section::Mine | Section::Shared => {
            let mut query = if matches!(section, Section::Mine) {
                library::filter(member)
            } else {
                references(member)
            };
            query.insert("template_id", doc! {"$gt":after});
            let mut cursor = rows
                .find(query)
                .projection(doc! {"template_id":1})
                .sort(doc! {"template_id":1})
                .limit(11)
                .await?;
            while let Some(row) = cursor.try_next().await? {
                ids.push(
                    row.get_str("template_id")
                        .map_err(|_| Error::Unavailable)?
                        .to_owned(),
                );
            }
        }
        Section::Organizations => {
            let organizations = orgs(db, member)
                .await?
                .into_iter()
                .map(|m| m.org_user_id)
                .collect::<Vec<_>>();
            if organizations.is_empty() {
                return Ok(json!({"templates":[],"next":null}));
            }
            let pipeline = vec![
                doc! {"$match":{"phase":"template","visibility":"private","current":true,"shares.organization_id":{"$in":organizations.clone()}}},
                doc! {"$project":{"shares.id":1,"shares.organization_id":1}},
                doc! {"$unwind":"$shares"},
                doc! {"$match":{"shares.organization_id":{"$in":organizations},"shares.id":{"$gt":after}}},
                doc! {"$sort":{"shares.id":1}},
                doc! {"$limit":11},
            ];
            let mut cursor = rows.aggregate(pipeline).await?;
            while let Some(row) = cursor.try_next().await? {
                ids.push(
                    row.get_document("shares")
                        .and_then(|s| s.get_str("id"))
                        .map_err(|_| Error::Unavailable)?
                        .to_owned(),
                );
            }
        }
    }
    let next = (ids.len() > 10).then(|| ids[9].clone());
    let mut templates = vec![];
    for id in ids.iter().take(10) {
        match read(state, member, id, None).await {
            Ok(view) => templates.push(view),
            Err(Error::Missing) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(json!({"templates":templates,"next":next}))
}

async fn owned(state: &AppState, owner: &str, id: &str, version: i64) -> Result<Template> {
    security_readiness_service::require_serving(&state.db, SHARE_READY).await?;
    let mut filter = library::filter(owner);
    filter.extend(doc! {"template_id":id,"generation":version});
    state
        .db
        .collection::<Template>(COLLECTION_NAME)
        .find_one(filter)
        .await?
        .ok_or(Error::Missing)
}

// Only the owner sees target IDs. Even the owner cannot retrieve an existing secret.
pub(super) async fn options(
    state: &AppState,
    owner: &str,
    id: &str,
    version: i64,
) -> Result<Value> {
    let row = owned(state, owner, id, version).await?;
    let memberships = orgs(&state.db, owner).await?;
    let mut organizations = vec![];
    for m in &memberships {
        let shared = row
            .shares
            .iter()
            .any(|s| s.organization_id.as_ref() == Some(&m.org_user_id));
        if shared || m.role.can_admin() {
            organizations.push(json!({"id":m.org_user_id,"name":m.name,"shared":shared}));
        }
    }
    for org in row.shares.iter().filter_map(|s| s.organization_id.as_ref()) {
        if !memberships.iter().any(|m| &m.org_user_id == org) {
            organizations.push(json!({"id":org,"name":null,"shared":true}));
        }
    }
    Ok(
        json!({"link":row.shares.iter().any(|s|s.secret_hash.is_some()),"organizations":organizations}),
    )
}

pub(super) async fn preview(state: &AppState, owner: &str, change: &Change) -> Result<Value> {
    let row = owned(state, owner, &change.template_id, change.version).await?;
    let exists = row
        .shares
        .iter()
        .any(|s| s.organization_id == change.organization_id);
    let org = change.organization_id.as_deref();
    let allowed = match change.operation {
        Operation::Link => !exists && org.is_none(),
        Operation::Organization => !exists && org.is_some(),
        Operation::Renew => exists && org.is_none(),
        Operation::Stop => exists,
    };
    if !allowed {
        return Err(Error::Changed);
    }
    let mut organization = None;
    if let Some(org) = org {
        let membership = orgs(&state.db, owner)
            .await?
            .into_iter()
            .find(|m| m.org_user_id == org);
        if change.operation != Operation::Stop
            && !membership.as_ref().is_some_and(|m| m.role.can_admin())
        {
            return Err(Error::Refused);
        }
        organization = membership.and_then(|m| m.name);
    }
    let mut result = json!({"decision":"share","change":change,"organization":organization,
        "share_revision":row.share_revision,"content":library::open(state,&row).await?});
    result["digest"] = json!(canonical_digest(&json!([owner, result])));
    Ok(result)
}

// Called exclusively from the authenticated HTTP decision paths. Claim the
// button and compare both revisions in the same transaction as the grant.
pub(super) async fn apply(
    state: &AppState,
    person: Person,
    preview: &Value,
    button: Option<&crate::models::workspace_proposal::Proposal>,
) -> Result<Value> {
    let change: Change =
        serde_json::from_value(preview["change"].clone()).map_err(|_| Error::Invalid)?;
    let db = &state.db;
    let actor = Actor::Human(person);
    let owner = actor.owner();
    let mut row = owned(state, &owner, &change.template_id, change.version).await?;
    if json!(row.share_revision) != preview["share_revision"] {
        return Err(Error::Changed);
    }
    let secret =
        matches!(change.operation, Operation::Link | Operation::Renew).then(generate_random_token);
    row.shares
        .retain(|s| s.organization_id != change.organization_id);
    if change.operation != Operation::Stop {
        row.shares.push(TemplateShare {
            id: Uuid::new_v4().to_string(),
            organization_id: change.organization_id.clone(),
            secret_hash: secret.as_deref().map(hash_token),
        });
    }
    let shares = bson::to_bson(&row.shares).map_err(|_| Error::Invalid)?;
    let update = doc! {"$set":{"share_revision":Uuid::new_v4().to_string(),"shares":shares}};
    let filter = doc! {
        "_id":row.id,"user_id":&owner,"generation":change.version,"share_revision":row.share_revision
    };
    let input = (db, actor, &owner, &filter, &update, button, &change);
    transaction_service::run_db_only(
        db,
        &input,
        |tx, &(db, actor, owner, filter, update, button, change)| {
            Box::pin(async move {
                store::recheck(tx, db, owner, actor).await?;
                if change.operation == Operation::Organization {
                    let org = change.organization_id.as_deref().ok_or_else(refused)?;
                    let membership = doc! {
                        "member_user_id":owner, "org_user_id":org, "role":"admin", "revoked_at":null
                    };
                    db.collection::<Document>(org_membership::COLLECTION_NAME)
                        .find_one(membership)
                        .session(&mut *tx)
                        .await?
                        .ok_or_else(refused)?;
                    db.collection::<Document>(user::COLLECTION_NAME)
                        .find_one(doc! {"_id":org,"user_type":"org","is_active":true})
                        .session(&mut *tx)
                        .await?
                        .ok_or_else(refused)?;
                }
                if let Some(button) = button {
                    library::claim(db, tx, owner, button).await?;
                }
                let saved = db
                    .collection::<Document>(COLLECTION_NAME)
                    .update_one(filter.clone(), update.clone())
                    .session(&mut *tx)
                    .await?;
                if saved.matched_count != 1 {
                    return Err(AppError::Conflict("Template sharing changed".into()));
                }
                Ok(())
            })
        },
    )
    .await?;
    Ok(json!({"updated":true,"secret":secret}))
}
