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

pub(in crate::services::guild) async fn confirmation_notice(
    db: &Database,
    share: &crate::models::guild_share::Share,
) -> AppResult<()> {
    use crate::models::{guild_answer, guild_run, guild_share};
    transaction_service::run_db_only(
        db,
        &(db, share),
        |tx, &(db, share)| {
            Box::pin(async move {
                let org = &share.user_id;
                let generation = share.generation;
                let id = &share.id;
                // Pin the suspension to this publication. Restoring a previous
                // grant set cannot silently undo the need for a new review.
                let changed = db.collection::<Document>(guild_share::COLLECTION_NAME)
                    .update_one(doc!{"_id":id,"generation":generation,"desired":true,"organization.requires_confirmation":false},
                    doc!{"$set":{"organization.requires_confirmation":true}})
                    .session(&mut *tx).await?;
                if changed.matched_count == 0 {
                    return Ok(());
                }
                let filter = doc! {"user_id":org,"workspace_id":&share.workspace_id,"agent_id":&share.agent_id,
                    "generation":generation,"owner_kind":"organization","phase":{"$ne":"ended"}};
                for name in [guild_run::COLLECTION_NAME, guild_answer::COLLECTION_NAME] {
                    db.collection::<Document>(name)
                        .update_many(filter.clone(),doc! {"$set":{"needs_confirmation":true,"wait_signal":&share.workspace_id}})
                        .session(&mut *tx).await?;
                }
                let mut admins = db
                    .collection::<Document>(crate::models::org_membership::COLLECTION_NAME)
                    .find(doc! {"org_user_id":org,"role":"admin","revoked_at":null})
                    .projection(doc! {"member_user_id":1})
                    .session(&mut *tx)
                    .await?;
                while let Some(row) = admins.next(&mut *tx).await.transpose()? {
                    if let Ok(person) = row.get_str("member_user_id") {
                        let key = format!("{KIND}:{person}:confirmation:{id}:{generation}");
                        queue_notice(
                            db,
                            tx,
                            person,
                            Some(org),
                            &key,
                            limits::RECEIPT_TTL,
                            doc! {"reason":"needs_confirmation","share":id,"generation":generation},
                        )
                        .await?;
                    }
                }
                Ok(())
            })
        },
    )
    .await
}

pub(in crate::services::guild) async fn review_notice(
    db: &Database,
    tx: &mut ClientSession,
    run: &crate::models::guild_run::Run,
    card: &str,
) -> AppResult<()> {
    use crate::models::{assistant_agent, org_membership};
    let org = &run.user_id;
    let agent = db
        .collection::<assistant_agent::AssistantAgent>(assistant_agent::COLLECTION_NAME)
        .find_one(doc! {"_id":&run.agent_id,"user_id":org,"destroyed_at":null})
        .session(&mut *tx)
        .await?
        .ok_or(AppError::AssistantTurnRequired)?;
    let mut members = db
        .collection::<org_membership::OrgMembership>(org_membership::COLLECTION_NAME)
        .find(doc! {"org_user_id":org,"role":{"$in":["admin","member"]},"revoked_at":null})
        .session(&mut *tx)
        .await?;
    while let Some(member) = members.next(&mut *tx).await.transpose()? {
        let person = &member.member_user_id;
        let rights = crate::services::org_agent_service::member_rights(person, &agent, member.role);
        if rights.can_govern || rights.can_maintain {
            let key = format!("{KIND}:{person}:review:{card}");
            queue_notice(
                db,
                tx,
                person,
                Some(org),
                &key,
                limits::RECEIPT_TTL,
                doc! {"reason":"workspace_review","review":card},
            )
            .await?;
        }
    }
    Ok(())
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
                doc! {"$set":fields, "$unset":{"notice_due_at":1}},
            )
            .upsert(true)
            .session(tx)
            .await?;
    }
    Ok(())
}

// Collect a bounded page before the transaction. Only confirmed labels from
// the same organization can be shown, and each receipt is claimed in append.
struct Confirmation {
    claim: Document,
    share: Document,
    label: String,
}

fn label(value: &str) -> String {
    if team::looks_secret(value) {
        return "…".into();
    }
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect()
}

async fn confirmations(
    state: &AppState,
    owner: &str,
    org: &str,
    directory_unavailable: &mut bool,
) -> AppResult<Vec<Confirmation>> {
    use crate::models::{assistant_agent, guild_share};
    use futures::TryStreamExt;
    use guild_client::contract::{ids::WorkspaceId, org::Owner};
    let db = &state.db;
    let invalid = || AppError::AssistantTurnRequired;
    let filter = doc! {"kind":KIND,"organization":org,"user_id":owner,"reason":"needs_confirmation",
    "pending":true,"expires_at":{"$gt":DateTime::now()},
    "$or":[{"notice_due_at":null},{"notice_due_at":{"$lte":DateTime::now()}}]};
    let mut rows = db
        .collection::<Document>(COLLECTION)
        .find(filter.clone())
        .sort(doc! {"_id":1})
        .limit(24)
        .await?;
    let mut batch = Vec::new();
    let mut names = std::collections::HashMap::new();
    let directory = tokio::sync::OnceCell::new();
    while let Some(row) = rows.try_next().await? {
        let mut claim = filter.clone();
        claim.insert("_id", row.get_str("_id").map_err(|_| invalid())?);
        claim.insert(
            "created_at",
            *row.get_datetime("created_at").map_err(|_| invalid())?,
        );
        let share = doc! {"_id":row.get_str("share").map_err(|_|invalid())?,"user_id":org,
        "generation":row.get_i64("generation").map_err(|_|invalid())?,
        "desired":true,"organization.requires_confirmation":true};
        let mut entry = Confirmation {
            claim,
            share,
            label: String::new(),
        };
        let Some(current) = db
            .collection::<guild_share::Share>(guild_share::COLLECTION_NAME)
            .find_one(entry.share.clone())
            .await?
        else {
            batch.push(entry);
            continue;
        };
        let agent = db
            .collection::<Document>(assistant_agent::COLLECTION_NAME)
            .find_one(doc! {"_id":&current.agent_id,"user_id":org,"destroyed_at":null})
            .projection(doc! {"name":1})
            .await?;
        if let Some(name) = agent.as_ref().and_then(|a| a.get_str("name").ok()) {
            let place = match names.entry(current.workspace_id.clone()) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let directory = directory
                        .get_or_try_init(|| super::super::directory::Directory::connect(state))
                        .await
                        .map_err(|_| {
                            *directory_unavailable = true;
                            invalid()
                        })?;
                    let ws = WorkspaceId::try_from(current.workspace_id.clone())
                        .map_err(|_| invalid())?;
                    let disconnected = "a workspace that is no longer connected";
                    e.insert(match directory.client.get_workspace(&ws).await {
                        Ok(info)
                            if info.id == ws
                                && matches!(&info.owner,Owner::Organization(id) if id==org)
                                && !info.name.trim().is_empty() =>
                        {
                            label(&info.name)
                        }
                        Ok(_) => disconnected.into(),
                        Err(e) => match directory.rejected(&e) {
                            super::super::directory::DirectoryError::Refused => disconnected.into(),
                            _ => {
                                *directory_unavailable = true;
                                return Err(invalid());
                            }
                        },
                    })
                }
            };
            entry.label = format!("{} ({place})", label(name));
        }
        batch.push(entry);
    }
    Ok(batch)
}

pub(crate) async fn deliver(
    state: &AppState,
    notice: &Document,
    directory_unavailable: &mut bool,
) -> AppResult<()> {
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
        Ok("needs_confirmation") if org.is_some() => {
            "Review these agent settings in Workspaces. If you don’t have access, ask an organization administrator who is a member of the workspace to confirm."
        }
        Ok("workspace_review") if org.is_some() => {
            "A workspace agent needs approval. Open Approvals to review the request."
        }
        Ok(code) if org.is_some() => super::super::credit::Reason::parse(code)
            .ok_or(AppError::AssistantTurnRequired)?
            .text(),
        _ => return Err(AppError::AssistantTurnRequired),
    };
    let review = notice.get_str("review").ok();
    let permitted = if let Some(card) = review {
        match super::super::worker::authorization::reviews::recipient(state, owner, card).await {
            Ok(()) => true,
            Err(AppError::NotFound(_) | AppError::Forbidden(_)) => false,
            Err(e) => return Err(e),
        }
    } else if let Some(org) = org {
        crate::services::org_service::is_admin(db, owner, org).await?
    } else {
        true
    };
    if !permitted {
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
    let batch = match org {
        Some(org) if notice.get_str("reason") == Ok("needs_confirmation") => {
            Some(Box::pin(confirmations(state, owner, org, directory_unavailable)).await?)
        }
        _ => None,
    };
    let enabled = feed::enabled(db, owner).await?;
    let event = Event {
        db,
        owner,
        filter,
        claim,
        batch,
        org,
        review,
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
    batch: Option<Vec<Confirmation>>,
    org: Option<&'a str>,
    review: Option<&'a str>,
    enabled: bool,
    body: &'static str,
}

impl Event<'_> {
    async fn append(&self, tx: &mut ClientSession) -> AppResult<()> {
        let (db, owner) = (self.db, self.owner);
        erasure_admission::fence_in_session(db, owner, tx).await?;
        let mut labels = Vec::new();
        if let Some(batch) = &self.batch {
            for entry in batch {
                if db
                    .collection::<Document>(COLLECTION)
                    .update_one(entry.claim.clone(), doc! {"$set":{"pending":false}})
                    .session(&mut *tx)
                    .await?
                    .modified_count
                    == 1
                    && !entry.label.is_empty()
                    && db
                        .collection::<Document>(crate::models::guild_share::COLLECTION_NAME)
                        .find_one(entry.share.clone())
                        .projection(doc! {"_id":1})
                        .session(&mut *tx)
                        .await?
                        .is_some()
                {
                    labels.push(entry.label.as_str());
                }
            }
            if labels.is_empty() {
                return Ok(());
            }
        } else if db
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
            if let Some(card)=self.review {
                use crate::models::{org_membership,assistant_agent,guild_review};
                let Some(r)=db.collection::<Document>(guild_review::COLLECTION_NAME)
                    .find_one(doc!{"_id":card,"user_id":org,"phase":"pending","expires_at":{"$gt":DateTime::now()}}).session(&mut *tx).await? else{return Ok(())};
                let Some(member)=db.collection::<org_membership::OrgMembership>(org_membership::COLLECTION_NAME)
                    .find_one(doc!{"org_user_id":org,"member_user_id":owner,"revoked_at":null}).session(&mut *tx).await? else{return Ok(())};
                let Some(agent)=db.collection::<assistant_agent::AssistantAgent>(assistant_agent::COLLECTION_NAME)
                    .find_one(doc!{"_id":r.get_str("agent_id").map_err(|_|AppError::AssistantTurnRequired)?,"user_id":org,"destroyed_at":null}).session(&mut *tx).await? else{return Ok(())};
                let rights=crate::services::org_agent_service::member_rights(owner,&agent,member.role);
                if !rights.can_govern && !rights.can_maintain{return Ok(())}
            } else if db.collection::<Document>(crate::models::org_membership::COLLECTION_NAME)
                .find_one(doc!{"org_user_id":org,"member_user_id":owner,"revoked_at":null,"role":"admin"})
                .session(&mut *tx).await?.is_none() {
                return Ok(());
            }
            if labels.is_empty() {
                self.body
                    .replacen("Your agents", "Your organization’s agents", 1)
            } else {
                format!("{}\n{}", self.body, labels.join("\n"))
            }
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
