//! Selection only. The original per-route checks still authorize every effect.
use super::{CHANNELS, FIRST_LOOKBACK_HOURS, MESSAGES, NyxbotChannel};
use crate::{
    errors::AppResult,
    models::{org_membership, user},
    services::{channel_bot_health::discord, platform_bot_authority},
};
use chrono::{Duration, Utc};
use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{self, Document, doc},
};
use std::collections::{HashMap, HashSet};

/// Use the two inbound indexes with each route's own lower bound. Return
/// only IDs. An active route still judges its own newest messages live.
async fn quiet_routes(db: &Database, ids: &[&str]) -> AppResult<HashSet<String>> {
    let since = bson::DateTime::from_chrono(Utc::now() - Duration::hours(FIRST_LOOKBACK_HOURS));
    let inbound = |name: &str, target: Document| {
        doc! {"$lookup":{
            "from":MESSAGES,"as":name,
            "let":{"owner":{"$ifNull":["$bot_owner_id","$user_id"]},"route":"$route_id","bot":"$channel_bot_id",
                "since":{"$ifNull":["$delivery_seen_at",{"$max":["$created_at",since]}]}},
            "pipeline":[{"$match":{"direction":"inbound","$expr":{"$and":[
                {"$eq":["$user_id","$$owner"]},target,{"$gt":["$created_at","$$since"]}
            ]}}},{"$limit":1},{"$project":{"_id":1}}]
        }}
    };
    #[derive(serde::Deserialize)]
    struct Route {
        _id: String,
    }
    Ok(db.collection::<Document>(CHANNELS).aggregate([
        doc!{"$match":{"_id":{"$in":ids},"status":"active","route_id":{"$ne":null}}},
        inbound("here",doc!{"$eq":["$conversation_id","$$route"]}),
        inbound("elsewhere",doc!{"$and":[{"$eq":["$channel_bot_id","$$bot"]},{"$ne":["$conversation_id","$$route"]}]}),
        doc!{"$match":{"here.0":{"$exists":false},"elsewhere.0":{"$exists":false}}},
        doc!{"$project":{"_id":1}},
    ]).with_type::<Route>().await?.map_ok(|row|row._id).try_collect().await?)
}

/// Keep only exact pairs. A missing owner, membership or specialist is a
/// reason to recheck the individual route, never permission to release it.
async fn check_owners(
    db: &Database,
    rows: &[&NyxbotChannel],
    quiet: &mut HashSet<String>,
) -> AppResult<()> {
    let mut orgs = Vec::new();
    let mut pairs = Vec::new();
    let mut agents = Vec::new();
    for row in rows {
        if let Some(org) = &row.bot_owner_id
            && org != &row.user_id
        {
            orgs.push(org);
            pairs.push(doc! {"org_user_id":org,"member_user_id":&row.user_id});
        }
        if let Some(binding) = &row.org_specialist {
            agents.push(doc! {"_id":&row.agent_id,"user_id":&binding.org_id});
        }
    }
    if !orgs.is_empty() {
        let active: Vec<Document> = db
            .collection(user::COLLECTION_NAME)
            .find(doc! {"_id":{"$in":orgs},"user_type":"org"})
            .projection(doc! {"_id":1})
            .await?
            .try_collect()
            .await?;
        let admins: Vec<org_membership::OrgMembership> = db
            .collection(org_membership::COLLECTION_NAME)
            .find(doc! {"$or":pairs,"role":"admin","revoked_at":null})
            .await?
            .try_collect()
            .await?;
        for row in rows {
            if let Some(org) = &row.bot_owner_id
                && org != &row.user_id
                && (!active.iter().any(|o| o.get_str("_id") == Ok(org.as_str()))
                    || !admins
                        .iter()
                        .any(|m| m.org_user_id == *org && m.member_user_id == row.user_id))
            {
                quiet.remove(&row.id);
            }
        }
    }
    if !agents.is_empty() {
        let live: Vec<Document> = db
            .collection(crate::models::assistant_agent::COLLECTION_NAME)
            .find(doc! {"$or":agents,"kind":"specialist","destroyed_at":null})
            .projection(doc! {"_id":1,"user_id":1})
            .await?
            .try_collect()
            .await?;
        for row in rows {
            if let Some(binding) = &row.org_specialist
                && (binding.version != 1
                    || row.bot_owner_id.as_ref() != Some(&binding.org_id)
                    || !live.iter().any(|a| {
                        a.get_str("user_id") == Ok(binding.org_id.as_str())
                            && a.get_str("_id").ok() == row.agent_id.as_deref()
                    }))
            {
                quiet.remove(&row.id);
            }
        }
    }
    Ok(())
}

pub(super) async fn quiet(db: &Database, page: &[NyxbotChannel]) -> AppResult<HashSet<String>> {
    // Gateway channels also reconcile remote status and negotiated settings.
    let rows: Vec<_> = page.iter().filter(|r| r.transport == "direct").collect();
    if rows.is_empty() {
        return Ok(HashSet::new());
    }
    let ids: Vec<_> = rows.iter().map(|r| r.id.as_str()).collect();
    let mut quiet = quiet_routes(db, &ids).await?;
    let ids: Vec<_> = rows.iter().map(|r| r.channel_bot_id.as_str()).collect();
    let bots: Vec<Document> = db
        .collection(crate::models::channel_bot::COLLECTION_NAME)
        .find(doc! {"_id":{"$in":ids}})
        .projection(doc! {
            "_id":1,"user_id":1,"platform":1,"platform_bot_id":1,"status":1,"is_active":1,
            "diagnostics.discord_gateway":1,"diagnostics.last_inbound_at":1,
            "platform_profile_id":1,"platform_installation_id":1,
            "platform_entry_version":1,"platform_entry_pending":1
        })
        .await?
        .try_collect()
        .await?;
    let reserved = platform_bot_authority::reserved_on_page(db, &bots).await?;
    let by_id: HashMap<_, _> = bots
        .iter()
        .filter_map(|b| Some((b.get_str("_id").ok()?, b)))
        .collect();
    check_owners(db, &rows, &mut quiet).await?;
    let mut discord_bots = Vec::<discord::IntakeBot>::new();
    for row in &rows {
        let Some(bot) = by_id.get(row.channel_bot_id.as_str()).copied() else {
            quiet.remove(&row.id);
            continue;
        };
        if reserved.contains(&row.channel_bot_id)
            || row.org_specialist.as_ref().is_some_and(|binding| {
                bot.get_str("user_id") != Ok(binding.org_id.as_str())
                    || bot.get_bool("is_active") != Ok(true)
            })
        {
            quiet.remove(&row.id);
        }
        if row.platform == "discord" {
            discord_bots
                .push(bson::from_document(bot.clone()).map_err(mongodb::error::Error::from)?);
        }
    }
    let intake = discord::delivery_candidates(db, &discord_bots).await?;
    for row in rows {
        if row.platform == "discord"
            && let Some(observed) = intake.get(&row.channel_bot_id)
            && match observed.code {
                Some(code) => {
                    row.delivery_error.as_deref() != Some(code)
                        || row.delivery_status.as_deref() != Some("failing")
                }
                None => row
                    .delivery_error
                    .as_deref()
                    .is_some_and(discord::is_intake_code),
            }
        {
            quiet.remove(&row.id);
        }
    }
    Ok(quiet)
}
