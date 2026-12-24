//! Select possible learning work using IDs and enrollment metadata only.
//! Member consent, evidence and maintenance are checked again by check_config.
use super::*;
use crate::models::{assistant_agent, assistant_conversation, assistant_message, org_membership};
use std::collections::HashSet;

pub(super) async fn candidates(
    db: &Database,
    configs: &[AssistantAgentLearning],
) -> AppResult<HashSet<String>> {
    let actors: Vec<_> = configs.iter().map(enabling_actor).collect();
    let enabled = feature_flag_service::personal_batch(db, &actors, &[FLAG_KEY]).await?;
    let configs: Vec<_> = configs
        .iter()
        .filter(|c| enabled.contains(enabling_actor(c)))
        .collect();
    let mut selected = HashSet::new();
    if configs.is_empty() {
        return Ok(selected);
    }
    let ids: Vec<_> = configs.iter().map(|c| c.agent_id.as_str()).collect();
    let pending: Vec<bson::Document> = db
        .collection::<bson::Document>(RUNS_COLLECTION_NAME)
        .aggregate([
            doc! {"$match":{"agent_id":{"$in":&ids},"status":{"$in":["queued","analyzing"]}}},
            doc! {"$group":{"_id":"$agent_id"}},
        ])
        .await?
        .try_collect()
        .await?;
    for row in pending {
        selected.insert(
            row.get_str("_id")
                .map_err(|_| AppError::Internal("Invalid learning run agent".into()))?
                .to_owned(),
        );
    }
    // Nonzero counts may need to decrease even if no evidence remains.
    for config in &configs {
        if config.eligible_count != 0 {
            selected.insert(config.agent_id.clone());
        }
    }
    check_maintainers(db, &configs, &mut selected).await?;
    let remaining: Vec<_> = ids
        .into_iter()
        .filter(|id| !selected.contains(*id))
        .collect();
    if !remaining.is_empty() {
        selected.extend(possible_replies(db, &remaining).await?);
    }
    Ok(selected)
}

/// A change of maintainer or membership generation must surface even if
/// no one has sent a message. Select uncertain cases for the live ACL.
async fn check_maintainers(
    db: &Database,
    configs: &[&AssistantAgentLearning],
    selected: &mut HashSet<String>,
) -> AppResult<()> {
    let shared: Vec<_> = configs
        .iter()
        .copied()
        .filter(|c| enabling_actor(c) != c.owner_id)
        .collect();
    if shared.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = shared.iter().map(|c| c.agent_id.as_str()).collect();
    let pairs: Vec<_> = shared
        .iter()
        .map(|c| doc! {"org_user_id":&c.owner_id,"member_user_id":enabling_actor(c)})
        .collect();
    let agents: Vec<AssistantAgent> = db
        .collection(assistant_agent::COLLECTION_NAME)
        .find(doc! {"_id":{"$in":ids},"destroyed_at":null})
        .await?
        .try_collect()
        .await?;
    let members: Vec<org_membership::OrgMembership> = db
        .collection(org_membership::COLLECTION_NAME)
        .find(doc! {"$or":pairs,"revoked_at":null})
        .await?
        .try_collect()
        .await?;
    for config in shared {
        let actor = enabling_actor(config);
        let valid = agents.iter().any(|a| {
            a.id == config.agent_id
                && a.user_id == config.owner_id
                && members.iter().any(|m| {
                    m.member_user_id == actor
                        && m.org_user_id == a.user_id
                        && m.eligibility_revision == config.eligibility_revision
                        && crate::services::org_agent_service::member_rights(actor, a, m.role)
                            .can_maintain
                })
        });
        if !valid {
            selected.insert(config.agent_id.clone());
        }
    }
    Ok(())
}

/// Probe the same bounded window as candidate_threads using the owner,
/// agent and conversation indexes. For organizations, a window per opted-in
/// member is a superset of the live, membership-filtered combined window.
fn thread_probe(org: bool) -> bson::Document {
    let (actor, owner) = if org {
        ("member_user_id", bson::Bson::String("$$owner".into()))
    } else {
        ("owner_id", bson::Bson::Null)
    };
    let mut filter = doc! {
        "automation_thread":false,"channel":null,"collaboration":null,
        "group_id":null,"guest_turn":false,"active_turn":null,
        "$expr":{"$and":[
            {"$eq":["$agent_id","$$agent"]},{"$eq":["$learning_epoch","$$epoch"]},
            {"$eq":[{"$ifNull":["$agent_owner_id",null]},owner]}
        ]}
    };
    if !org {
        filter.insert("agent_owner_id", bson::Bson::Null);
    }
    let mut lookup = doc! {
        "from":assistant_conversation::COLLECTION_NAME,"localField":actor,"foreignField":"user_id",
        "pipeline":[{"$match":filter},
            {"$sort":{"updated_at":1,"_id":1}},{"$limit":(MAX_EVIDENCE_PER_RUN * 2) as i64},
            {"$lookup":{"from":assistant_message::COLLECTION_NAME,"localField":"_id","foreignField":"conversation_id",
                "pipeline":[{"$match":{"status":"completed","steering":null}},{"$sort":{"seq":1}},{"$limit":200},
                    {"$match":{"role":"assistant","origin":"user","error_code":null,
                        "$expr":{"$gte":["$created_at","$$since"]}}},
                    {"$limit":1},{"$project":{"_id":1}}],
                "as":"replies"}},
            {"$match":{"replies.0":{"$exists":true}}},{"$limit":1},{"$project":{"_id":1}}
        ],"as":"threads"
    };
    if !org {
        lookup.insert("let", bindings());
    }
    doc! {"$lookup":lookup}
}

fn bindings() -> bson::Document {
    doc! {"agent":"$_id","owner":"$owner_id","epoch":{"$ifNull":["$learning_epoch",0]},
    "since":{"$ifNull":["$last_success_cursor.created_at",null]}}
}

async fn possible_replies(db: &Database, ids: &[&str]) -> AppResult<HashSet<String>> {
    let org = doc! {"$lookup":{
        "from":MEMBERS_COLLECTION_NAME,"localField":"_id","foreignField":"agent_id","let":bindings(),
        "pipeline":[{"$match":{"opted_in":true,"$expr":{"$eq":["$learning_epoch","$$epoch"]}}},
            thread_probe(true),{"$match":{"threads.0":{"$exists":true}}},
            {"$limit":1},{"$project":{"_id":1}}],"as":"organization"
    }};
    #[derive(Deserialize)]
    struct Candidate {
        _id: String,
    }
    Ok(db.collection::<bson::Document>(CONFIG_COLLECTION_NAME)
        .aggregate([
            doc!{"$match":{"_id":{"$in":ids}}},
            thread_probe(false),org,
            doc!{"$match":{"$or":[{"threads.0":{"$exists":true}},{"organization.0":{"$exists":true}}]}},
            doc!{"$project":{"_id":1}}
        ]).with_type::<Candidate>().await?.map_ok(|c|c._id).try_collect().await?)
}

#[cfg(test)]
#[tokio::test]
async fn learning_reads_pages_and_reaches_later_personal_and_shared_evidence() {
    use crate::{
        models::user::UserType,
        services::job_health::mongo::page_tests::{add, budget, database, flag, id},
        test_utils as t,
    };
    let db = database("learning_pages").await;
    let state = t::test_app_state(db.clone());
    let now = bson::DateTime::now();
    let configs = db.collection::<bson::Document>(CONFIG_COLLECTION_NAME);
    for (from, to) in [(0, 0), (0, 1), (1, 32), (32, 96)] {
        if to > 0 {
            db.collection("users")
                .insert_many((from..to).map(|i| t::test_user(&id(i), UserType::Person)))
                .await
                .unwrap();
        }
        add(&db,CONFIG_COLLECTION_NAME,(from..to).map(|i|doc!{"_id":id(i),"owner_id":id(i),"enabled":true,"learning_epoch":1_i64,"config_revision":0_i64,"threshold":15_i64,"created_at":now,"updated_at":now})).await;
        add(&db,assistant_agent::COLLECTION_NAME,(from..to).map(|i|doc!{"_id":id(i),"user_id":id(i),"machine_access":{"version":2_i32,"revision":1_i64,"assignments":{}},"kind":"specialist","name":"worker","created_by":id(i),"model":"auto","created_at":now,"updated_at":now})).await;
        add(&db,assistant_conversation::COLLECTION_NAME,(from..to).map(|i|doc!{"_id":id(i),"user_id":id(i),"agent_id":id(i),"title":"test","model":"auto","credential_api_key_id":id(i),"learning_epoch":1_i64,"automation_thread":false,"guest_turn":false,"message_count":0_i64,"created_at":now,"updated_at":now})).await;
        for (on, limit) in [(false, 3), (true, 5)] {
            flag(&db, FLAG_KEY, on).await;
            budget(
                DbJob::Learning,
                tick(&state, &mut String::new()),
                if to == 0 { 1 } else { limit },
            )
            .await
            .unwrap();
        }
    }
    let org = id(100);
    db.collection("users")
        .insert_one(t::test_user(&org, UserType::Org))
        .await
        .unwrap();
    add(&db,org_membership::COLLECTION_NAME,std::iter::once(doc!{"_id":id(94),"org_user_id":&org,"member_user_id":id(94),"role":"admin","created_at":now})).await;
    configs
        .update_one(
            doc! {"_id":id(94)},
            doc! {"$set":{"owner_id":&org,"enabled_by":id(94)}},
        )
        .await
        .unwrap();
    db.collection::<bson::Document>(assistant_agent::COLLECTION_NAME)
        .update_one(doc! {"_id":id(94)}, doc! {"$set":{"user_id":&org}})
        .await
        .unwrap();
    db.collection::<bson::Document>(assistant_conversation::COLLECTION_NAME)
        .update_one(doc! {"_id":id(94)}, doc! {"$set":{"agent_owner_id":&org}})
        .await
        .unwrap();
    add(&db,MEMBERS_COLLECTION_NAME,std::iter::once(doc!{"_id":id(94),"agent_id":id(94),"member_user_id":id(94),"opted_in":true,"learning_epoch":1_i64,"created_at":now,"updated_at":now})).await;
    for i in [94, 95] {
        add(&db,assistant_message::COLLECTION_NAME,["user","assistant"].into_iter().enumerate().map(|(seq,role)|doc!{"_id":id(200+i*2+seq),"user_id":id(i),"conversation_id":id(i),"seq":seq as i64+1,"turn_id":id(i),"role":role,"text":"test","status":"completed","origin":"user","created_at":now})).await;
    }
    configs
        .update_one(doc! {"_id":id(64)}, doc! {"$unset":{"owner_id":""}})
        .await
        .unwrap();
    let mut after = String::new();
    for _ in 0..3 {
        tick(&state, &mut after).await.unwrap();
    }
    assert_eq!(
        configs
            .count_documents(doc! {"eligible_count":1})
            .await
            .unwrap(),
        2
    );
    db.collection::<bson::Document>(assistant_message::COLLECTION_NAME)
        .delete_many(doc! {})
        .await
        .unwrap();
    // An unreadable membership falls back to live checks without stopping
    // the personal count from decreasing when its evidence disappears.
    add(
        &db,
        org_membership::COLLECTION_NAME,
        std::iter::once(
            doc! {"_id":id(93),"org_user_id":&org,"member_user_id":id(93),"role":"member"},
        ),
    )
    .await;
    after = id(63);
    assert!(tick(&state, &mut after).await.is_err());
    assert!(
        configs
            .find_one(doc! {"_id":id(95),"eligible_count":0})
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(after, id(95));
    db.drop().await.unwrap();
}
