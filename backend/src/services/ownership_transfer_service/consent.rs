use super::{TransferPreview, access, map_transaction_error, transaction_result};
use crate::services::{
    audit_service::{
        self, AuditActor,
        required::{TextField, text},
    },
    org_membership_authority, org_service,
    service_history::transaction,
};
use crate::{
    errors::{AppError, AppResult},
    models::{
        org_membership::{COLLECTION_NAME as MEMBERS, MemberScopeSource, OrgMembership, OrgRole},
        org_role_scope::COLLECTION_NAME as SCOPES,
        ownership_transfer::{
            CloseOutcome, ClosedTransfer, PENDING_COLLECTION_NAME as PENDING, PendingTransfer,
        },
        session::COLLECTION_NAME as SESSIONS,
        user::COLLECTION_NAME as USERS,
    },
};
use bson::{Document, doc};
use chrono::{Duration, Utc};
use futures::TryStreamExt;
use mongodb::{ClientSession, Database};
use uuid::Uuid;

pub(crate) const READINESS: &str = "ownership:offer-closure-v1";

#[cfg(test)]
tokio::task_local! {
    pub(crate) static COLLISION: crate::services::api_key_mutation_service::TransactionCollisionHook;
    pub(crate) static DEADLINE_CLOCK: bson::DateTime;
}

#[cfg(test)]
pub(super) async fn after_reads() {
    if let Ok(hook) = COLLISION.try_with(Clone::clone) {
        hook.begin_attempt();
        hook.after_reads().await;
    }
}

fn unavailable() -> AppError {
    AppError::NotFound("Pending transfer is unavailable".into())
}

pub(super) fn receipt_conflict(
    receipt: &super::OwnershipTransfer,
    person: Option<&str>,
) -> AppError {
    if let (Some(winner), Some(caller)) = (receipt.accepted_by.as_deref(), person)
        && winner != caller
    {
        return AppError::Conflict("This transfer was accepted by another administrator".into());
    }
    AppError::Conflict("Transfer request ID was already used for another operation".into())
}

pub(super) fn live() -> Document {
    let now = bson::DateTime::now();
    #[cfg(test)]
    let now = DEADLINE_CLOCK.try_with(|time| *time).unwrap_or(now);
    doc! {"handover.draft":{"$ne":true},"accepted_at":null, "closed":null, "expires_at":{"$gt":now}}
}

fn decided(outcome: CloseOutcome) -> AppError {
    AppError::Conflict(
        match outcome {
            CloseOutcome::Declined => "This transfer has already been declined",
            CloseOutcome::Withdrawn => "This transfer has already been withdrawn",
        }
        .into(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn propose(
    db: &Database,
    tx: &mut ClientSession,
    preview: &TransferPreview,
    request: &str,
    actor: &AuditActor,
    first_party_human: bool,
    platform_authority: bool,
    session_id: Option<&str>,
) -> AppResult<PendingTransfer> {
    let rows = db.collection::<PendingTransfer>(PENDING);
    if let Some(row) = rows
        .find_one(doc! {"_id": request})
        .session(&mut *tx)
        .await?
    {
        if row.actor_user_id == actor.user_id
            && row.actor_api_key_id == actor.api_key_id
            && row.resource_kind == preview.kind.name()
            && row.resource_id == preview.resource_id
            && row.new_owner_user_id == preview.new_owner_user_id
            && row.preview_version == preview.version
            && row.closed.is_none()
            && row.accepted_at.is_none()
            && row.expires_at > Utc::now()
        {
            return Ok(row);
        }
        return Err(AppError::Conflict(
            "Review the transfer with a new request ID".into(),
        ));
    }
    let row = PendingTransfer {
        handover: None,
        accepted_at: None,
        closed: None,
        request_id: request.into(),
        invitation_id: Uuid::new_v4().to_string(),
        actor_user_id: actor.user_id.clone(),
        actor_api_key_id: actor.api_key_id.clone(),
        actor_key_name: actor
            .api_key_name
            .as_deref()
            .map(|s| text(TextField::KeyName, s)),
        actor_ip_address: actor
            .ip_address
            .as_deref()
            .map(|s| text(TextField::ForwardedIp, s)),
        actor_user_agent: actor
            .user_agent
            .as_deref()
            .map(|s| text(TextField::UserAgent, s)),
        actor_session_id: session_id.map(str::to_owned),
        first_party_human,
        platform_authority,
        tool_transfer: Some(preview.tool_transfer),
        resource_kind: preview.kind.name().into(),
        resource_id: preview.resource_id.clone(),
        resource_name: preview.name.clone(),
        include_memory: preview.specialist.as_ref().map(|s| s.include_memory),
        previous_owner_user_id: preview.previous_owner_user_id.clone(),
        new_owner_user_id: preview.new_owner_user_id.clone(),
        preview_version: preview.version.clone(),
        routes_to_retire: preview.routes_to_retire,
        expires_at: Utc::now() + Duration::hours(24),
    };
    rows.insert_one(&row).session(tx).await?;
    Ok(row)
}

pub(super) async fn admin_owners(
    db: &Database,
    person: &str,
    sending: bool,
) -> AppResult<Vec<String>> {
    let memberships: Vec<_> = db
        .collection::<OrgMembership>(MEMBERS)
        .find(doc! {"member_user_id":person,"revoked_at":null,"role":OrgRole::Admin.as_str()})
        .await?
        .try_collect()
        .await?;
    let mut owners = vec![person.to_owned()];
    if memberships.is_empty() {
        return Ok(owners);
    }
    let ids: Vec<_> = memberships.iter().map(|m| &m.org_user_id).collect();
    let active = db
        .collection::<Document>(USERS)
        .distinct(
            "_id",
            doc! {"_id":{"$in":&ids}, "user_type":"org","is_active":true},
        )
        .await?;
    // Sender authority requires unrestricted management, including inherited scopes.
    let limited = if sending {
        db.collection::<Document>(SCOPES)
            .distinct("org_user_id", doc! {"org_user_id":{"$in":ids}, "role":"admin", "allowed_service_ids":{"$ne":null}})
            .await?
    } else {
        Vec::new()
    };
    for m in memberships {
        let id = bson::Bson::String(m.org_user_id.clone());
        let restricted = if m.scope_source == MemberScopeSource::Inherit {
            limited.contains(&id)
        } else {
            m.allowed_service_ids.is_some()
        };
        if active.contains(&id) && !(sending && restricted) {
            owners.push(m.org_user_id);
        }
    }
    Ok(owners)
}

pub(crate) async fn incoming(db: &Database, person: &str) -> AppResult<Vec<PendingTransfer>> {
    let mut filter = live();
    filter.insert(
        "new_owner_user_id",
        doc! {"$in":admin_owners(db, person, false).await?},
    );
    Ok(db
        .collection::<PendingTransfer>(PENDING)
        .find(filter)
        .sort(doc! {"expires_at":1})
        .await?
        .try_collect()
        .await?)
}

#[derive(Default, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct OutgoingQuery {
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub resource_kind: Option<super::ResourceKind>,
    pub resource_id: Option<String>,
}

pub(crate) async fn outgoing(
    db: &Database,
    actor: &AuditActor,
    session_id: Option<&str>,
    platform: access::OwnershipPlatformAccess,
    query: OutgoingQuery,
) -> AppResult<(Vec<PendingTransfer>, Option<String>)> {
    let limit = query.limit.unwrap_or(25);
    if !(1..=100).contains(&limit) {
        return Err(AppError::ValidationError(
            "Invalid outgoing page size".into(),
        ));
    }
    let mut session = db.client().start_session().await?;
    let person = &actor.user_id;
    let admin = access::authorize(
        db,
        &mut session,
        person,
        actor.api_key_id.as_deref(),
        person,
        false,
        platform,
    )
    .await?;
    let owners = admin_owners(db, person, true).await?;
    let mut filter = live();
    let mut own = doc! {"platform_authority":false,"previous_owner_user_id":{"$in":owners}};
    own.insert("handover.takeover", bson::Bson::Null);
    if let Some(key) = &actor.api_key_id {
        own.extend(doc! {"actor_user_id":person, "actor_api_key_id":key});
        filter.extend(own);
    } else {
        let mut privileged = doc! {"platform_authority":true};
        if !admin {
            privileged.insert("actor_user_id", person);
        }
        let mut branches = vec![own, privileged];
        if let Some(id) = session_id {
            let orgs = super::takeover::sent_organizations(db, person, id).await?;
            if !orgs.is_empty() {
                branches.push(doc! {"actor_user_id":person,"resource_kind":"handover",
                "handover.takeover.org_id":{"$in":orgs}});
            }
        }
        filter.insert("$or", branches);
    }
    if let Some(kind) = query.resource_kind {
        filter.insert("resource_kind", kind.name());
    }
    if let Some(resource) = query.resource_id {
        filter.insert("resource_id", resource);
    }
    if let Some(cursor) = query.cursor {
        let invalid = || AppError::ValidationError("Invalid outgoing cursor".into());
        let (time, id) = cursor.split_once(':').ok_or_else(invalid)?;
        let expires = bson::DateTime::from_millis(time.parse().map_err(|_| invalid())?);
        let id = Uuid::parse_str(id).map_err(|_| invalid())?.to_string();
        filter.insert(
            "$and",
            vec![doc! {"$or":[
                {"expires_at":{"$gt":expires}},
                {"expires_at":expires,"invitation_id":{"$gt":id}}
            ]}],
        );
    }
    let mut pipeline = vec![
        doc! {"$match":filter},
        doc! {"$sort":{"expires_at":1,"invitation_id":1}},
    ];
    // Check the live kind for legacy offers and services converted to Tools.
    // Filter before pagination so an invisible row cannot displace a visible one.
    let mut visible = vec![
        doc! {"resource_kind":{"$ne":"service"}},
        doc! {"tool_transfer":{"$ne":true},"catalog.offering_kind":{"$ne":"tool"},
        "$or":[{"platform_authority":false},{"tool_transfer":false},{"catalog.0":{"$exists":true}}]},
    ];
    if admin {
        visible.push(doc! {"platform_authority":true});
    }
    pipeline.extend([
        doc! {"$lookup":{"from":super::SERVICES,"localField":"resource_id","foreignField":"_id",
        "pipeline":[{"$project":{"offering_kind":1}}],"as":"catalog"}},
        doc! {"$match":{"$or":visible}},
        doc! {"$unset":"catalog"},
    ]);
    pipeline.push(doc! {"$limit":i64::from(limit)+1});
    let mut items: Vec<PendingTransfer> = db
        .collection::<PendingTransfer>(PENDING)
        .aggregate(pipeline)
        .with_type::<PendingTransfer>()
        .await?
        .try_collect()
        .await?;
    let next = if items.len() > limit as usize {
        items.truncate(limit as usize);
        items.last().map(|last| {
            format!(
                "{}:{}",
                last.expires_at.timestamp_millis(),
                last.invitation_id
            )
        })
    } else {
        None
    };
    Ok((items, next))
}

pub(crate) async fn for_recipient(
    db: &Database,
    invitation: &str,
    person: &str,
) -> AppResult<PendingTransfer> {
    let row = db
        .collection::<PendingTransfer>(PENDING)
        .find_one(doc! {"handover.draft":{"$ne":true},"invitation_id":invitation,"expires_at":{"$gt":bson::DateTime::now()}})
        .await?
        .ok_or_else(unavailable)?;
    if person != row.new_owner_user_id
        && !crate::services::org_service::is_admin(db, person, &row.new_owner_user_id).await?
    {
        return Err(unavailable());
    }
    if let Some(closed) = &row.closed {
        return Err(decided(closed.outcome));
    }
    Ok(row)
}

pub(super) async fn fence_recipient(
    db: &Database,
    tx: &mut ClientSession,
    person: &str,
    destination: &str,
) -> AppResult<()> {
    if person == destination {
        return org_membership_authority::fence_live_member(db, person, tx).await;
    }
    if !org_membership_authority::fence_owner_write_in_session(db, tx, person, destination).await?
        || db
            .collection::<Document>(USERS)
            .find_one(doc! {"_id":destination,"is_active":true})
            .session(tx)
            .await?
            .is_none()
    {
        return Err(unavailable());
    }
    Ok(())
}

pub(super) async fn claim(
    db: &Database,
    tx: &mut ClientSession,
    request: &str,
    invitation: &str,
    person: &str,
    destination: &str,
    enforce_admin_mfa: bool,
) -> AppResult<AuditActor> {
    fence_recipient(db, tx, person, destination).await?;
    let mut filter = live();
    filter.extend(doc! {"_id":request,"invitation_id":invitation,"new_owner_user_id":destination});
    let row = db
        .collection::<PendingTransfer>(PENDING)
        .find_one_and_update(filter, doc! {"$set":{"accepted_at":bson::DateTime::now()}})
        .session(&mut *tx)
        .await?
        .ok_or_else(|| AppError::Conflict("This transfer is no longer pending".into()))?;
    if row.actor_session_id.is_some() || (row.platform_authority && enforce_admin_mfa) {
        if row.platform_authority && enforce_admin_mfa && !row.first_party_human {
            return Err(AppError::Forbidden(
                "Sender must renew transfer authorization in a first-party session".into(),
            ));
        }
        let sid = row.actor_session_id.ok_or_else(|| {
            AppError::Forbidden("Sender must renew transfer authorization".into())
        })?;
        let mut filter = doc! {"_id":sid,"user_id":&row.actor_user_id,"revoked":false,"expires_at":{"$gt":bson::DateTime::now()}};
        if row.platform_authority && enforce_admin_mfa {
            filter.insert("mfa_assured", true);
            if db
                .collection::<Document>(USERS)
                .find_one(doc! {"_id":&row.actor_user_id,"mfa_enabled":true})
                .session(&mut *tx)
                .await?
                .is_none()
            {
                return Err(AppError::MfaStepUpRequired);
            }
        }
        if db
            .collection::<Document>(SESSIONS)
            .update_one(filter, doc! {"$inc":{"ownership_transfer_revision":1_i64}})
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        {
            return Err(AppError::Forbidden(
                "Sender must renew transfer authorization".into(),
            ));
        }
    }
    Ok(AuditActor {
        user_id: row.actor_user_id,
        api_key_id: row.actor_api_key_id,
        api_key_name: row.actor_key_name,
        ip_address: row.actor_ip_address,
        user_agent: row.actor_user_agent,
    })
}

pub(crate) struct Closure {
    pub invitation: String,
    pub outcome: CloseOutcome,
    pub actor: AuditActor,
    pub platform: access::OwnershipPlatformAccess,
    pub session_id: Option<String>,
}

impl Closure {
    async fn authorize(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        row: &PendingTransfer,
    ) -> AppResult<()> {
        let person = &self.actor.user_id;
        let key = self.actor.api_key_id.as_deref();
        if self.outcome == CloseOutcome::Declined {
            if key.is_some() {
                return Err(unavailable());
            }
            fence_recipient(db, tx, person, &row.new_owner_user_id).await?;
        } else {
            self.authorize_sender(db, tx, row).await?;
        }
        if row.resource_kind == "connection" && self.session_id.is_none() {
            return Err(AppError::Forbidden(
                "A first-party session is required".into(),
            ));
        }
        if matches!(row.resource_kind.as_str(), "automation" | "handover") {
            let required = || AppError::Forbidden("A live first-party session is required".into());
            let id = self.session_id.as_deref().ok_or_else(required)?;
            if db.collection::<Document>(SESSIONS)
                .update_one(doc!{"_id":id,"user_id":person,"revoked":false,"expires_at":{"$gt":bson::DateTime::now()}},
                    doc!{"$inc":{"ownership_transfer_revision":1_i64}})
                .session(tx).await?.matched_count != 1 {
                return Err(required());
            }
        }
        Ok(())
    }

    async fn authorize_sender(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        row: &PendingTransfer,
    ) -> AppResult<()> {
        let person = &self.actor.user_id;
        let key = self.actor.api_key_id.as_deref();
        if let Some(d) = super::takeover::departure(row) {
            if key.is_some()
                || person != &row.actor_user_id
                || !super::takeover::live_organization(db, tx, &d.org_id).await?
                || !org_membership_authority::fence_owner_write_in_session(
                    db, tx, person, &d.org_id,
                )
                .await?
            {
                return Err(unavailable());
            }
            return Ok(());
        }
        if key.is_some() && (row.actor_user_id != *person || row.actor_api_key_id.as_deref() != key)
        {
            return Err(unavailable());
        }
        if row.platform_authority && key.is_some() {
            return Err(unavailable());
        }
        let tool = if row.resource_kind == "service" {
            let current = db
                .collection::<Document>(super::SERVICES)
                .find_one(doc! {"_id":&row.resource_id})
                .projection(doc! {"offering_kind":1})
                .session(&mut *tx)
                .await?;
            row.tool_transfer == Some(true)
                || current
                    .as_ref()
                    .is_some_and(|doc| doc.get_str("offering_kind") == Ok("tool"))
                || (row.platform_authority && row.tool_transfer.is_none() && current.is_none())
        } else {
            false
        };
        let authority = if row.platform_authority && (tool || row.actor_user_id != *person) {
            access::require_tool_admin(db, tx, person, key, true, true, self.platform).await
        } else if tool {
            return Err(unavailable());
        } else {
            // A platform proposer can retract their own offer after demotion.
            // Fence the proposer independently of the asset owner's permissions.
            let owner = if row.platform_authority {
                person
            } else {
                &row.previous_owner_user_id
            };
            access::authorize(
                db,
                tx,
                person,
                key,
                owner,
                true,
                access::OwnershipPlatformAccess::Absent,
            )
            .await
            .map(|_| ())
        };
        authority.map_err(|error| match error {
            AppError::Forbidden(_) => unavailable(),
            other => other,
        })
    }

    async fn apply(
        &self,
        db: &Database,
        tx: &mut ClientSession,
    ) -> AppResult<Option<PendingTransfer>> {
        let rows = db.collection::<PendingTransfer>(PENDING);
        let row = rows
            .find_one(doc! {"handover.draft":{"$ne":true},"invitation_id":&self.invitation})
            .session(&mut *tx)
            .await?
            .ok_or_else(unavailable)?;
        #[cfg(test)]
        after_reads().await;
        self.authorize(db, tx, &row).await?;
        if row.accepted_at.is_some() {
            return Err(AppError::Conflict(
                "This transfer has already been accepted".into(),
            ));
        }
        let chain = audit_service::audit_chain_hmac_key()
            .ok_or_else(|| AppError::Internal("Audit chain unavailable".into()))?;
        let identity = format!(
            "{}:{}:{}",
            row.invitation_id,
            self.actor.user_id,
            self.actor.api_key_id.as_deref().unwrap_or_default()
        );
        let fingerprint = audit_service::keyed_fingerprint(
            Some(chain),
            b"ownership-transfer-decision",
            identity.as_bytes(),
        )
        .ok_or_else(|| AppError::Internal("Audit chain unavailable".into()))?;
        if let Some(closed) = row.closed {
            return if closed.outcome == self.outcome && closed.actor_fingerprint == fingerprint {
                Ok(None)
            } else {
                Err(decided(closed.outcome))
            };
        }
        let mut filter = live();
        filter.extend(doc! {"_id":&row.request_id, "invitation_id":&self.invitation});
        let closed = ClosedTransfer {
            outcome: self.outcome,
            actor_fingerprint: fingerprint,
        };
        let encoded = bson::to_bson(&closed)
            .map_err(|_| AppError::Internal("Invalid transfer decision".into()))?;
        if rows
            .update_one(filter, doc! {"$set":{"closed":encoded}})
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        {
            // The snapshot contained an undecided offer. A concurrent write
            // triggers a transaction retry, leaving only deadline loss here.
            return Err(AppError::OwnershipTransferExpired);
        }
        let event = match self.outcome {
            CloseOutcome::Declined => "ownership_transfer_declined",
            CloseOutcome::Withdrawn => "ownership_transfer_withdrawn",
        };
        if super::takeover::departure(&row).is_some() {
            let outcome = match self.outcome {
                CloseOutcome::Declined => "declined",
                CloseOutcome::Withdrawn => "withdrawn",
            };
            super::takeover::record(db, tx, &row, outcome).await?;
            return Ok(Some(row));
        }
        if row.handover.is_some() {
            super::handover::audit(db, tx, &row, &self.actor.user_id, event).await?;
            return Ok(Some(row));
        }
        for owner in [&row.previous_owner_user_id, &row.new_owner_user_id] {
            // Scope each audit row to that owner's export. Record the actual
            // decision maker separately and omit request headers and key labels.
            let subject = AuditActor {
                user_id: owner.clone(),
                api_key_id: None,
                api_key_name: None,
                ip_address: None,
                user_agent: None,
            };
            audit_service::log_actor_event_in_session(
                db,
                tx,
                chain,
                &subject,
                event,
                serde_json::json!({
                    "owner_user_id":owner,"actor_user_id":self.actor.user_id,
                    "actor_api_key_id":self.actor.api_key_id, "invitation_id":self.invitation,
                    "resource_kind":row.resource_kind,"resource_id":row.resource_id,
                    "outcome":self.outcome,
                }),
            )
            .await?;
        }
        Ok(Some(row))
    }
}

/// Only the transaction winner receives a delivery target.
pub(crate) async fn close(db: &Database, action: &Closure) -> AppResult<Option<PendingTransfer>> {
    crate::services::security_readiness_service::require_serving(db, READINESS).await?;
    transaction::run_send(db, &(db, action), |tx, (db, action)| {
        Box::pin(async move { transaction_result(action.apply(db, tx).await) })
    })
    .await
    .map_err(map_transaction_error)
}

async fn notice_targets(
    db: &Database,
    owner: &str,
    proposer: Option<&str>,
) -> AppResult<Vec<String>> {
    let direct = proposer.unwrap_or(owner);
    let active_org = db
        .collection::<Document>(USERS)
        .find_one(doc! {"_id":owner,"is_active":true,"user_type":"org"})
        .projection(doc! {"_id":1})
        .await?
        .is_some();
    if active_org {
        let mut targets = org_service::list_admin_user_ids(db, owner).await?;
        if let Some(user) = proposer
            && org_service::is_member(db, user, owner).await?
        {
            targets.push(user.to_owned());
        }
        Ok(targets)
    } else {
        Ok(vec![direct.to_owned()])
    }
}

pub(crate) async fn notify(
    state: &crate::AppState,
    row: &PendingTransfer,
    action: &Closure,
) -> AppResult<()> {
    let db = &state.db;
    let targets = match action.outcome {
        CloseOutcome::Declined if super::takeover::departure(row).is_some() => {
            vec![row.actor_user_id.clone()]
        }
        CloseOutcome::Withdrawn => notice_targets(db, &row.new_owner_user_id, None).await?,
        CloseOutcome::Declined => {
            let mut targets =
                notice_targets(db, &row.previous_owner_user_id, Some(&row.actor_user_id)).await?;
            if row.platform_authority
                && let Ok(kind) =
                    serde_json::from_value::<super::ResourceKind>(row.resource_kind.clone().into())
                && let Ok(mut session) = db.client().start_session().await
                && let Ok(current) =
                    access::resource_owner(db, &mut session, kind, &row.resource_id).await
            {
                targets.extend(notice_targets(db, &current, None).await?);
            }
            targets
        }
    };
    // A person can be both the proposer and a current administrator.
    let recipients = db
        .collection::<Document>(USERS)
        .find(doc! {"_id":{"$in":targets},"user_type":"person","is_active":true})
        .projection(doc! {"_id":1})
        .await?;
    recipients
        .try_for_each_concurrent(4, |user| async move {
            if let Ok(id) = user.get_str("_id") {
                let _ = crate::services::notification_service::send_ownership_decision(
                    state,
                    id,
                    &action.invitation,
                    action.outcome,
                )
                .await;
            }
            Ok(())
        })
        .await?;
    Ok(())
}
