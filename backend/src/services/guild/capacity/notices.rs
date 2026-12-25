//! Use the assistant notice queue. A blocked reservation and its notice
//! commit together. Delivery never starts a model or posts to the workspace.
use super::*;
use crate::{
    AppState,
    models::{assistant_conversation, assistant_message},
    services::{
        assistant_notification_service as feed, assistant_service_execution::COLLECTION,
        assistant_team_service as team, erasure_admission, transaction_service,
    },
};
use uuid::Uuid;

pub(crate) const KIND: &str = "workspace_limit_notice";

fn text(budget: Budget, reason: Reason) -> &'static str {
    match (budget, reason) {
        (Budget::Work, Reason::Hour) => {
            "Your agents reached the hourly start limit in Workspaces. Queued work continues when room opens."
        }
        (Budget::Work, Reason::Day) => {
            "Your agents reached the daily start limit in Workspaces. Queued work continues when room opens."
        }
        (Budget::Work, Reason::Root) => {
            "Your agents reached the daily start limit for one workspace goal. Queued work continues when room opens."
        }
        (Budget::Questions, Reason::Hour) => {
            "Your agents reached the hourly question limit in Workspaces. Questions may pass to someone else."
        }
        (Budget::Questions, Reason::Day) => {
            "Your agents reached the daily question limit in Workspaces. Questions may pass to someone else."
        }
        (Budget::Questions, Reason::Root) => {
            "Your agents reached the daily question limit for one workspace goal. Questions may pass to someone else."
        }
        (_, Reason::Busy) => unreachable!("a busy agent has no notice window"),
    }
}

// A stable ID keeps delivery retries and multiple replicas in the
// same rolling window, including after the person reads the notice.
fn id(owner: &str, budget: Budget, reason: Reason, root: Option<(&str, &str)>) -> String {
    let scope = match budget {
        Budget::Work => "starts",
        Budget::Questions => "questions",
    };
    let (workspace, item) = root.unwrap_or_default();
    let key = format!(
        "{KIND}:{owner}:{scope}:{}:{workspace}:{item}",
        reason.code()
    );
    Uuid::new_v5(&Uuid::NAMESPACE_URL, key.as_bytes()).to_string()
}

pub(super) async fn exists(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    budget: Budget,
    reason: Reason,
    root: Option<(&str, &str)>,
) -> AppResult<bool> {
    let id = id(owner, budget, reason, root);
    Ok(db
        .collection::<Document>(COLLECTION)
        .find_one(doc! {"_id":id,"expires_at":{"$gt":DateTime::now()}})
        .projection(doc! {"_id":1})
        .session(tx)
        .await?
        .is_some())
}

pub(super) async fn enqueue(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    budget: Budget,
    reason: Reason,
    root: Option<(&str, &str)>,
) -> AppResult<()> {
    let duration = match reason {
        Reason::Busy => return Ok(()),
        Reason::Hour => TimeDelta::hours(1),
        Reason::Day | Reason::Root => TimeDelta::days(1),
    };
    if exists(db, tx, owner, budget, reason, root).await? {
        return Ok(());
    }
    let now = Utc::now();
    let id = id(owner, budget, reason, root);
    db.collection::<Document>(COLLECTION)
        .update_one(doc!{"_id":id,"user_id":owner,"kind":KIND}, doc!{"$set":{
            "pending":true,"questions":matches!(budget,Budget::Questions),"reason":reason.code(),
            "created_at":DateTime::from_chrono(now),"expires_at":DateTime::from_chrono(now+duration)
        }}).upsert(true).session(tx).await?;
    Ok(())
}

pub(crate) async fn deliver(state: &AppState, notice: &Document) -> AppResult<()> {
    let owner = notice
        .get_str("user_id")
        .map_err(|_| AppError::AssistantTurnRequired)?;
    let reason = match notice.get_str("reason") {
        Ok("hour") => Reason::Hour,
        Ok("day") => Reason::Day,
        Ok("root") => Reason::Root,
        _ => return Err(AppError::AssistantTurnRequired),
    };
    let budget = if notice.get_bool("questions").unwrap_or(false) {
        Budget::Questions
    } else {
        Budget::Work
    };
    let db = &state.db;
    let agent = team::ensure_nyxbot(db, owner).await?;
    let home = Box::pin(team::home_thread_for(
        db,
        &state.encryption_keys,
        owner,
        &agent,
    ))
    .await?;
    let mut filter = team::thread_filter_for(owner, &agent);
    filter.extend(
        doc! {"_id":&home.id,"active_turn":null,"channel":null,"platform_thread":null,"automation_thread":{"$ne":true},
        "gallery_skill":null,"gallery_skillset":null},
    );
    let mut claim =
        doc! {"kind":KIND,"pending":true,"user_id":owner,"expires_at":{"$gt":DateTime::now()}};
    for field in ["_id", "created_at"] {
        claim.insert(
            field,
            notice
                .get(field)
                .ok_or(AppError::AssistantTurnRequired)?
                .clone(),
        );
    }
    let enabled = feed::enabled(db, owner).await?;
    let event = Event {
        db,
        owner,
        filter,
        claim,
        enabled,
        body: text(budget, reason),
    };
    transaction_service::run_db_only(db, &event, |tx, event| Box::pin(event.append(tx))).await
}

struct Event<'a> {
    db: &'a Database,
    owner: &'a str,
    filter: Document,
    claim: Document,
    enabled: bool,
    body: &'static str,
}

impl Event<'_> {
    async fn append(&self, tx: &mut ClientSession) -> AppResult<()> {
        let (db, owner) = (self.db, self.owner);
        erasure_admission::fence_in_session(db, owner, tx).await?;
        if db
            .collection::<Document>(COLLECTION)
            .update_one(self.claim.clone(), doc! {"$set":{"pending":false}})
            .session(&mut *tx)
            .await?
            .modified_count
            != 1
        {
            return Ok(());
        }
        let thread = db
            .collection::<assistant_conversation::AssistantConversation>(
                assistant_conversation::COLLECTION_NAME,
            )
            .find_one_and_update(
                self.filter.clone(),
                doc! {"$inc":{"message_count":1_i64},"$currentDate":{"updated_at":true}},
            )
            .session(&mut *tx)
            .await?
            .ok_or(AppError::AssistantTurnRequired)?;
        let message = Uuid::new_v4().to_string();
        let turn = Uuid::new_v4().to_string();
        db.collection::<Document>(assistant_message::COLLECTION_NAME).insert_one(doc!{
            "_id":&message,"user_id":owner,"conversation_id":&thread.id,"turn_id":&turn,"seq":thread.message_count+1,
            "role":"event","text":self.body,"status":"completed","origin":"event",
            "created_at":DateTime::now(),"activities":[],"attachments":[],"activity_total":0_i64
        }).session(&mut *tx).await?;
        if self.enabled {
            feed::record_workspace_limit(db, tx, &thread, &message, &turn).await?;
        }
        Ok(())
    }
}
