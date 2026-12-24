use std::collections::HashMap;

use bson::{Document, doc};
use chrono::{DateTime, Utc};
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

#[derive(Deserialize)]
#[serde(untagged)]
enum Row {
    Membership(Membership),
    Person {
        #[serde(rename = "_id")]
        id: String,
        #[serde(default)]
        last_disabled_at: Option<bson::DateTime>,
    },
}

pub(crate) struct Answers {
    pub roles: Vec<Option<OrgRole>>,
    /// People who can sign in, with the time their account was last disabled.
    pub active: HashMap<String, Option<DateTime<Utc>>>,
}

pub(crate) async fn check(
    db: &Database,
    checks: &[Check],
    people: &[String],
) -> AppResult<Answers> {
    let valid = |s: &str| !s.trim().is_empty() && s.len() <= 128;
    if !(1..=100).contains(&(checks.len() + people.len()))
        || people.iter().any(|s| !valid(s))
        || checks
            .iter()
            .any(|c| !valid(&c.organization_id) || !valid(&c.subject))
    {
        return Err(AppError::BadRequest("Invalid membership checks".into()));
    }
    // One primary aggregation, even for a mixed call. The two projections
    // are disjoint: only the people branch returns _id.
    let people_pipeline = || {
        vec![
            doc! {"$match":super::auth_service::active_person_filter(doc!{"$in":people})},
            doc! {"$project":{"_id":1,"last_disabled_at":1}},
        ]
    };
    let (collection, pipeline) = if checks.is_empty() {
        (user::COLLECTION_NAME, people_pipeline())
    } else {
        let pairs: Vec<_> = checks
            .iter()
            .map(|c| {
                doc! {
                    "org_user_id": &c.organization_id, "member_user_id": &c.subject
                }
            })
            .collect();
        let mut pipeline = membership_pipeline(doc! {"$or":pairs}, Audience::Pairs);
        if !people.is_empty() {
            pipeline.push(
                doc! {"$unionWith":{"coll":user::COLLECTION_NAME,"pipeline":people_pipeline()}},
            );
        }
        (org_membership::COLLECTION_NAME, pipeline)
    };
    let mut roles = HashMap::new();
    let mut active = HashMap::new();
    let rows = read::<Row>(db, collection, pipeline).await?;
    for row in &rows {
        match row {
            Row::Membership(m) => {
                roles.insert((&m.org_user_id, &m.member_user_id), m.role);
            }
            Row::Person {
                id,
                last_disabled_at,
            } => {
                active.insert(id.clone(), last_disabled_at.map(|at| at.to_chrono()));
            }
        }
    }
    let roles = checks
        .iter()
        .map(|c| roles.get(&(&c.organization_id, &c.subject)).copied())
        .collect();
    Ok(Answers { roles, active })
}

pub(super) enum Audience {
    Pairs,
    Userinfo { names: bool },
}

pub(super) async fn lookup(
    db: &Database,
    filter: Document,
    audience: Audience,
) -> AppResult<Vec<Membership>> {
    read(
        db,
        org_membership::COLLECTION_NAME,
        membership_pipeline(filter, audience),
    )
    .await
}

fn membership_pipeline(mut filter: Document, audience: Audience) -> Vec<Document> {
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
    pipeline
}

async fn read<T: serde::de::DeserializeOwned + Send + Sync>(
    db: &Database,
    collection: &str,
    pipeline: Vec<Document>,
) -> AppResult<Vec<T>> {
    tokio::time::timeout(AUTHORITY_READ_BUDGET, async {
        db.collection::<Document>(collection)
            .aggregate(pipeline)
            .selection_criteria(SelectionCriteria::ReadPreference(ReadPreference::Primary))
            .max_time(AUTHORITY_READ_BUDGET)
            .with_type::<T>()
            .await?
            .try_collect()
            .await
    })
    .await
    .map_err(|_| AppError::OAuthAuthorityUnavailable)?
    .map_err(|_| AppError::OAuthAuthorityUnavailable)
}
