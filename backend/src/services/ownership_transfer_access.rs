use bson::{Document, doc};
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::{ClientSession, Database};

use crate::{
    errors::{AppError, AppResult},
    models::{
        api_key::{ApiKey, ApiKeyPurpose, COLLECTION_NAME as API_KEYS},
        org_membership::{
            COLLECTION_NAME as MEMBERSHIPS, MemberScopeSource, OrgMembership, OrgRole,
        },
        org_role_scope::{COLLECTION_NAME as ROLE_SCOPES, OrgRoleScope},
        user::{COLLECTION_NAME as USERS, User, UserType},
    },
};

use super::ownership_transfer_service::ResourceKind;
/// Whether the request may use the actor's live platform role.
#[derive(Clone, Copy)]
pub(crate) enum OwnershipPlatformAccess {
    Granted,
    Absent,
    Denied,
    StepUp,
}

impl OwnershipPlatformAccess {
    pub(super) fn granted(self) -> bool {
        matches!(self, Self::Granted)
    }

    fn denial_or(self, fallback: impl FnOnce() -> AppError) -> AppError {
        match self {
            Self::Denied => {
                AppError::Forbidden("A first-party admin session with MFA is required".into())
            }
            Self::StepUp => AppError::MfaStepUpRequired,
            _ => fallback(),
        }
    }
}

fn forbidden() -> AppError {
    AppError::Forbidden(
        "Asset ownership or organization admin access is required to transfer ownership".into(),
    )
}

async fn resource_document(
    db: &Database,
    session: &mut ClientSession,
    kind: ResourceKind,
    id: &str,
) -> AppResult<Document> {
    db.collection::<Document>(kind.collection())
        .find_one(kind.live_filter(id))
        .projection(doc! { "user_id": 1, "owner_user_id": 1, "created_by": 1, "name": 1, "label": 1, "slug": 1, "platform": 1, "offering_kind": 1 })
        .session(session).await?
        .ok_or_else(|| AppError::NotFound("Active resource not found".into()))
}

fn owner_from_document(resource: &Document, kind: ResourceKind) -> AppResult<String> {
    let owner = match kind {
        ResourceKind::ChannelBot
        | ResourceKind::Connection
        | ResourceKind::Specialist
        | ResourceKind::Automation => resource.get_str("user_id"),
        ResourceKind::Service => resource
            .get_str("owner_user_id")
            .or_else(|_| resource.get_str("created_by")),
    };
    owner
        .map(str::to_owned)
        .map_err(|_| AppError::Internal("Resource owner missing".into()))
}

pub async fn resource_owner(
    db: &Database,
    session: &mut ClientSession,
    kind: ResourceKind,
    id: &str,
) -> AppResult<String> {
    owner_from_document(&resource_document(db, session, kind, id).await?, kind)
}

async fn fence(
    db: &Database,
    session: &mut ClientSession,
    collection: &str,
    id: &str,
) -> AppResult<()> {
    let result = db
        .collection::<Document>(collection)
        .update_one(
            doc! { "_id": id },
            doc! { "$inc": { "ownership_transfer_revision": 1_i64 } },
        )
        .session(session)
        .await?;
    if result.matched_count != 1 {
        return Err(forbidden());
    }
    Ok(())
}

/// Returns whether the caller has platform-wide authority. Agent keys always
/// act through their owner's asset authority, even when that person is an admin.
pub(crate) async fn authorize(
    db: &Database,
    session: &mut ClientSession,
    actor: &str,
    api_key_id: Option<&str>,
    owner: &str,
    for_commit: bool,
    platform_access: OwnershipPlatformAccess,
) -> AppResult<bool> {
    let user = db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": actor, "is_active": true })
        .session(&mut *session)
        .await?
        .ok_or_else(forbidden)?;
    if let Some(key_id) = api_key_id {
        let key = db
            .collection::<ApiKey>(API_KEYS)
            .find_one(doc! { "_id": key_id, "user_id": actor, "is_active": true })
            .session(&mut *session)
            .await?
            .ok_or_else(forbidden)?;
        if key.purpose != ApiKeyPurpose::General
            || key.expires_at.is_some_and(|expiry| expiry <= Utc::now())
            || !key
                .scopes
                .split_whitespace()
                .any(|scope| matches!(scope, "write" | "admin"))
            || !key.allow_all_services
        {
            return Err(AppError::Forbidden("Ownership transfer requires a general Agent Key with write or admin scope and unrestricted service management".into()));
        }
        if for_commit {
            fence(db, session, API_KEYS, key_id).await?;
        }
    } else if user.user_type != UserType::Person {
        return Err(forbidden());
    }
    let platform_admin = platform_access.granted()
        && api_key_id.is_none()
        && super::role_service::resolve_platform_role(db, &user)
            .await?
            .is_admin();
    if !platform_admin && actor != owner {
        let denied = || platform_access.denial_or(forbidden);
        let org = db
            .collection::<User>(USERS)
            .find_one(doc! { "_id": owner, "user_type": "org", "is_active": true })
            .session(&mut *session)
            .await?
            .ok_or_else(denied)?;
        let membership = db.collection::<OrgMembership>(MEMBERSHIPS)
            .find_one(doc! { "org_user_id": &org.id, "member_user_id": actor, "revoked_at": null, "role": "admin" })
            .session(&mut *session).await?.ok_or_else(denied)?;
        let scope = if membership.scope_source == MemberScopeSource::Inherit {
            let role_scope = db
                .collection::<OrgRoleScope>(ROLE_SCOPES)
                .find_one(doc! { "org_user_id": owner, "role": OrgRole::Admin.as_str() })
                .session(&mut *session)
                .await?;
            if let Some(ref row) = role_scope
                && for_commit
            {
                fence(db, session, ROLE_SCOPES, &row.id).await?;
            }
            role_scope.and_then(|row| row.allowed_service_ids)
        } else {
            membership.allowed_service_ids
        };
        // These scopes identify connected UserServices, not catalog definitions
        // or bots. They cannot confer ownership rights over unrelated assets.
        if scope.is_some() {
            return Err(denied());
        }
        if for_commit {
            fence(db, session, MEMBERSHIPS, &membership.id).await?;
            fence(db, session, USERS, owner).await?;
        }
    }
    if for_commit {
        fence(db, session, USERS, actor).await?;
    }
    Ok(platform_admin)
}

#[cfg(test)]
pub async fn require_resource_access(
    db: &Database,
    actor: &str,
    api_key_id: Option<&str>,
    first_party_human: bool,
    kind: ResourceKind,
    id: &str,
) -> AppResult<(String, bool, Document)> {
    require_resource_access_with_platform(
        db,
        actor,
        api_key_id,
        first_party_human,
        kind,
        id,
        OwnershipPlatformAccess::Granted,
    )
    .await
}

pub(crate) async fn require_resource_access_with_platform(
    db: &Database,
    actor: &str,
    api_key_id: Option<&str>,
    first_party_human: bool,
    kind: ResourceKind,
    id: &str,
    platform_access: OwnershipPlatformAccess,
) -> AppResult<(String, bool, Document)> {
    let mut session = db.client().start_session().await?;
    let resource = resource_document(db, &mut session, kind, id).await?;
    let owner = owner_from_document(&resource, kind)?;
    let admin = authorize_resource(
        db,
        &mut session,
        actor,
        api_key_id,
        first_party_human,
        kind,
        id,
        &owner,
        false,
        platform_access,
    )
    .await?;
    Ok((owner, admin, resource))
}

/// Tool reassignment is a platform decision, regardless of current ownership.
/// Human identity is checked at ingress; API-key owners cannot inherit it here.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn authorize_resource(
    db: &Database,
    session: &mut ClientSession,
    actor: &str,
    api_key_id: Option<&str>,
    first_party_human: bool,
    kind: ResourceKind,
    id: &str,
    owner: &str,
    for_commit: bool,
    platform_access: OwnershipPlatformAccess,
) -> AppResult<bool> {
    let resource = resource_document(db, session, kind, id).await?;
    if matches!(
        kind,
        ResourceKind::Connection | ResourceKind::Specialist | ResourceKind::Automation
    ) {
        if !first_party_human
            || api_key_id.is_some()
            || actor != owner
            || resource.get_str("user_id") != Ok(actor)
        {
            return Err(forbidden());
        }
        if kind == ResourceKind::Automation {
            super::ownership_transfer_service::automation::gate(db, actor).await?;
        } else if kind == ResourceKind::Connection {
            super::ownership_transfer_service::connection::require_enabled(db, actor).await?;
        } else {
            super::ownership_transfer_service::specialist::gate(db, actor).await?;
        }
        return authorize(
            db,
            session,
            actor,
            None,
            owner,
            for_commit,
            OwnershipPlatformAccess::Absent,
        )
        .await;
    }
    if kind == ResourceKind::Service && resource.get_str("offering_kind").ok() == Some("tool") {
        require_tool_admin(
            db,
            session,
            actor,
            api_key_id,
            first_party_human,
            for_commit,
            platform_access,
        )
        .await?;
        return Ok(true);
    }
    authorize(
        db,
        session,
        actor,
        api_key_id,
        owner,
        for_commit,
        platform_access,
    )
    .await
}

#[cfg(test)]
pub async fn destination_candidates(
    db: &Database,
    actor: &str,
    owner: &str,
    admin: bool,
    user_type: &str,
    search: &str,
    offset: u64,
) -> AppResult<(Vec<Document>, u64)> {
    destination_candidates_for_kind(
        ResourceKind::Service,
        db,
        actor,
        owner,
        admin,
        user_type,
        search,
        offset,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn destination_candidates_for_kind(
    kind: ResourceKind,
    db: &Database,
    actor: &str,
    owner: &str,
    admin: bool,
    user_type: &str,
    search: &str,
    offset: u64,
) -> AppResult<(Vec<Document>, u64)> {
    if !matches!(user_type, "person" | "org") || search.len() > 200 || offset > 100_000 {
        return Err(AppError::ValidationError(
            "Invalid destination search".into(),
        ));
    }
    let search = search.trim();
    let mut filter = doc! { "user_type": user_type, "is_active": true };
    if matches!(kind, ResourceKind::Connection | ResourceKind::Automation) && user_type == "person"
    {
        if search == owner || uuid::Uuid::parse_str(search).is_err() || offset > 0 {
            return Ok((vec![], 0));
        }
        filter.insert("_id", search);
        let row = db
            .collection::<Document>(USERS)
            .find_one(filter)
            .projection(doc! {"_id":1})
            .await?;
        let total = u64::from(row.is_some());
        return Ok((row.into_iter().collect(), total));
    }
    if !admin {
        let mut known = vec![actor.to_owned()];
        let memberships: Vec<OrgMembership> = db.collection::<OrgMembership>(MEMBERSHIPS)
            .find(doc! { "revoked_at": null, "$or": [ { "member_user_id": actor }, { "org_user_id": owner } ] })
            .await?.try_collect().await?;
        for member in memberships {
            if member.member_user_id == actor {
                known.push(member.org_user_id);
            } else {
                known.push(member.member_user_id);
            }
        }
        if !matches!(
            kind,
            ResourceKind::Connection | ResourceKind::Specialist | ResourceKind::Automation
        ) || user_type == "person"
        {
            known.push(search.into());
        }
        filter.insert("_id", doc! {"$in":known});
    }
    if !search.is_empty() {
        let pattern = regex::escape(search);
        filter = doc! { "$and": [filter, { "$or": [
            { "_id": search },
            { "display_name": { "$regex": &pattern, "$options": "i" } },
            { "email": { "$regex": &pattern, "$options": "i" } },
        ] }] };
    }
    let users = db.collection::<Document>(USERS);
    let total = users.count_documents(filter.clone()).await?;
    let rows = users
        .find(filter)
        .projection(doc! { "_id": 1, "display_name": 1, "email": 1 })
        .sort(doc! { "display_name": 1, "_id": 1 })
        .skip(offset)
        .limit(20)
        .await?
        .try_collect()
        .await?;
    Ok((rows, total))
}

pub(super) async fn require_tool_admin(
    db: &Database,
    session: &mut ClientSession,
    actor: &str,
    api_key_id: Option<&str>,
    first_party_human: bool,
    for_commit: bool,
    platform_access: OwnershipPlatformAccess,
) -> AppResult<()> {
    if matches!(
        platform_access,
        OwnershipPlatformAccess::Denied | OwnershipPlatformAccess::StepUp
    ) {
        return Err(platform_access.denial_or(forbidden));
    }
    if !first_party_human || api_key_id.is_some() {
        return Err(AppError::Forbidden(
            "Tool ownership transfers require a first-party human Admin".into(),
        ));
    }
    let user = db
        .collection::<User>(USERS)
        .find_one(doc! {"_id": actor, "is_active": true, "user_type": "person"})
        .session(&mut *session)
        .await?
        .ok_or_else(forbidden)?;
    let admin = if for_commit {
        super::tools_manager_service::fence_authority(db, session, actor).await?
    } else {
        super::role_service::resolve_platform_role(db, &user)
            .await?
            .is_admin()
    };
    if !admin || !platform_access.granted() {
        return Err(AppError::Forbidden(
            "Only an Admin may transfer Tool ownership".into(),
        ));
    }
    Ok(())
}

/// Receipts for other assets retain previous-owner replay even after deletion.
/// New receipts bind Tool kind durably; existing live Tools are also protected.
pub(crate) async fn authorize_replay(
    db: &Database,
    session: &mut ClientSession,
    receipt: &crate::models::ownership_transfer::OwnershipTransfer,
    accepting_person: Option<&str>,
    first_party_human: bool,
    platform_access: OwnershipPlatformAccess,
) -> AppResult<()> {
    if matches!(receipt.resource_kind.as_str(), "connection" | "automation") {
        if !first_party_human
            || receipt.actor_api_key_id.is_some()
            || receipt.actor_user_id != receipt.previous_owner_user_id
        {
            return Err(forbidden());
        }
        if let Some(person) = accepting_person {
            if receipt.accepted_by.as_deref() != Some(person) {
                return Err(forbidden());
            }
            // for_recipient checks the invitation and current admin membership.
            // A receipt read no longer needs the sender to be available.
            return authorize(
                db,
                session,
                person,
                None,
                person,
                false,
                OwnershipPlatformAccess::Absent,
            )
            .await
            .map(|_| ());
        }
        if receipt.resource_kind == "connection" {
            super::ownership_transfer_service::connection::require_enabled(
                db,
                &receipt.actor_user_id,
            )
            .await?;
        }
        return authorize(
            db,
            session,
            &receipt.actor_user_id,
            None,
            &receipt.previous_owner_user_id,
            false,
            OwnershipPlatformAccess::Absent,
        )
        .await
        .map(|_| ());
    }
    if receipt.resource_kind == "specialist"
        && (!first_party_human
            || receipt.actor_api_key_id.is_some()
            || receipt.actor_user_id != receipt.previous_owner_user_id)
    {
        return Err(forbidden());
    }
    let live_tool = receipt.resource_kind == "service"
        && db
            .collection::<Document>(crate::models::downstream_service::COLLECTION_NAME)
            .find_one(doc! {"_id": &receipt.resource_id, "offering_kind": "tool"})
            .projection(doc! {"_id": 1})
            .session(&mut *session)
            .await?
            .is_some();
    if receipt.tool_transfer || live_tool {
        require_tool_admin(
            db,
            session,
            &receipt.actor_user_id,
            receipt.actor_api_key_id.as_deref(),
            first_party_human,
            true,
            platform_access,
        )
        .await
    } else {
        authorize(
            db,
            session,
            &receipt.actor_user_id,
            receipt.actor_api_key_id.as_deref(),
            &receipt.previous_owner_user_id,
            false,
            platform_access,
        )
        .await
        .map(|_| ())
    }
}
