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
fn key(
    owner: &str,
    organization: Option<&str>,
    budget: Budget,
    reason: Reason,
    root: Option<(&str, &str)>,
) -> String {
    let scope = match budget {
        Budget::Work => "starts",
        Budget::Questions => "questions",
    };
    let (workspace, item) = root.unwrap_or_default();
    let key = format!(
        "{KIND}:{owner}:{scope}:{}:{workspace}:{item}",
        reason.code()
    );
    match organization {
        Some(org) => format!("{key}:{org}"),
        None => key,
    }
}

pub(super) async fn exists(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    kind: OwnerKind,
    budget: Budget,
    reason: Reason,
    root: Option<(&str, &str)>,
) -> AppResult<bool> {
    let mut ids = Vec::new();
    let mut add = |id: &str, org: Option<&str>| {
        ids.push(
            Uuid::new_v5(
                &Uuid::NAMESPACE_URL,
                key(id, org, budget, reason, root).as_bytes(),
            )
            .to_string(),
        )
    };
    if kind.is_person() {
        add(owner, None);
    } else {
        let mut admins = db
            .collection::<Document>(crate::models::org_membership::COLLECTION_NAME)
            .find(doc! {"org_user_id":owner,"role":"admin","revoked_at":null})
            .projection(doc! {"member_user_id":1})
            .session(&mut *tx)
            .await?;
        while let Some(admin) = admins.next(&mut *tx).await.transpose()? {
            if let Ok(id) = admin.get_str("member_user_id") {
                add(id, Some(owner));
            }
        }
    }
    Ok(ids.is_empty()
        || db
            .collection::<Document>(COLLECTION)
            .count_documents(doc! {"_id":{"$in":&ids},"expires_at":{"$gt":DateTime::now()}})
            .session(tx)
            .await?
            == ids.len() as u64)
}

pub(super) async fn enqueue(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    budget: Budget,
    reason: Reason,
    root: Option<(&str, &str)>,
) -> AppResult<()> {
    enqueue_for(db, tx, owner, None, budget, reason, root).await
}

pub(super) async fn organization(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    budget: Budget,
    reason: Reason,
    root: Option<(&str, &str)>,
) -> AppResult<()> {
    let mut admins = db
        .collection::<Document>(crate::models::org_membership::COLLECTION_NAME)
        .find(doc! {"org_user_id":owner,"role":"admin","revoked_at":null})
        .projection(doc! {"member_user_id":1})
        .session(&mut *tx)
        .await?;
    while let Some(admin) = admins.next(&mut *tx).await.transpose()? {
        if let Ok(id) = admin.get_str("member_user_id") {
            enqueue_for(db, tx, id, Some(owner), budget, reason, root).await?;
        }
    }
    Ok(())
}

async fn enqueue_for(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    organization: Option<&str>,
    budget: Budget,
    reason: Reason,
    root: Option<(&str, &str)>,
) -> AppResult<()> {
    let duration = match reason {
        Reason::Busy => return Ok(()),
        Reason::Hour => TimeDelta::hours(1),
        Reason::Day | Reason::Root => TimeDelta::days(1),
    };
    let key = key(owner, organization, budget, reason, root);
    queue_notice(
        db,
        tx,
        owner,
        organization,
        &key,
        duration,
        doc! {"questions":matches!(budget,Budget::Questions),"reason":reason.code()},
    )
    .await
}

pub(in crate::services::guild) async fn funding_notice(
    db: &Database,
    org: &str,
    reason: super::super::credit::Reason,
) -> AppResult<()> {
    transaction_service::run_db_only(db, &(db, org, reason), |tx, &(db, org, reason)| {
        Box::pin(async move {
            let mut admins = db
                .collection::<Document>(crate::models::org_membership::COLLECTION_NAME)
                .find(doc! {"org_user_id":org,"role":"admin","revoked_at":null})
                .projection(doc! {"member_user_id":1})
                .session(&mut *tx)
                .await?;
            while let Some(admin) = admins.next(&mut *tx).await.transpose()? {
                if let Ok(id) = admin.get_str("member_user_id") {
                    let key = format!("{KIND}:{id}:funding:{}:{org}", reason.code());
                    queue_notice(
                        db,
                        tx,
                        id,
                        Some(org),
                        &key,
                        TimeDelta::hours(1),
                        doc! {"reason":reason.code()},
                    )
                    .await?;
                }
            }
            Ok(())
        })
    })
    .await
}

async fn queue_notice(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    organization: Option<&str>,
    key: &str,
    duration: TimeDelta,
    mut fields: Document,
) -> AppResult<()> {
    let id = Uuid::new_v5(&Uuid::NAMESPACE_URL, key.as_bytes()).to_string();
    let now = Utc::now();
    // A stable ID keeps delivery retries and multiple replicas in the
    // same rolling window, including after the person reads the notice.
    let queue = db.collection::<Document>(COLLECTION);
    if queue
        .find_one(doc! {"_id":&id,"expires_at":{"$gt":DateTime::from_chrono(now)}})
        .projection(doc! {"_id":1})
        .session(&mut *tx)
        .await?
        .is_none()
    {
        fields.extend(
            doc! {"pending":true,"created_at":DateTime::from_chrono(now),
            "expires_at":DateTime::from_chrono(now+duration)},
        );
        if let Some(org) = organization {
            // This notice is personal even though its triggering work is not.
            match erasure_admission::fence_in_session(db, owner, tx).await {
                Err(AppError::Conflict(_)) => return Ok(()),
                result => result?,
            }
            fields.insert("organization", org);
        }
        queue
            .update_one(
                doc! {"_id":id,"user_id":owner,"kind":KIND},
                doc! {"$set":fields},
            )
            .upsert(true)
            .session(tx)
            .await?;
    }
    Ok(())
}

pub(crate) async fn deliver(state: &AppState, notice: &Document) -> AppResult<()> {
    let owner = notice
        .get_str("user_id")
        .map_err(|_| AppError::AssistantTurnRequired)?;
    let budget = if notice.get_bool("questions").unwrap_or(false) {
        Budget::Questions
    } else {
        Budget::Work
    };
    let db = &state.db;
    let org = notice.get_str("organization").ok();
    let body = match notice.get_str("reason") {
        Ok("hour") => text(budget, Reason::Hour),
        Ok("day") => text(budget, Reason::Day),
        Ok("root") => text(budget, Reason::Root),
        Ok(code) if org.is_some() => super::super::credit::Reason::parse(code)
            .ok_or(AppError::AssistantTurnRequired)?
            .text(),
        _ => return Err(AppError::AssistantTurnRequired),
    };
    if let Some(org) = org
        && !crate::services::org_service::is_admin(db, owner, org).await?
    {
        db.collection::<Document>(COLLECTION).update_one(doc!{"_id":notice.get_str("_id").map_err(|_|AppError::AssistantTurnRequired)?,"user_id":owner,"organization":org,"created_at":notice.get("created_at").cloned()},doc!{"$set":{"pending":false}}).await?;
        return Ok(());
    }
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
        org,
        enabled,
        body,
    };
    transaction_service::run_db_only(db, &event, |tx, event| Box::pin(event.append(tx))).await
}

struct Event<'a> {
    db: &'a Database,
    owner: &'a str,
    filter: Document,
    claim: Document,
    org: Option<&'a str>,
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
        let body = if let Some(org) = self.org {
            if db.collection::<Document>(crate::models::org_membership::COLLECTION_NAME)
                .find_one(doc!{"org_user_id":org,"member_user_id":owner,"revoked_at":null,"role":"admin"})
                .session(&mut *tx).await?.is_none() {
                return Ok(());
            }
            self.body
                .replacen("Your agents", "Your organization’s agents", 1)
        } else {
            self.body.to_owned()
        };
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
            "role":"event","text":body,"status":"completed","origin":"event",
            "created_at":DateTime::now(),"activities":[],"attachments":[],"activity_total":0_i64
        }).session(&mut *tx).await?;
        if self.enabled {
            feed::record_workspace_limit(db, tx, &thread, &message, &turn).await?;
        }
        Ok(())
    }
}
