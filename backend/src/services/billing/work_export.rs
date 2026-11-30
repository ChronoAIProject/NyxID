use crate::{
    errors::AppResult,
    models::{assistant_conversation, assistant_message, trigger, trigger_run},
};
use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{self, Document, doc},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub const PAGE_SIZE: usize = 500;

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct WorkItem {
    pub id: String,
    #[serde(
        deserialize_with = "bson::serde_helpers::chrono_datetime_as_bson_datetime::deserialize"
    )]
    pub date: DateTime<Utc>,
    pub agent_id: Option<String>,
    pub source: String,
    pub success: bool,
}

pub async fn page(
    db: &Database,
    owner: &str,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    after: Option<(&str, &str)>,
) -> AppResult<Vec<WorkItem>> {
    let range =
        doc! {"$gte":bson::DateTime::from_chrono(from),"$lt":bson::DateTime::from_chrono(to)};
    let mut messages = doc! {
        "user_id":owner,"role":"assistant",
        "$or":[{"turn_metadata.work.settled_at":range.clone()},
            {"turn_metadata.work.settled_at":null,"turn_metadata":{"$type":"object"},"created_at":range.clone()}],
        "status":{"$in":["completed","failed","cancelled","stopped"]},
        "origin":{"$ne":"trigger"},"turn_metadata.work.trigger_run_id":null,"automation_work":null
    };
    let mut runs = doc! {"user_id":owner,"finished_at":range,"outcome":{"$in":["completed","failed","skipped"]}};
    if let Some((source, id)) = after {
        if source == "chat" {
            messages.insert("turn_id", doc! {"$gt":id});
        } else {
            messages.insert("_id", doc! {"$in":[]});
            runs.insert("_id", doc! {"$gt":id});
        }
    }
    let pipeline = vec![
        doc! {"$match":messages},
        doc! {"$lookup":{"from":assistant_conversation::COLLECTION_NAME,"localField":"conversation_id","foreignField":"_id",
        "pipeline":[{"$match":{"_id":crate::services::channel_guest_access::exclude_hosted_conversations(),"user_id":owner,"group_id":null,"collaboration":null,"platform_thread":null,
            "guest_model_setup":{"$ne":true},"channel.org_execution":null,"meta_grant":null}},
            {"$project":{"agent_id":1}}],"as":"thread"}},
        doc! {"$unwind":"$thread"},
        doc! {"$group":{"_id":"$turn_id","date":{"$min":{"$ifNull":["$turn_metadata.work.settled_at","$created_at"]}},"agent_id":{"$max":"$thread.agent_id"},
        "success":{"$min":{"$eq":["$status","completed"]}}}},
        doc! {"$project":{"_id":0,"id":"$_id","date":1,"source":{"$literal":"chat"},"agent_id":1,"success":1}},
        doc! {"$unionWith":{"coll":trigger_run::COLLECTION_NAME,"pipeline":[
            {"$match":runs},
            {"$lookup":{"from":trigger::COLLECTION_NAME,"localField":"trigger_id","foreignField":"_id",
                "pipeline":[{"$match":{"user_id":owner}},{"$project":{"source":1}}],"as":"trigger"}},
            {"$match":{"$expr":{"$eq":[{"$ifNull":["$source",{"$first":"$trigger.source"}]},"schedule"]}}},
            {"$project":{"_id":0,"id":"$_id","date":"$finished_at","source":{"$literal":"schedule"},
                "agent_id":{"$ifNull":["$agent_id","$configured_agent_id"]},
                "success":{"$eq":[{"$ifNull":["$execution_outcome","$outcome"]},"completed"]}}}
        ]}},
        doc! {"$sort":{"source":1,"id":1}},
        doc! {"$limit":PAGE_SIZE as i64+1},
    ];
    let mut cursor = db
        .collection::<Document>(assistant_message::COLLECTION_NAME)
        .aggregate(pipeline)
        .allow_disk_use(true)
        .max_time(std::time::Duration::from_secs(10))
        .await
        .map_err(crate::services::admin_usage_service::query_error)?;
    let mut rows = Vec::new();
    while let Some(doc) = cursor
        .try_next()
        .await
        .map_err(crate::services::admin_usage_service::query_error)?
    {
        rows.push(bson::from_document(doc).map_err(|_| {
            crate::errors::AppError::Internal("Invalid work export metadata".into())
        })?);
    }
    Ok(rows)
}
