use super::TransferPreview;
use crate::services::{
    audit_service::{
        AuditActor,
        required::{TextField, text},
    },
    org_membership_authority,
};
use crate::{
    errors::{AppError, AppResult},
    models::{
        org_membership::{COLLECTION_NAME as MEMBERS, OrgMembership, OrgRole},
        ownership_transfer::{PENDING_COLLECTION_NAME as PENDING, PendingTransfer},
        session::COLLECTION_NAME as SESSIONS,
        user::COLLECTION_NAME as USERS,
    },
};
use bson::{Document, doc};
use chrono::{Duration, Utc};
use futures::TryStreamExt;
use mongodb::{ClientSession, Database};
use uuid::Uuid;

fn unavailable() -> AppError {
    AppError::NotFound("Pending transfer is unavailable".into())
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
            && row.expires_at > Utc::now()
        {
            return Ok(row);
        }
        return Err(AppError::Conflict(
            "Review the transfer with a new request ID".into(),
        ));
    }
    let row = PendingTransfer {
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

pub(crate) async fn incoming(db: &Database, person: &str) -> AppResult<Vec<PendingTransfer>> {
    let mut owners = vec![person.to_owned()];
    let orgs: Vec<String> = db
        .collection::<OrgMembership>(MEMBERS)
        .find(doc! {"member_user_id":person,"revoked_at":null,"role":OrgRole::Admin.as_str()})
        .await?
        .map_ok(|m| m.org_user_id)
        .try_collect()
        .await?;
    owners.extend(orgs);
    Ok(db.collection::<PendingTransfer>(PENDING)
        .find(doc! {"new_owner_user_id":{"$in":owners},"expires_at":{"$gt":bson::DateTime::now()}, "accepted_at":null})
        .sort(doc! {"expires_at":1}).await?.try_collect().await?)
}

pub(crate) async fn for_recipient(
    db: &Database,
    invitation: &str,
    person: &str,
) -> AppResult<PendingTransfer> {
    let row = db
        .collection::<PendingTransfer>(PENDING)
        .find_one(doc! {"invitation_id":invitation,"expires_at":{"$gt":bson::DateTime::now()}})
        .await?
        .ok_or_else(unavailable)?;
    if person != row.new_owner_user_id
        && !crate::services::org_service::is_admin(db, person, &row.new_owner_user_id).await?
    {
        return Err(unavailable());
    }
    Ok(row)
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
    org_membership_authority::fence_live_member(db, person, &mut *tx).await?;
    if person != destination {
        org_membership_authority::fence_org(db, destination, &mut *tx).await?;
        if db.collection::<OrgMembership>(MEMBERS)
            .find_one(doc! {"org_user_id":destination, "member_user_id":person, "role":"admin", "revoked_at":null})
            .session(&mut *tx).await?.is_none() { return Err(unavailable()); }
    }
    let row = db
        .collection::<PendingTransfer>(PENDING)
        .find_one_and_update(
            doc! {"_id":request,"invitation_id":invitation,"new_owner_user_id":destination,
            "expires_at":{"$gt":bson::DateTime::now()},"accepted_at":null},
            doc! {"$set":{"accepted_at":bson::DateTime::now()}},
        )
        .session(&mut *tx)
        .await?
        .ok_or_else(unavailable)?;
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
