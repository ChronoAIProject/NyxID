//! Organization authority for a former member's handover.
use super::*;
use crate::services::{
    audit_service::{self, AuditActor},
    security_effect_service,
};
use crate::{
    models::{
        org_membership::{COLLECTION_NAME as MEMBERS, OrgMembership},
        ownership_transfer::{Departure, PENDING_COLLECTION_NAME as PENDING, PendingTransfer},
    },
    services::{erasure_admission, feature_flag_service as flags, security_readiness_service},
};
use std::collections::BTreeSet;

pub(crate) const READINESS: &str = "handovers:admin-takeover-v1";

pub(super) const OAUTH_BOT: &str =
    "This bot uses personal OAuth. The recipient must connect a new bot.";
pub(super) const INCOMPLETE_BOT: &str =
    "This bot cannot move because its channel assignment is incomplete.";

pub(super) fn personal_oauth(platform: &str, review: &TransferPreview) -> bool {
    // Messenger page tokens and Instagram account grants come from the
    // owner's own Meta login and are stored inside the bot, without a key ID.
    matches!(platform, "x" | "instagram" | "messenger") || review.oauth_credential_id.is_some()
}

pub(super) enum Assignment {
    Unassigned,
    Active(Box<crate::models::nyxbot_channel::NyxbotChannel>),
    Incomplete,
}

pub(super) async fn standalone_assignment(
    db: &Database,
    tx: &mut ClientSession,
    source: &str,
    bot: &str,
    generation: i64,
) -> AppResult<Assignment> {
    use crate::models::nyxbot_channel::{COLLECTION_NAME, NyxbotChannel};
    let mut cursor = db
        .collection::<Document>(COLLECTION_NAME)
        .find(doc! {
            "channel_bot_id":bot,"status":{"$ne":"disconnected"}
        })
        .limit(2)
        .session(&mut *tx)
        .await?;
    let mut assignments: Vec<_> = cursor.stream(&mut *tx).try_collect().await?;
    let Some(raw) = assignments.pop() else {
        return Ok(Assignment::Unassigned);
    };
    let version = raw.get_i64("bot_ownership_version").unwrap_or_default();
    let link: NyxbotChannel = bson::from_document(raw).map_err(|_| denied())?;
    if !assignments.is_empty()
        || version != generation
        || link.user_id != source
        || link.org_specialist.is_some()
        || link.status != "active"
        || link.bot_owner_id.as_deref().is_some_and(|id| id != source)
    {
        return Ok(Assignment::Incomplete);
    }
    Ok(Assignment::Active(Box::new(link)))
}

pub(super) async fn check_overlap(
    db: &Database,
    tx: &mut ClientSession,
    row: &PendingTransfer,
) -> AppResult<()> {
    let h = row.handover.as_ref().ok_or_else(denied)?;
    let owner = &row.previous_owner_user_id;
    // Serialize both kinds of proposal before looking for conflicting slots.
    db.collection::<Document>(USERS)
        .update_one(
            doc! {"_id":owner},
            doc! {"$inc":{"ownership_transfer_revision":1_i64}},
        )
        .session(&mut *tx)
        .await?;
    let mut filter = consent::live();
    filter.extend(
        doc! {"previous_owner_user_id":owner,"resource_kind":"handover",
        "handover.items.slot":{"$in":h.items.iter().map(|item|&item.slot).collect::<Vec<_>>()}},
    );
    if h.takeover.is_none() {
        filter.insert("handover.takeover", doc! {"$ne":null});
    }
    if db
        .collection::<Document>(PENDING)
        .find_one(filter)
        .projection(doc! {"_id":1})
        .session(tx)
        .await?
        .is_some()
    {
        return Err(AppError::Conflict(
            "An item already has a pending handover.".into(),
        ));
    }
    Ok(())
}

fn denied() -> AppError {
    AppError::Forbidden("Administrative handover is unavailable.".into())
}

pub(super) fn departure(row: &PendingTransfer) -> Option<&Departure> {
    row.handover.as_ref()?.takeover.as_deref()
}

pub(crate) struct Initiator {
    pub admin: String,
    pub session: String,
    pub org: String,
    pub source: String,
}

impl Initiator {
    pub(super) fn matches(&self, row: &PendingTransfer) -> bool {
        self.admin == row.actor_user_id
            && self.source == row.previous_owner_user_id
            && departure(row).is_some_and(|d| d.org_id == self.org)
    }
    pub(super) async fn departure(&self, db: &Database) -> AppResult<Departure> {
        authorize_admin(db, &self.org, &self.admin, &self.session).await?;
        if self.source == self.admin
            || erasure_admission::is_erasure_accepted(db, &self.source).await?
        {
            return Err(denied());
        }
        let membership = db
            .collection::<OrgMembership>(MEMBERS)
            .find_one(doc! {"org_user_id":&self.org,"member_user_id":&self.source})
            .await?
            .ok_or_else(denied)?;
        if db
            .collection::<Document>(USERS)
            .find_one(account(&self.source, "person", false))
            .projection(doc! {"_id":1})
            .await?
            .is_none()
        {
            return Err(denied());
        }
        Ok(Departure {
            org_id: self.org.clone(),
            membership_id: membership.id,
            revoked_at: bson::DateTime::from_chrono(membership.revoked_at.ok_or_else(denied)?),
            eligibility_revision: membership.eligibility_revision,
        })
    }
}

fn account(id: &str, kind: &str, active: bool) -> Document {
    let mut filter = doc! {"_id":id,"user_type":kind,"platform_personal_deleting":{"$ne":true}};
    if active {
        filter.insert("is_active", true);
    }
    filter
}

async fn gate(db: &Database, actor: &str) -> AppResult<()> {
    if !flags::personal_flag_enabled(db, actor, flags::ADMIN_TAKEOVER).await? {
        return Err(denied());
    }
    security_readiness_service::require_serving(db, READINESS).await?;
    reconnect::gate(db, actor).await
}

pub(super) async fn live_organization(
    db: &Database,
    tx: &mut ClientSession,
    org: &str,
) -> AppResult<bool> {
    Ok(db
        .collection::<Document>(USERS)
        .find_one(account(org, "org", true))
        .projection(doc! {"_id":1})
        .session(tx)
        .await?
        .is_some())
}

pub(super) async fn sent_organizations(
    db: &Database,
    admin: &str,
    session: &str,
) -> AppResult<Vec<String>> {
    if db.collection::<Document>(crate::models::session::COLLECTION_NAME)
        .find_one(doc!{"_id":session,"user_id":admin,"revoked":false,"expires_at":{"$gt":bson::DateTime::now()}})
        .projection(doc!{"_id":1}).await?.is_none()
        || db.collection::<Document>(USERS).find_one(account(admin,"person",true))
            .projection(doc!{"_id":1}).await?.is_none()
        || erasure_admission::is_erasure_accepted(db,admin).await? {
        return Ok(vec![]);
    }
    // Takeover uses the live Admin role even with a scoped service catalog.
    let orgs = db
        .collection::<Document>(MEMBERS)
        .distinct(
            "org_user_id",
            doc! {"member_user_id":admin,"revoked_at":null,"role":"admin"},
        )
        .await?;
    Ok(db
        .collection::<Document>(USERS)
        .distinct(
            "_id",
            doc! {"_id":{"$in":orgs},
            "user_type":"org","is_active":true,"platform_personal_deleting":{"$ne":true}},
        )
        .await?
        .into_iter()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect())
}

pub(super) async fn authorize_admin(
    db: &Database,
    org: &str,
    admin: &str,
    session: &str,
) -> AppResult<()> {
    gate(db, admin).await?;
    if db.collection::<Document>(crate::models::session::COLLECTION_NAME)
        .find_one(doc!{"_id":session,"user_id":admin,"revoked":false,"expires_at":{"$gt":bson::DateTime::now()}})
        .projection(doc!{"_id":1}).await?.is_none()
        || db.collection::<Document>(USERS).count_documents(doc!{"$or":[account(org,"org",true),account(admin,"person",true)]}).await? != 2
        || !crate::services::org_service::is_admin(db,admin,org).await?
        || erasure_admission::is_erasure_accepted(db,admin).await? {
        return Err(denied());
    }
    Ok(())
}

// Write the same authority rows as demotion, departure, rejoin and erasure.
// Review callers abort their snapshot. Offer and acceptance commit these fences.
pub(super) async fn fence(
    db: &Database,
    tx: &mut ClientSession,
    row: &PendingTransfer,
) -> AppResult<()> {
    let d = departure(row).ok_or_else(denied)?;
    let admin = &row.actor_user_id;
    let source = &row.previous_owner_user_id;
    let dest = &row.new_owner_user_id;
    if admin == source
        || source == dest
        || !row.first_party_human
        || row.actor_api_key_id.is_some()
        || row.platform_authority
        || row.resource_kind != "handover"
    {
        return Err(denied());
    }
    gate(db, admin).await?;
    handover::session_fence(
        db,
        tx,
        admin,
        row.actor_session_id.as_deref().ok_or_else(denied)?,
    )
    .await?;
    for person in BTreeSet::from([admin, source, dest]) {
        erasure_admission::fence_in_session(db, person, tx).await?;
    }
    let bump = doc! {"$inc":{"membership_authority_revision":1_i64}};
    for filter in [
        account(&d.org_id, "org", true),
        account(admin, "person", true),
        account(source, "person", false),
        account(dest, "person", true),
    ] {
        if db
            .collection::<Document>(USERS)
            .update_one(filter, bump.clone())
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        {
            return Err(denied());
        }
    }
    // One membership per (organization, person), including revoked rows.
    for filter in [
        doc! {"org_user_id":&d.org_id,"member_user_id":admin,"role":"admin","revoked_at":null},
        doc! {"org_user_id":&d.org_id,"member_user_id":dest,"role":{"$in":["admin","member"]},"revoked_at":null},
        doc! {"_id":&d.membership_id,"org_user_id":&d.org_id,"member_user_id":source,
        "revoked_at":d.revoked_at,"$expr":{"$eq":[{"$ifNull":["$eligibility_revision",0_i64]},d.eligibility_revision]}},
    ] {
        if db
            .collection::<Document>(MEMBERS)
            .update_one(filter, bump.clone())
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        {
            return Err(denied());
        }
    }
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Serialize)]
pub(crate) struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

impl Query {
    pub(super) fn size(&self) -> AppResult<usize> {
        match self.limit.unwrap_or(25) {
            n @ 1..=100 => Ok(n as usize),
            _ => Err(AppError::ValidationError("Invalid page size".into())),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Person {
    pub id: String,
    pub name: String,
}

pub(crate) async fn inventory(
    db: &Database,
    actor: &Initiator,
    query: Query,
) -> AppResult<Page<handover::Choice>> {
    actor.departure(db).await?;
    let size = query.size()?;
    let mut items = Vec::new();
    let mut after = query
        .cursor
        .as_deref()
        .map(|v| v.split_once(':').ok_or_else(denied))
        .transpose()?;
    for (kind, coll, mut filter, key) in [
        (
            "specialist",
            crate::models::assistant_agent::COLLECTION_NAME,
            doc! {"kind":"specialist","destroyed_at":null},
            "name",
        ),
        (
            "automation",
            crate::models::trigger::COLLECTION_NAME,
            doc! {"delivery.type":"assistant"},
            "label",
        ),
        (
            "connection",
            USER_SERVICES,
            doc! {"is_active":true,"deleted_at":null},
            "slug",
        ),
        ("channel_bot", BOTS, doc! {"is_active":true}, "label"),
    ] {
        if let Some((marker, id)) = after {
            if marker != kind {
                continue;
            }
            valid_id(id)?;
            filter.insert("_id", doc! {"$gt":id});
            after = None;
        }
        filter.insert("user_id", &actor.source);
        let mut rows = db
            .collection::<Document>(coll)
            .find(filter)
            .sort(doc! {"_id":1})
            .projection(doc! {"_id":1,key:1})
            .limit((size + 1 - items.len()) as i64)
            .await?;
        while let Some(r) = rows.try_next().await? {
            items.push(handover::Choice {
                kind: kind.into(),
                id: r.get_str("_id").map_err(|_| denied())?.into(),
                name: r.get_str(key).unwrap_or_default().into(),
            });
        }
        if items.len() > size {
            break;
        }
    }
    if after.is_some() {
        return Err(denied());
    }
    let next_cursor =
        (items.len() > size).then(|| format!("{}:{}", items[size - 1].kind, items[size - 1].id));
    items.truncate(size);
    Ok(Page { items, next_cursor })
}

pub(crate) async fn people(
    db: &Database,
    org: &str,
    admin: &str,
    session: &str,
    source: Option<String>,
    query: Query,
) -> AppResult<Page<Person>> {
    let recipients = source.is_some();
    if let Some(source) = source {
        Initiator {
            admin: admin.into(),
            session: session.into(),
            org: org.into(),
            source,
        }
        .departure(db)
        .await?;
    } else {
        authorize_admin(db, org, admin, session).await?;
    }
    let size = query.size()?;
    let mut filter = doc! {"org_user_id":org};
    let mut user = doc! {"user_type":"person","platform_personal_deleting":{"$ne":true}};
    if recipients {
        filter.extend(doc! {"role":{"$in":["admin","member"]},"revoked_at":null});
        user.insert("is_active", true);
    } else {
        filter.insert("revoked_at", doc! {"$type":"date"});
    }
    if let Some(cursor) = query.cursor {
        valid_id(&cursor)?;
        filter.insert("member_user_id", doc! {"$gt":cursor});
    }
    let mut items:Vec<Person> = db.collection::<Document>(MEMBERS).aggregate(vec![
        doc!{"$match":filter},
        doc!{"$sort":{"member_user_id":1}},
        doc!{"$lookup":{"from":USERS,"localField":"member_user_id","foreignField":"_id",
            "pipeline":[{"$match":user},{"$project":{"display_name":1}}],"as":"person"}},
        doc!{"$unwind":"$person"},
        doc!{"$lookup":{"from":erasure_admission::COLLECTION,"localField":"member_user_id","foreignField":"_id",
            "pipeline":[{"$match":{"erasure_accepted":true}},{"$project":{"_id":1}}],"as":"closed"}},
        doc!{"$match":{"closed.0":{"$exists":false}}},
        doc!{"$limit":size as i64+1},
        doc!{"$project":{"_id":0,"id":"$member_user_id","name":{"$ifNull":["$person.display_name","$member_user_id"]}}},
    ]).with_type::<Person>().await?.try_collect().await?;
    let next_cursor = (items.len() > size).then(|| items[size - 1].id.clone());
    items.truncate(size);
    Ok(Page { items, next_cursor })
}

const OFFERED: &str = "handover_takeover_offered";
const ACCEPTED: &str = "handover_takeover_accepted";
const CANCELLED: &str = "handover_takeover_cancelled";

#[derive(Serialize, Deserialize)]
struct Facts {
    actor_user_id: String,
    org_user_id: String,
    previous_owner_user_id: String,
    new_owner_user_id: String,
    invitation_id: String,
    revision: String,
    counts: std::collections::BTreeMap<String, u32>,
    outcome: String,
}

pub(super) async fn record(
    db: &Database,
    tx: &mut ClientSession,
    row: &PendingTransfer,
    outcome: &str,
) -> AppResult<()> {
    let d = departure(row).ok_or_else(denied)?;
    let event = match outcome {
        "offered" => OFFERED,
        "accepted" => ACCEPTED,
        "declined" | "withdrawn" | "rejoined" => CANCELLED,
        _ => return Err(denied()),
    };
    let facts = Facts {
        actor_user_id: row.actor_user_id.clone(),
        org_user_id: d.org_id.clone(),
        previous_owner_user_id: row.previous_owner_user_id.clone(),
        new_owner_user_id: row.new_owner_user_id.clone(),
        invitation_id: row.invitation_id.clone(),
        revision: row.preview_version.clone(),
        counts: row.handover.as_ref().ok_or_else(denied)?.counts.clone(),
        outcome: outcome.into(),
    };
    let mut intents = Vec::new();
    for owner in BTreeSet::from([
        &d.org_id,
        &row.actor_user_id,
        &row.previous_owner_user_id,
        &row.new_owner_user_id,
    ]) {
        let subject = AuditActor {
            user_id: owner.clone(),
            api_key_id: None,
            api_key_name: None,
            ip_address: None,
            user_agent: None,
        };
        intents.push(audit_service::required::intent_preserving_actor(
            &subject,
            event,
            Some(serde_json::json!(&facts)),
        )?);
    }
    security_effect_service::enqueue_in_session(db, tx, &intents).await?;
    // The source trail is durable history. Store only delivery work on the
    // short-lived offer so notifications can never precede commit.
    db.collection::<Document>(PENDING)
        .update_one(
            doc! {"_id":&row.request_id},
            doc! {"$push":{"takeover_notices":outcome}},
        )
        .session(tx)
        .await?;
    Ok(())
}

pub(crate) async fn rejoined(
    db: &Database,
    tx: &mut ClientSession,
    org: &str,
    source: &str,
) -> AppResult<()> {
    let rows = db.collection::<PendingTransfer>(PENDING);
    let mut filter = consent::live();
    filter.extend(doc! {"previous_owner_user_id":source,"handover.takeover.org_id":org});
    while let Some(row) = rows
        .find_one_and_update(
            filter.clone(),
            doc! {"$set":{
                "closed":{"outcome":"withdrawn","actor_fingerprint":"membership_reactivated"}
            }},
        )
        .session(&mut *tx)
        .await?
    {
        record(db, tx, &row, "rejoined").await?;
    }
    Ok(())
}

#[derive(Serialize)]
pub(crate) struct Notice {
    pub organization: String,
    pub admin: String,
    pub recipient: String,
    pub counts: std::collections::BTreeMap<String, u32>,
    pub outcome: String,
    pub at: String,
}

fn display(names: &HashMap<String, OwnerIdentity>, key: &str) -> String {
    names
        .get(key)
        .and_then(|n| n.name.clone())
        .unwrap_or_else(|| key.into())
}

pub(crate) async fn history(db: &Database, person: &str, query: Query) -> AppResult<Page<Notice>> {
    let size = query.size()?;
    let mut filter = doc! {"user_id":person,"event_data.previous_owner_user_id":person,
    "event_type":{"$in":[OFFERED,ACCEPTED,CANCELLED]}};
    if let Some(cursor) = query.cursor {
        let seq = cursor
            .parse::<i64>()
            .map_err(|_| AppError::ValidationError("Invalid history cursor".into()))?;
        filter.insert("seq", doc! {"$lt":seq});
    }
    #[derive(Deserialize)]
    struct Event {
        seq: i64,
        event_data: Facts,
        created_at: bson::DateTime,
    }
    let mut rows: Vec<Event> = db
        .collection::<Event>(crate::models::audit_log::COLLECTION_NAME)
        .find(filter)
        .projection(doc! {"seq":1,"event_data":1,"created_at":1})
        .sort(doc! {"seq":-1})
        .limit(size as i64 + 1)
        .await?
        .try_collect()
        .await?;
    let next_cursor = (rows.len() > size).then(|| rows[size - 1].seq.to_string());
    rows.truncate(size);
    let ids: Vec<_> = rows
        .iter()
        .flat_map(|r| {
            let f = &r.event_data;
            [
                f.org_user_id.as_str(),
                f.actor_user_id.as_str(),
                f.new_owner_user_id.as_str(),
            ]
        })
        .collect();
    let names = owner_identities(db, &ids).await?;
    let items = rows
        .into_iter()
        .map(|event| {
            let f = event.event_data;
            Notice {
                organization: display(&names, &f.org_user_id),
                admin: display(&names, &f.actor_user_id),
                recipient: display(&names, &f.new_owner_user_id),
                counts: f.counts,
                outcome: f.outcome,
                at: event.created_at.to_chrono().to_rfc3339(),
            }
        })
        .collect();
    Ok(Page { items, next_cursor })
}

pub(crate) async fn deliver(state: &crate::AppState) -> AppResult<()> {
    #[derive(Deserialize)]
    struct PendingNotice {
        actor_user_id: String,
        previous_owner_user_id: String,
        new_owner_user_id: String,
        takeover_notices: Vec<String>,
        handover: crate::models::ownership_transfer::Handover,
    }
    let db = &state.db;
    for _ in 0..25 {
        // Claim once. An ambiguous provider response never triggers a retry.
        let Some(row) = db
            .collection::<PendingNotice>(PENDING)
            .find_one_and_update(
                doc! {"takeover_notices.0":{"$exists":true}},
                doc! {"$pop":{"takeover_notices":-1}},
            )
            .await?
        else {
            break;
        };
        let org = &row.handover.takeover.as_ref().ok_or_else(denied)?.org_id;
        let names =
            owner_identities(db, &[org, &row.actor_user_id, &row.new_owner_user_id]).await?;
        let counts = &row.handover.counts;
        let count = |kind: &str| counts.get(kind).copied().unwrap_or_default();
        let body = format!(
            "Organization {}. Admin {}. Recipient {}. Specialists {}. Automations {}. Connections {}. Channel bots {}.",
            display(&names, org),
            display(&names, &row.actor_user_id),
            display(&names, &row.new_owner_user_id),
            count("specialist"),
            count("automation"),
            count("connection"),
            count("channel_bot")
        );
        let outcome = match row.takeover_notices.first().map(String::as_str) {
            Some("offered") => "offered",
            Some("accepted") => "accepted",
            _ => "cancelled",
        };
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            crate::services::notification_service::send_takeover(
                state,
                &row.previous_owner_user_id,
                outcome,
                body,
            ),
        )
        .await;
    }
    Ok(())
}
