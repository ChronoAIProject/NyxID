use std::collections::HashMap;

use bson::{Document, doc};
use futures::TryStreamExt;
use mongodb::{
    Database,
    options::{ReadPreference, SelectionCriteria},
};
use serde::Deserialize;

use super::oauth_token_authority_service::AUTHORITY_READ_BUDGET;
use crate::{
    errors::{AppError, AppResult},
    models::{
        org_membership::{self, OrgRole},
        user,
    },
};

#[derive(Deserialize)]
pub struct Check {
    pub organization_id: String,
    pub subject: String,
}

#[derive(Deserialize)]
pub(crate) struct Membership {
    pub org_user_id: String,
    member_user_id: String,
    pub role: OrgRole,
    pub name: Option<String>,
}

/// Resolve only the requested pairs. The unique (org, member) index bounds
/// the input to both joins even if subjects belong to many organizations.
pub async fn check(db: &Database, checks: &[Check]) -> AppResult<Vec<Option<OrgRole>>> {
    let valid = |s: &str| !s.trim().is_empty() && s.len() <= 128;
    if !(1..=100).contains(&checks.len())
        || checks
            .iter()
            .any(|c| !valid(&c.organization_id) || !valid(&c.subject))
    {
        return Err(AppError::BadRequest("Invalid membership checks".into()));
    }
    let pairs: Vec<_> = checks
        .iter()
        .map(|c| {
            doc! {
                "org_user_id": &c.organization_id, "member_user_id": &c.subject
            }
        })
        .collect();
    let rows = lookup(db, doc! {"$or": pairs}, Audience::Pairs).await?;
    let roles: HashMap<_, _> = rows
        .iter()
        .map(|m| ((&m.org_user_id, &m.member_user_id), m.role))
        .collect();
    Ok(checks
        .iter()
        .map(|c| roles.get(&(&c.organization_id, &c.subject)).copied())
        .collect())
}

pub(super) enum Audience {
    Pairs,
    Userinfo { names: bool },
}

pub(super) async fn lookup(
    db: &Database,
    mut filter: Document,
    audience: Audience,
) -> AppResult<Vec<Membership>> {
    filter.insert("revoked_at", bson::Bson::Null);
    let mut projection = doc! {"_id":0,"org_user_id":1,"member_user_id":1,"role":1};
    let mut org_fields = doc! {"_id":1};
    if matches!(audience, Audience::Userinfo { names: true }) {
        org_fields.insert("display_name", 1);
        projection.insert(
            "name",
            doc! {"$ifNull":[{"$first":"$org.display_name"}, ""]},
        );
    }
    let mut pipeline = vec![
        doc! {"$match": filter},
        doc! {"$lookup": {
            "from": user::COLLECTION_NAME, "localField": "org_user_id", "foreignField": "_id",
            "pipeline": [
                {"$match": {"user_type": "org", "is_active": true}},
                {"$project": org_fields}
            ], "as": "org"
        }},
        doc! {"$match": {"org.0":{"$exists":true}}},
    ];
    // UserInfo already checks the signed-in person. Arbitrary pairs must
    // independently establish that each subject is an active person.
    if matches!(audience, Audience::Pairs) {
        pipeline.push(doc! {"$lookup": {
            "from": user::COLLECTION_NAME, "localField": "member_user_id", "foreignField": "_id",
            "pipeline": [
                {"$match": {"is_active":true, "$or":[{"user_type":"person"},{"user_type":{"$exists":false}}]}},
                {"$project": {"_id":1}}
            ], "as":"person"
        }});
        pipeline.push(doc! {"$match": {"person.0":{"$exists":true}}});
    } else {
        pipeline.push(doc! {"$sort":{"org_user_id":1}});
    }
    pipeline.push(doc! {"$project":projection});
    tokio::time::timeout(AUTHORITY_READ_BUDGET, async {
        db.collection::<org_membership::OrgMembership>(org_membership::COLLECTION_NAME)
            .aggregate(pipeline)
            .selection_criteria(SelectionCriteria::ReadPreference(ReadPreference::Primary))
            .max_time(AUTHORITY_READ_BUDGET)
            .with_type::<Membership>()
            .await?
            .try_collect()
            .await
    })
    .await
    .map_err(|_| AppError::OAuthAuthorityUnavailable)?
    .map_err(|_| AppError::OAuthAuthorityUnavailable)
}
