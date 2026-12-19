//! HTTP handlers for org management.
//!
//! Implements the API table from `docs/ORG_MODEL_IMPLEMENTATION_PLAN.md`:
//! - Create / read / update / delete an org user
//! - List orgs the caller belongs to
//! - Member management (list, change role, revoke)
//! - One-time invite issue / list / cancel / redeem
//!
//! All write operations on a specific org require admin role on that org.
//! Metadata reads accept API keys and require active membership or Direct
//! ownership; role-scope reads require admin or Direct access. Writes and
//! invite reads remain human-only. Org creation requires a person user.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use validator::Validate;

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::org_invite::{InviteRecipient, OrgInvite};
use crate::models::org_membership::{MemberScopeSource, OrgMembership, OrgRole};
use crate::models::user::User;
use crate::mw::auth::AuthUser;
use crate::services::{
    audit_service, feature_flag_service, org_invite_service, org_role_scope_service, org_service,
    org_slug,
};

/// Maximum invite TTL accepted by `POST /orgs/{id}/invites` and the
/// matching CLI command. Mirrors the 30-day bound the web schema enforces
/// (`frontend/src/schemas/orgs.ts::createInviteRequestSchema`). Bound at
/// the API boundary so non-web callers can't slip an out-of-range integer
/// past `chrono::Duration::hours`, which panics on values that overflow
/// the internal representation.
const ORG_INVITE_MAX_TTL_HOURS: i64 = 24 * 30;

// ─────────────────────────────────────────────────────────────────────────────
// Wire types
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, ToSchema, Validate)]
pub struct CreateOrgRequest {
    #[validate(length(min = 1, max = 128, message = "display_name must be 1-128 characters"))]
    pub display_name: String,
    #[validate(email(message = "contact_email must be a valid email"))]
    pub contact_email: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema, Validate)]
pub struct UpdateOrgRequest {
    #[validate(length(min = 1, max = 128, message = "display_name must be 1-128 characters"))]
    pub display_name: Option<String>,
    pub slug: Option<String>,
    pub avatar_url: Option<String>,
    /// Update the org's contact email. Pass an empty string to clear back to
    /// the synthetic placeholder used when no contact email was provided at
    /// creation time. Accepts any RFC-compliant email otherwise.
    #[serde(default)]
    pub contact_email: Option<String>,
    #[serde(default)]
    pub remote_credential_integrity_verification_opt_out: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AddMemberRequest {
    pub user_id: String,
    pub role: OrgRoleWire,
    /// Service scope mode. If omitted, new members inherit from the role
    /// default unless `allowed_service_ids` is provided, in which case the
    /// request is treated as an explicit override for backwards
    /// compatibility with older callers.
    pub scope_source: Option<MemberScopeSourceWire>,
    #[serde(default)]
    pub allowed_service_ids: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateMemberRequest {
    pub role: Option<OrgRoleWire>,
    /// Sending `scope_source` always rewrites `allowed_service_ids`:
    /// - `"inherit"` clears the stored list (role scope applies instead).
    /// - `"override"` with no `allowed_service_ids` field clears the stored
    ///   list and grants full-access override.
    ///
    /// If you want to keep an existing override list, send it explicitly
    /// alongside `"override"`. Clients should always send both fields
    /// together — omit `scope_source` only when you are touching the
    /// scope list under the caller's existing mode.
    pub scope_source: Option<MemberScopeSourceWire>,
    /// Pass `null` to clear the scope (full access). Pass an array to restrict.
    ///
    /// The custom deserializer distinguishes an absent field (leave
    /// existing scope untouched: `None`) from an explicit `null` (clear
    /// the scope: `Some(None)`). Without it, serde's default
    /// `Option<Option<T>>` deserialization collapses both cases to outer
    /// `None`, so `{"allowed_service_ids": null}` is silently ignored
    /// (issue #363).
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub allowed_service_ids: Option<Option<Vec<String>>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateInviteRequest {
    pub role: OrgRoleWire,
    /// Service scope mode applied when the invite is redeemed. If omitted,
    /// the invite inherits from the role default unless `allowed_service_ids`
    /// is provided, in which case it becomes an explicit override.
    pub scope_source: Option<MemberScopeSourceWire>,
    #[serde(default)]
    pub allowed_service_ids: Option<Vec<String>>,
    /// Time-to-live in hours. Defaults to 24.
    #[serde(default)]
    pub ttl_hours: Option<i64>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetPrimaryOrgRequest {
    /// Pass an org_user_id to set, or `null` to clear.
    pub primary_org_id: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrgResponse {
    pub id: String,
    pub slug: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    /// User-visible contact email. `None` when the org was created without an
    /// explicit contact email (the backend stores a synthetic
    /// `org-<uuid>@nyxid.local` placeholder, which is intentionally hidden
    /// from user-facing surfaces).
    pub contact_email: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub remote_credential_integrity_verification_opt_out: bool,
    /// Caller's membership role, or Admin as the read projection of Direct ownership.
    pub your_role: OrgRoleWire,
    pub member_count: u64,
    /// Whether this org is the caller's selected primary organization; false for Direct.
    pub is_primary: bool,
    /// Number of pending, non-expired invites issued for this org.
    pub active_invite_count: u64,
    /// Feature-flag keys enabled for the calling actor in this org, already
    /// resolved server-side (per-user > per-role > per-org > code default).
    /// The frontend gates UI on membership in this list; see
    /// `feature_flag_service` and `frontend/src/lib/feature-flags.ts`.
    pub enabled_features: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrgListResponse {
    pub orgs: Vec<OrgListItem>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrgListItem {
    pub id: String,
    pub slug: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    /// See [`OrgResponse::contact_email`].
    pub contact_email: Option<String>,
    /// Caller's membership role, or Admin as the read projection of Direct ownership.
    pub your_role: OrgRoleWire,
    pub created_at: String,
}

/// Minimal assistant postcondition projection.  The full org response carries
/// user-authored display names, contact addresses, slugs, and avatar URLs, so
/// it is not safe to feed to the recursive evidence reader.
#[derive(Debug, Serialize, ToSchema)]
pub struct OrgAuthorizationEvidenceResponse {
    pub id: String,
    pub your_role: OrgRoleWire,
    pub member_count: u64,
    pub is_primary: bool,
    pub active_invite_count: u64,
    pub remote_credential_integrity_verification_opt_out: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl OrgAuthorizationEvidenceResponse {
    pub fn from_org_response(response: &OrgResponse) -> Self {
        Self {
            id: response.id.clone(),
            your_role: response.your_role,
            member_count: response.member_count,
            is_primary: response.is_primary,
            active_invite_count: response.active_invite_count,
            remote_credential_integrity_verification_opt_out: response
                .remote_credential_integrity_verification_opt_out,
            created_at: response.created_at.clone(),
            updated_at: response.updated_at.clone(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MemberResponse {
    pub membership_id: String,
    pub user_id: String,
    pub display_name: Option<String>,
    pub email: Option<String>,
    pub role: OrgRoleWire,
    pub scope_source: MemberScopeSourceWire,
    pub allowed_service_ids: Option<Vec<String>>,
    pub effective_allowed_service_ids: Option<Vec<String>>,
    pub created_at: String,
    pub revoked_at: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MemberListResponse {
    pub members: Vec<MemberResponse>,
}

/// Minimal assistant projection for one membership. User display data and
/// email are intentionally omitted; the role, scope ids, and revocation
/// timestamp are the only mutation-bearing fields needed by action journeys.
#[derive(Debug, Serialize, ToSchema)]
pub struct MemberAuthorizationEvidenceResponse {
    pub membership_id: String,
    pub user_id: String,
    pub role: OrgRoleWire,
    pub scope_source: MemberScopeSourceWire,
    pub allowed_service_ids: Option<Vec<String>>,
    pub effective_allowed_service_ids: Option<Vec<String>>,
    pub created_at: String,
    pub revoked_at: Option<String>,
}

impl MemberAuthorizationEvidenceResponse {
    fn from_member_response(response: &MemberResponse) -> Self {
        Self {
            membership_id: response.membership_id.clone(),
            user_id: response.user_id.clone(),
            role: response.role,
            scope_source: response.scope_source,
            allowed_service_ids: response.allowed_service_ids.clone(),
            effective_allowed_service_ids: response.effective_allowed_service_ids.clone(),
            created_at: response.created_at.clone(),
            revoked_at: response.revoked_at.clone(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct InviteResponse {
    pub targeted: bool,
    pub id: String,
    pub nonce: String,
    pub role: OrgRoleWire,
    pub scope_source: MemberScopeSourceWire,
    pub allowed_service_ids: Option<Vec<String>>,
    pub created_by: String,
    pub expires_at: String,
    pub redeemed_by: Option<String>,
    /// Email of the user who redeemed the invite. Populated when
    /// `redeemed_by` is set. Lets the admin UI show "Used by foo@bar"
    /// without a per-row user lookup (issue #409).
    pub redeemed_by_email: Option<String>,
    /// Display name of the redeeming user, if set.
    pub redeemed_by_display_name: Option<String>,
    pub redeemed_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct InviteListResponse {
    pub invites: Vec<InviteResponse>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RedeemInviteResponse {
    pub org_id: String,
    pub role: OrgRoleWire,
}

#[derive(Debug, Deserialize, Serialize, ToSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OrgRoleWire {
    Admin,
    Member,
    Viewer,
}

impl From<OrgRole> for OrgRoleWire {
    fn from(role: OrgRole) -> Self {
        match role {
            OrgRole::Admin => Self::Admin,
            OrgRole::Member => Self::Member,
            OrgRole::Viewer => Self::Viewer,
        }
    }
}

impl From<OrgRoleWire> for OrgRole {
    fn from(role: OrgRoleWire) -> Self {
        match role {
            OrgRoleWire::Admin => Self::Admin,
            OrgRoleWire::Member => Self::Member,
            OrgRoleWire::Viewer => Self::Viewer,
        }
    }
}

#[derive(Debug, Deserialize, Serialize, ToSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemberScopeSourceWire {
    Inherit,
    Override,
}

impl From<MemberScopeSource> for MemberScopeSourceWire {
    fn from(source: MemberScopeSource) -> Self {
        match source {
            MemberScopeSource::Inherit => Self::Inherit,
            MemberScopeSource::Override => Self::Override,
        }
    }
}

impl From<MemberScopeSourceWire> for MemberScopeSource {
    fn from(source: MemberScopeSourceWire) -> Self {
        match source {
            MemberScopeSourceWire::Inherit => Self::Inherit,
            MemberScopeSourceWire::Override => Self::Override,
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────────────────────────

/// Look up a user by id. Used for member-list enrichment.
async fn fetch_user(db: &mongodb::Database, user_id: &str) -> AppResult<Option<User>> {
    use crate::models::user::COLLECTION_NAME as USERS;
    use mongodb::bson::doc;
    let row = db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": user_id })
        .await?;
    Ok(row)
}

async fn org_state_for_actor(
    db: &mongodb::Database,
    actor: &str,
    org_id: &str,
) -> AppResult<(bool, u64)> {
    use crate::models::user::COLLECTION_NAME as USERS;
    let user = db
        .collection::<User>(USERS)
        .find_one(mongodb::bson::doc! { "_id": actor })
        .await?;
    let is_primary = user
        .as_ref()
        .and_then(|row| row.primary_org_id.as_deref())
        .is_some_and(|primary| primary == org_id);
    let active_invite_count = org_invite_service::list_invites_for_org(db, org_id)
        .await?
        .into_iter()
        .filter(|invite| !invite.is_redeemed() && !invite.is_expired(Utc::now()))
        .count() as u64;
    Ok((is_primary, active_invite_count))
}

async fn membership_to_response(
    db: &mongodb::Database,
    m: OrgMembership,
    member: Option<&User>,
) -> AppResult<MemberResponse> {
    let effective_allowed_service_ids =
        org_role_scope_service::effective_scope_for_membership(db, &m).await?;
    Ok(MemberResponse {
        membership_id: m.id,
        user_id: m.member_user_id,
        display_name: member.and_then(|u| u.display_name.clone()),
        email: member.map(|u| u.email.clone()),
        role: m.role.into(),
        scope_source: m.scope_source.into(),
        allowed_service_ids: m.allowed_service_ids,
        effective_allowed_service_ids,
        created_at: m.created_at.to_rfc3339(),
        revoked_at: m.revoked_at.map(|d| d.to_rfc3339()),
    })
}

fn invite_to_response(invite: OrgInvite, redeemer: Option<&User>) -> InviteResponse {
    let email_bound = invite
        .targeted
        .as_ref()
        .is_some_and(|t| matches!(t.recipient, InviteRecipient::VerifiedEmail(_)));
    let redeemer = redeemer.filter(|_| !email_bound);
    InviteResponse {
        targeted: invite.targeted.is_some(),
        id: invite.id,
        nonce: invite.nonce,
        role: invite.role.into(),
        scope_source: invite.scope_source.into(),
        allowed_service_ids: invite.allowed_service_ids,
        created_by: invite
            .targeted
            .map_or(invite.created_by, |target| target.issuer_id),
        expires_at: invite.expires_at.to_rfc3339(),
        redeemed_by: invite.redeemed_by.filter(|_| !email_bound),
        redeemed_by_email: redeemer.map(|u| u.email.clone()),
        redeemed_by_display_name: redeemer.and_then(|u| u.display_name.clone()),
        redeemed_at: invite.redeemed_at.map(|d| d.to_rfc3339()),
        created_at: invite.created_at.to_rfc3339(),
    }
}

fn slug_for_response(org: &User) -> String {
    org.slug
        .clone()
        .unwrap_or_else(|| org_slug::slugify(org.display_name.as_deref().unwrap_or("org")))
}

fn resolve_scope_source_for_create(
    explicit: Option<MemberScopeSourceWire>,
    allowed_service_ids: Option<&Vec<String>>,
) -> MemberScopeSource {
    explicit
        .map(Into::into)
        .unwrap_or(if allowed_service_ids.is_some() {
            MemberScopeSource::Override
        } else {
            MemberScopeSource::Inherit
        })
}

fn resolve_scope_source_for_update(
    explicit: Option<MemberScopeSourceWire>,
    allowed_service_ids: Option<&Option<Vec<String>>>,
) -> Option<MemberScopeSource> {
    explicit
        .map(Into::into)
        .or_else(|| allowed_service_ids.map(|_| MemberScopeSource::Override))
}

/// Batch-fetch the users referenced by `redeemed_by` across a list of
/// invites. Uses a single `$in` query so rendering the invites tab stays
/// O(1) round-trip regardless of list size (issue #409).
async fn fetch_invite_redeemers(
    db: &mongodb::Database,
    invites: &[OrgInvite],
) -> AppResult<std::collections::HashMap<String, User>> {
    use crate::models::user::COLLECTION_NAME as USERS;
    use futures::TryStreamExt;
    use mongodb::bson::doc;
    use std::collections::HashMap;

    let ids: Vec<&str> = invites
        .iter()
        .filter_map(|i| i.redeemed_by.as_deref())
        .collect();

    if ids.is_empty() {
        return Ok(HashMap::new());
    }

    let cursor = db
        .collection::<User>(USERS)
        .find(doc! { "_id": { "$in": &ids } })
        .await?;
    let users: Vec<User> = cursor.try_collect().await?;
    Ok(users.into_iter().map(|u| (u.id.clone(), u)).collect())
}

/// Reject if the actor is not admin of this org.
///
/// Verifies the org exists first so a non-existent id returns
/// `OrgNotFound` (404) rather than masking that as a role/membership
/// error. Without that check, a caller poking at arbitrary UUIDs gets
/// `OrgRoleInsufficient` for every id and cannot tell "org does not
/// exist" from "I'm not an admin of this real org".
pub(crate) async fn require_org_admin(
    db: &mongodb::Database,
    actor_user_id: &str,
    org_user_id: &str,
) -> AppResult<()> {
    let _ = org_service::get_org_user(db, org_user_id).await?;
    if !org_service::is_admin(db, actor_user_id, org_user_id).await? {
        return Err(AppError::OrgRoleInsufficient(
            "admin role required for this operation".to_string(),
        ));
    }
    Ok(())
}

/// Reject if the actor is not any kind of active member of this org.
///
/// Verifies the org exists first so a non-existent id returns
/// `OrgNotFound` (404) instead of `OrgMembershipRequired` (403). This
/// lets clients distinguish "org does not exist" from "I'm not a
/// member of this real org" (issue #359).
async fn require_org_member(
    db: &mongodb::Database,
    actor_user_id: &str,
    org_user_id: &str,
) -> AppResult<OrgMembership> {
    let _ = org_service::get_org_user(db, org_user_id).await?;
    let m = org_service::get_active_membership(db, org_user_id, actor_user_id).await?;
    m.ok_or(AppError::OrgMembershipRequired)
}

/// Reject if removing the given member's admin role would leave the org
/// with zero active admins. The check counts admins *other than* the
/// target so a single-admin org cannot dissolve itself by self-demote or
/// self-revocation. Admins who really want to dispose of the org must go
/// through `DELETE /orgs/{id}`, which cascades memberships once live
/// resources are cleared.
async fn ensure_not_last_admin(
    db: &mongodb::Database,
    org_user_id: &str,
    target_member_user_id: &str,
) -> AppResult<()> {
    let admins = org_service::list_admin_user_ids(db, org_user_id).await?;
    let other_admins = admins
        .iter()
        .filter(|id| id.as_str() != target_member_user_id)
        .count();
    if other_admins == 0 {
        return Err(AppError::Conflict(
            "cannot remove or demote the last active admin of this org. Promote another member to admin first, or delete the org via DELETE /orgs/{id}.".to_string(),
        ));
    }
    Ok(())
}

async fn require_delegable_scope(
    db: &mongodb::Database,
    actor_user_id: &str,
    org_user_id: &str,
    requested_effective_scope: &Option<Vec<String>>,
) -> AppResult<()> {
    require_org_admin(db, actor_user_id, org_user_id).await?;
    let actor_membership = org_service::get_active_membership(db, org_user_id, actor_user_id)
        .await?
        .ok_or(AppError::OrgMembershipRequired)?;
    let actor_scope =
        org_role_scope_service::effective_scope_for_membership(db, &actor_membership).await?;
    let Some(actor_ids) = actor_scope else {
        return Ok(());
    };
    let Some(requested_ids) = requested_effective_scope else {
        return Err(AppError::OrgRoleInsufficient(
            "a scoped admin cannot grant unrestricted service authority".to_string(),
        ));
    };
    if requested_ids
        .iter()
        .all(|requested| actor_ids.iter().any(|held| held == requested))
    {
        Ok(())
    } else {
        Err(AppError::OrgRoleInsufficient(
            "cannot grant service authority outside your own scope".to_string(),
        ))
    }
}

async fn effective_assignment_scope(
    db: &mongodb::Database,
    org_user_id: &str,
    role: OrgRole,
    scope_source: MemberScopeSource,
    allowed_service_ids: Option<Vec<String>>,
) -> AppResult<Option<Vec<String>>> {
    let candidate = OrgMembership {
        eligibility_revision: 0,
        id: String::new(),
        org_user_id: org_user_id.to_string(),
        member_user_id: String::new(),
        role,
        scope_source,
        allowed_service_ids,
        created_at: Utc::now(),
        revoked_at: None,
    };
    org_role_scope_service::effective_scope_for_membership(db, &candidate).await
}

// ─────────────────────────────────────────────────────────────────────────────
// Handlers: Org CRUD
// ─────────────────────────────────────────────────────────────────────────────

/// POST /api/v1/orgs
///
/// Create a new org. Caller becomes the first admin member.
///
/// The actor must be a person user. The `/orgs` route is in the
/// human-only router (`api_v1_human_only`) which rejects delegated and
/// service-account tokens, but it still allows API-key auth -- and an
/// API key may be owned by an org. We reject those upfront so we never
/// get to the membership-create step that would otherwise leave a
/// freshly inserted org user with zero admins.
///
/// The org user, creator membership and required audit intent commit together;
/// a membership or intent failure leaves no zero-admin organization.
pub async fn create_org(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<CreateOrgRequest>,
) -> AppResult<(StatusCode, Json<OrgResponse>)> {
    create_org_with_id(State(state), auth_user, Json(body), None).await
}

/// Internal create path used by assistant receipts so the underlying org
/// user is created with the receipt's reserved identity.
pub(crate) async fn create_org_with_id(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<CreateOrgRequest>,
    reserved_id: Option<&str>,
) -> AppResult<(StatusCode, Json<OrgResponse>)> {
    body.validate()
        .map_err(|e| AppError::ValidationError(e.to_string()))?;

    let actor = auth_user.user_id.to_string();

    // Reject org-owned actors (API keys whose owner is an org user).
    let actor_user = state
        .db
        .collection::<User>(crate::models::user::COLLECTION_NAME)
        .find_one(mongodb::bson::doc! { "_id": &actor })
        .await?
        .ok_or_else(|| AppError::Unauthorized("actor user not found".to_string()))?;
    crate::services::auth_service::ensure_person_user(&actor_user)?;

    let id = reserved_id
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let (org, membership) = org_service::profile::create(
        &state.db,
        &id,
        &body.display_name,
        body.contact_email.as_deref(),
        body.avatar_url.as_deref(),
        &audit_service::AuditActor::from_auth_user(&auth_user),
    )
    .await?;

    let contact_email = org_service::contact_email_for_display(&org);
    let slug = slug_for_response(&org);
    let opt_out = org_service::remote_credential_integrity_verification_opt_out(&org);
    // A freshly-created org has no overrides yet, so this is just the code
    // defaults — but resolve it the same way for a single source of truth.
    let enabled_features =
        feature_flag_service::resolve_enabled_features(&state.db, &org.id, &actor, membership.role)
            .await?;
    let (is_primary, active_invite_count) = org_state_for_actor(&state.db, &actor, &org.id).await?;
    Ok((
        StatusCode::CREATED,
        Json(OrgResponse {
            id: org.id,
            slug,
            display_name: org.display_name,
            avatar_url: org.avatar_url,
            contact_email,
            created_at: org.created_at.to_rfc3339(),
            updated_at: org.updated_at.to_rfc3339(),
            remote_credential_integrity_verification_opt_out: opt_out,
            your_role: membership.role.into(),
            member_count: 1,
            is_primary,
            active_invite_count,
            enabled_features,
        }),
    ))
}

/// GET /api/v1/orgs
///
/// API-key readable: list a person's active memberships, or just the owning
/// org for an org-owned key, with Direct access projected as `your_role: admin`.
pub async fn list_orgs(
    State(state): State<AppState>,
    auth_user: AuthUser,
) -> AppResult<Json<OrgListResponse>> {
    let actor = auth_user.user_id.to_string();
    let orgs = if let Some(org) = fetch_user(&state.db, &actor)
        .await?
        .filter(|user| user.user_type.is_org())
    {
        let role = org_service::read_role_for_org(&state.db, &actor, &org).await?;
        vec![(org, role)]
    } else {
        let memberships =
            org_service::list_memberships_for_member(&state.db, &actor, false).await?;
        let mut orgs = Vec::with_capacity(memberships.len());
        for membership in memberships {
            let org = match org_service::get_org_user(&state.db, &membership.org_user_id).await {
                Ok(org) => org,
                // The org may disappear after its membership was listed.
                Err(AppError::OrgNotFound(_)) => continue,
                Err(error) => return Err(error),
            };
            orgs.push((org, membership.role));
        }
        orgs
    };

    let mut items = Vec::with_capacity(orgs.len());
    for (org, role) in orgs {
        let contact_email = org_service::contact_email_for_display(&org);
        let slug = slug_for_response(&org);
        items.push(OrgListItem {
            id: org.id,
            slug,
            display_name: org.display_name,
            avatar_url: org.avatar_url,
            contact_email,
            your_role: role.into(),
            created_at: org.created_at.to_rfc3339(),
        });
    }

    Ok(Json(OrgListResponse { orgs: items }))
}

/// GET /api/v1/orgs/{key}
///
/// API-key readable by members or the owning org. An org-owned key receives
/// its own profile with Direct access projected as Admin, without membership.
pub async fn get_org(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(key): Path<String>,
) -> AppResult<Json<OrgResponse>> {
    let actor = auth_user.user_id.to_string();
    let org = org_service::find_org_by_key(&state.db, &key).await?;
    let role = org_service::read_role_for_org(&state.db, &actor, &org).await?;
    let org_id = org.id.clone();

    let members = org_service::list_members_for_org(&state.db, &org_id, false).await?;
    let contact_email = org_service::contact_email_for_display(&org);
    let slug = slug_for_response(&org);
    let opt_out = org_service::remote_credential_integrity_verification_opt_out(&org);
    let enabled_features =
        feature_flag_service::resolve_enabled_features(&state.db, &org_id, &actor, role).await?;
    let (is_primary, active_invite_count) = org_state_for_actor(&state.db, &actor, &org_id).await?;

    Ok(Json(OrgResponse {
        id: org.id,
        slug,
        display_name: org.display_name,
        avatar_url: org.avatar_url,
        contact_email,
        created_at: org.created_at.to_rfc3339(),
        updated_at: org.updated_at.to_rfc3339(),
        remote_credential_integrity_verification_opt_out: opt_out,
        your_role: role.into(),
        member_count: members.len() as u64,
        is_primary: actor != org_id && is_primary,
        active_invite_count,
        enabled_features,
    }))
}

/// GET /api/v1/orgs/{key}/authorization
///
/// Assistant evidence projection.  Keep the ACL exactly aligned with
/// `get_org`; only the typed, non-free-text fields are emitted.
/// API-key readable; an org-owned key reads its own org as Direct/Admin.
pub async fn get_org_authorization(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(key): Path<String>,
) -> AppResult<Json<OrgAuthorizationEvidenceResponse>> {
    let Json(detail) = get_org(State(state), auth_user, Path(key)).await?;
    Ok(Json(OrgAuthorizationEvidenceResponse::from_org_response(
        &detail,
    )))
}

/// PATCH /api/v1/orgs/{org_id}
pub async fn update_org(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(org_id): Path<String>,
    Json(body): Json<UpdateOrgRequest>,
) -> AppResult<Json<OrgResponse>> {
    body.validate()
        .map_err(|e| AppError::ValidationError(e.to_string()))?;

    let actor = auth_user.user_id.to_string();
    require_org_admin(&state.db, &actor, &org_id).await?;

    // Validate contact_email when non-empty; empty string clears back to the
    // synthetic placeholder (see `org_service::profile::update`). Uses the
    // same `validator::ValidateEmail` path as `CreateOrgRequest` so the
    // accept/reject surface matches the create flow.
    if let Some(ref email) = body.contact_email {
        let trimmed = email.trim();
        if !trimmed.is_empty() && !validator::ValidateEmail::validate_email(&trimmed) {
            return Err(AppError::ValidationError(
                "contact_email must be a valid email".to_string(),
            ));
        }
    }
    if let Some(ref slug) = body.slug {
        crate::handlers::admin_helpers::validate_slug(slug)?;
        if org_slug::is_uuid_shaped(slug) {
            return Err(AppError::ValidationError(
                "Org slug must not be UUID-shaped".to_string(),
            ));
        }
        let reserved = org_slug::reserve_slug(&state.db, slug, Some(&org_id)).await?;
        if reserved != *slug {
            return Err(AppError::OrgSlugTaken(slug.clone()));
        }
    }

    let org = org_service::profile::update(
        &state.db,
        &org_id,
        org_service::profile::Update {
            display_name: body.display_name.as_deref(),
            slug: body.slug.as_deref(),
            avatar_url: body.avatar_url.as_deref(),
            contact_email: body.contact_email.as_deref(),
            remote_credential_integrity_verification_opt_out: body
                .remote_credential_integrity_verification_opt_out,
        },
        &audit_service::AuditActor::from_auth_user(&auth_user),
    )
    .await?;

    let membership = require_org_member(&state.db, &actor, &org_id).await?;
    let members = org_service::list_members_for_org(&state.db, &org_id, false).await?;
    let contact_email = org_service::contact_email_for_display(&org);
    let slug = slug_for_response(&org);
    let opt_out = org_service::remote_credential_integrity_verification_opt_out(&org);
    let enabled_features =
        feature_flag_service::resolve_enabled_features(&state.db, &org_id, &actor, membership.role)
            .await?;
    let (is_primary, active_invite_count) = org_state_for_actor(&state.db, &actor, &org_id).await?;

    Ok(Json(OrgResponse {
        id: org.id,
        slug,
        display_name: org.display_name,
        avatar_url: org.avatar_url,
        contact_email,
        created_at: org.created_at.to_rfc3339(),
        updated_at: org.updated_at.to_rfc3339(),
        remote_credential_integrity_verification_opt_out: opt_out,
        your_role: membership.role.into(),
        member_count: members.len() as u64,
        is_primary,
        active_invite_count,
        enabled_features,
    }))
}

/// DELETE /api/v1/orgs/{org_id}
pub async fn delete_org(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(org_id): Path<String>,
) -> AppResult<impl IntoResponse> {
    let actor = auth_user.user_id.to_string();
    require_org_admin(&state.db, &actor, &org_id).await?;

    org_service::delete_org_user(
        &state.db,
        &org_id,
        &audit_service::AuditActor::from_auth_user(&auth_user),
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

// ─────────────────────────────────────────────────────────────────────────────
// Handlers: Members
// ─────────────────────────────────────────────────────────────────────────────

/// GET /api/v1/orgs/{org_id}/members
///
/// API-key readable by active members; an org-owned key reads its own roster
/// through Direct access without requiring a membership for the org itself.
pub async fn list_members(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(org_id): Path<String>,
) -> AppResult<Json<MemberListResponse>> {
    let actor = auth_user.user_id.to_string();
    let _ = org_service::get_org_for_read(&state.db, &actor, &org_id).await?;

    let memberships = org_service::list_members_for_org(&state.db, &org_id, false).await?;

    let mut members = Vec::with_capacity(memberships.len());
    for m in memberships {
        let user = fetch_user(&state.db, &m.member_user_id).await?;
        members.push(membership_to_response(&state.db, m, user.as_ref()).await?);
    }

    Ok(Json(MemberListResponse { members }))
}

/// GET /api/v1/orgs/{org_id}/members/{member_id}/authorization
///
/// API-key readable by active members; an org-owned key has Direct access to
/// member authorization metadata within its own org.
pub async fn get_member_authorization(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path((org_id, member_id)): Path<(String, String)>,
) -> AppResult<Json<MemberAuthorizationEvidenceResponse>> {
    let actor = auth_user.user_id.to_string();
    let _ = org_service::get_org_for_read(&state.db, &actor, &org_id).await?;
    let membership = state
        .db
        .collection::<OrgMembership>(crate::models::org_membership::COLLECTION_NAME)
        .find_one(mongodb::bson::doc! {
            "org_user_id": &org_id,
            "member_user_id": &member_id,
        })
        .await?
        .ok_or_else(|| AppError::NotFound("membership not found".to_string()))?;
    let user = fetch_user(&state.db, &member_id).await?;
    let detail = membership_to_response(&state.db, membership, user.as_ref()).await?;
    Ok(Json(
        MemberAuthorizationEvidenceResponse::from_member_response(&detail),
    ))
}

/// POST /api/v1/orgs/{org_id}/members
///
/// Issue a targeted invitation for an existing person.
pub async fn add_member(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(org_id): Path<String>,
    Json(body): Json<AddMemberRequest>,
) -> AppResult<(StatusCode, Json<InviteResponse>)> {
    let target = uuid::Uuid::parse_str(&body.user_id)
        .map_err(|_| AppError::ValidationError("user_id must be a UUID".into()))?;
    issue_target(
        &state,
        &auth_user,
        &org_id,
        InviteRecipient::UserId(target.to_string()),
        body.role,
        body.scope_source,
        body.allowed_service_ids,
    )
    .await
}

#[derive(Deserialize, Validate)]
pub struct EmailInviteRequest {
    #[validate(email, length(max = 254))]
    pub email: String,
    pub role: OrgRoleWire,
    pub scope_source: Option<MemberScopeSourceWire>,
    pub allowed_service_ids: Option<Vec<String>>,
}

pub async fn invite_by_email(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(org_id): Path<String>,
    Json(body): Json<EmailInviteRequest>,
) -> AppResult<(StatusCode, Json<InviteResponse>)> {
    body.validate()
        .map_err(|_| AppError::ValidationError("Enter a valid email address".into()))?;
    issue_target(
        &state,
        &auth_user,
        &org_id,
        InviteRecipient::VerifiedEmail(body.email.trim().to_lowercase()),
        body.role,
        body.scope_source,
        body.allowed_service_ids,
    )
    .await
}

async fn issue_target(
    state: &AppState,
    auth: &AuthUser,
    org: &str,
    recipient: InviteRecipient,
    role: OrgRoleWire,
    source: Option<MemberScopeSourceWire>,
    allowed: Option<Vec<String>>,
) -> AppResult<(StatusCode, Json<InviteResponse>)> {
    let scope = resolve_scope_source_for_create(source, allowed.as_ref());
    let requested =
        effective_assignment_scope(&state.db, org, role.into(), scope, allowed.clone()).await?;
    require_delegable_scope(&state.db, &auth.user_id.to_string(), org, &requested).await?;
    let invite = org_invite_service::issue(
        &state.db,
        org,
        role.into(),
        scope,
        allowed,
        None,
        &audit_service::AuditActor::from_auth_user(auth),
        Some(recipient),
    )
    .await?;
    Ok((StatusCode::ACCEPTED, Json(invite_to_response(invite, None))))
}

#[derive(Serialize)]
pub struct PendingInvitation {
    id: String,
    org_id: String,
    org_name: String,
    role: OrgRoleWire,
    expires_at: String,
}

pub async fn pending_invitations(
    State(state): State<AppState>,
    auth: AuthUser,
) -> AppResult<Json<Vec<PendingInvitation>>> {
    crate::mw::auth::require_first_party_human(&auth)?;
    let invites = org_invite_service::pending_for(&state.db, &auth.user_id.to_string()).await?;
    let ids: Vec<&str> = invites.iter().map(|i| i.org_user_id.as_str()).collect();
    use futures::TryStreamExt;
    let names: std::collections::HashMap<String, String> = state
        .db
        .collection::<User>(crate::models::user::COLLECTION_NAME)
        .find(mongodb::bson::doc! {"_id": {"$in": ids}, "user_type": "org"})
        .await?
        .map_ok(|u| (u.id, u.display_name.unwrap_or_default()))
        .try_collect()
        .await?;
    Ok(Json(
        invites
            .into_iter()
            .filter_map(|i| {
                Some(PendingInvitation {
                    org_name: names.get(&i.org_user_id)?.clone(),
                    id: i.id,
                    org_id: i.org_user_id,
                    role: i.role.into(),
                    expires_at: i.expires_at.to_rfc3339(),
                })
            })
            .collect(),
    ))
}

pub async fn accept_invitation(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<RedeemInviteResponse>> {
    crate::mw::auth::require_first_party_human(&auth)?;
    let membership = org_invite_service::accept_target(
        &state.db,
        &id,
        &audit_service::AuditActor::from_auth_user(&auth),
    )
    .await?;
    Ok(Json(RedeemInviteResponse {
        org_id: membership.org_user_id,
        role: membership.role.into(),
    }))
}

pub async fn decline_invitation(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<StatusCode> {
    crate::mw::auth::require_first_party_human(&auth)?;
    org_invite_service::decline_target(
        &state.db,
        &id,
        &audit_service::AuditActor::from_auth_user(&auth),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn leave_org(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(org_id): Path<String>,
) -> AppResult<StatusCode> {
    crate::mw::auth::require_first_party_human(&auth)?;
    org_service::revoke_membership_as(
        &state.db,
        &org_id,
        &auth.user_id.to_string(),
        &audit_service::AuditActor::from_auth_user(&auth),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// PATCH /api/v1/orgs/{org_id}/members/{member_id}
pub(crate) async fn authorize_member_update(
    state: &AppState,
    actor: &str,
    org_id: &str,
    member_id: &str,
    body: &UpdateMemberRequest,
) -> AppResult<OrgMembership> {
    require_org_admin(&state.db, actor, org_id).await?;

    let current = org_service::get_active_membership(&state.db, org_id, member_id)
        .await?
        .ok_or_else(|| AppError::NotFound("active membership not found".to_string()))?;

    if let Some(new_role_wire) = body.role.as_ref() {
        let new_role: OrgRole = (*new_role_wire).into();
        if current.role == OrgRole::Admin && new_role != OrgRole::Admin {
            ensure_not_last_admin(&state.db, org_id, member_id).await?;
        }
    }

    let mut candidate = current.clone();
    if let Some(role) = body.role {
        candidate.role = role.into();
    }
    match resolve_scope_source_for_update(body.scope_source, body.allowed_service_ids.as_ref()) {
        Some(MemberScopeSource::Inherit) => {
            candidate.scope_source = MemberScopeSource::Inherit;
            candidate.allowed_service_ids = None;
        }
        Some(MemberScopeSource::Override) => {
            candidate.scope_source = MemberScopeSource::Override;
            candidate.allowed_service_ids = body.allowed_service_ids.clone().flatten();
        }
        None => {}
    }
    let requested_scope =
        org_role_scope_service::effective_scope_for_membership(&state.db, &candidate).await?;
    require_delegable_scope(&state.db, actor, org_id, &requested_scope).await?;

    Ok(current)
}

pub async fn update_member(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path((org_id, member_id)): Path<(String, String)>,
    Json(body): Json<UpdateMemberRequest>,
) -> AppResult<Json<MemberResponse>> {
    let actor = auth_user.user_id.to_string();
    let current = authorize_member_update(&state, &actor, &org_id, &member_id, &body).await?;

    let scope_source =
        resolve_scope_source_for_update(body.scope_source, body.allowed_service_ids.as_ref());
    let updated = org_service::update_membership_as(
        &state.db,
        &current.id,
        body.role.map(Into::into),
        scope_source,
        body.allowed_service_ids,
        &audit_service::AuditActor::from_auth_user(&auth_user),
    )
    .await?;

    let user = fetch_user(&state.db, &member_id).await?;

    Ok(Json(
        membership_to_response(&state.db, updated, user.as_ref()).await?,
    ))
}

/// DELETE /api/v1/orgs/{org_id}/members/{member_id}
pub async fn remove_member(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path((org_id, member_id)): Path<(String, String)>,
) -> AppResult<impl IntoResponse> {
    let actor = auth_user.user_id.to_string();
    require_org_admin(&state.db, &actor, &org_id).await?;

    // Last-admin guard: revoking the last active admin would leave the
    // org unrecoverable -- DELETE /orgs/{id} also requires an admin, so
    // any owned resources (services, keys, policies) get stranded.
    // Admins who want to dissolve an org must `DELETE /orgs/{id}` first,
    // which cascades memberships once the live blockers are clear.
    let target = org_service::get_active_membership(&state.db, &org_id, &member_id)
        .await?
        .ok_or_else(|| AppError::NotFound("active membership not found".to_string()))?;
    if target.role == OrgRole::Admin {
        ensure_not_last_admin(&state.db, &org_id, &member_id).await?;
    }

    org_service::revoke_membership_as(
        &state.db,
        &org_id,
        &member_id,
        &audit_service::AuditActor::from_auth_user(&auth_user),
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

// ─────────────────────────────────────────────────────────────────────────────
// Handlers: Invites
// ─────────────────────────────────────────────────────────────────────────────

/// POST /api/v1/orgs/{org_id}/invites
pub async fn create_invite(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(org_id): Path<String>,
    Json(body): Json<CreateInviteRequest>,
) -> AppResult<(StatusCode, Json<InviteResponse>)> {
    let actor = auth_user.user_id.to_string();
    // Bound `ttl_hours` server-side. The web schema caps it at 30 days but
    // raw API / CLI callers reach this without that gate, and
    // `chrono::Duration::hours` panics on i64 values that don't fit, so a
    // hostile or accidental large integer would crash the process. Reject
    // anything outside (0, 720] hours with a structured error.
    let ttl = match body.ttl_hours {
        None => None,
        Some(h) if (1..=ORG_INVITE_MAX_TTL_HOURS).contains(&h) => Some(chrono::Duration::hours(h)),
        Some(_) => {
            return Err(AppError::ValidationError(format!(
                "ttl_hours must be between 1 and {ORG_INVITE_MAX_TTL_HOURS} (30 days)"
            )));
        }
    };

    let scope_source =
        resolve_scope_source_for_create(body.scope_source, body.allowed_service_ids.as_ref());
    let requested_scope = effective_assignment_scope(
        &state.db,
        &org_id,
        body.role.into(),
        scope_source,
        body.allowed_service_ids.clone(),
    )
    .await?;
    require_delegable_scope(&state.db, &actor, &org_id, &requested_scope).await?;
    let invite = org_invite_service::create_invite_as(
        &state.db,
        &org_id,
        body.role.into(),
        scope_source,
        body.allowed_service_ids,
        ttl,
        &audit_service::AuditActor::from_auth_user(&auth_user),
    )
    .await?;

    // A freshly created invite has no redeemer yet, so pass `None`.
    Ok((StatusCode::CREATED, Json(invite_to_response(invite, None))))
}

/// GET /api/v1/orgs/{org_id}/invites
pub async fn list_invites(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(org_id): Path<String>,
) -> AppResult<Json<InviteListResponse>> {
    let actor = auth_user.user_id.to_string();
    require_org_admin(&state.db, &actor, &org_id).await?;

    let invites = org_invite_service::list_invites_for_org(&state.db, &org_id).await?;
    let redeemers = fetch_invite_redeemers(&state.db, &invites).await?;

    let out = invites
        .into_iter()
        .map(|i| {
            let redeemer = i.redeemed_by.as_deref().and_then(|id| redeemers.get(id));
            invite_to_response(i, redeemer)
        })
        .collect();

    Ok(Json(InviteListResponse { invites: out }))
}

/// DELETE /api/v1/orgs/{org_id}/invites/{invite_id}
pub async fn cancel_invite(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path((org_id, invite_id)): Path<(String, String)>,
) -> AppResult<impl IntoResponse> {
    let actor = auth_user.user_id.to_string();
    require_org_admin(&state.db, &actor, &org_id).await?;

    org_invite_service::cancel_invite_as(
        &state.db,
        &org_id,
        &invite_id,
        &audit_service::AuditActor::from_auth_user(&auth_user),
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/v1/orgs/join/{nonce}
pub async fn redeem_invite(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(nonce): Path<String>,
) -> AppResult<Json<RedeemInviteResponse>> {
    let actor = auth_user.user_id.to_string();
    let membership = org_invite_service::redeem_invite_as(
        &state.db,
        &nonce,
        &actor,
        &audit_service::AuditActor::from_auth_user(&auth_user),
    )
    .await?;

    Ok(Json(RedeemInviteResponse {
        org_id: membership.org_user_id,
        role: membership.role.into(),
    }))
}

// ─────────────────────────────────────────────────────────────────────────────
// Handler: primary_org_id
// ─────────────────────────────────────────────────────────────────────────────

/// PATCH /api/v1/users/me/primary-org
///
/// Set or clear the caller's `primary_org_id`. Used as a tiebreaker when
/// the user belongs to multiple orgs that share a service.
pub async fn set_primary_org(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<SetPrimaryOrgRequest>,
) -> AppResult<Json<serde_json::Value>> {
    use crate::models::user::COLLECTION_NAME as USERS;
    use mongodb::bson::{self, doc};

    let actor = auth_user.user_id.to_string();

    // If setting (not clearing), confirm the actor is a member of the target org.
    if let Some(target) = body.primary_org_id.as_deref()
        && !org_service::is_member(&state.db, &actor, target).await?
    {
        return Err(AppError::OrgMembershipRequired);
    }

    let value = match body.primary_org_id.as_deref() {
        Some(id) => bson::Bson::String(id.to_string()),
        None => bson::Bson::Null,
    };

    state
        .db
        .collection::<User>(USERS)
        .update_one(
            doc! { "_id": &actor },
            doc! { "$set": {
                "primary_org_id": value,
                "updated_at": bson::DateTime::from_chrono(chrono::Utc::now()),
            }},
        )
        .await?;

    Ok(Json(
        serde_json::json!({ "primary_org_id": body.primary_org_id }),
    ))
}

#[derive(Serialize)]
pub struct RemovalImpact {
    #[serde(skip_serializing_if = "Option::is_none")]
    personal: Option<Vec<org_service::removal_impact::PersonalItem>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    personal_truncated: Option<bool>,
    bots: Vec<String>,
    connections: Vec<String>,
}

pub async fn removal_impact(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((org, member)): Path<(String, String)>,
) -> AppResult<Json<RemovalImpact>> {
    crate::mw::auth::require_first_party_human(&auth)?;
    let actor = auth.user_id.to_string();
    if actor != member {
        require_org_admin(&state.db, &actor, &org).await?;
    } else {
        require_org_member(&state.db, &actor, &org).await?;
    }
    let impact = org_service::removal_impact::preview(&state.db, &org, &member).await?;
    let personal = if actor == member
        && auth.session_id.is_some()
        && crate::services::ownership_transfer_service::handover::gate(&state.db, &actor)
            .await
            .is_ok()
    {
        Some(org_service::removal_impact::personal(&state.db, &org, &actor).await?)
    } else {
        None
    };
    Ok(Json(RemovalImpact {
        personal_truncated: personal.as_ref().map(|p| p.truncated),
        personal: personal.map(|p| p.items),
        bots: impact.bots,
        connections: impact.connections,
    }))
}

#[cfg(test)]
mod tests {
    use super::{
        AddMemberRequest, CreateOrgRequest, MemberScopeSourceWire, OrgRoleWire,
        UpdateMemberRequest, UpdateOrgRequest, add_member, create_org, get_org, list_orgs,
        update_member, update_org,
    };
    use crate::db::{ensure_indexes, migrate_backfill_org_slugs};
    use crate::errors::AppError;
    use crate::models::org_membership::{
        COLLECTION_NAME as ORG_MEMBERSHIPS, OrgMembership, OrgRole,
    };
    use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
    use crate::test_utils::{
        connect_test_database, test_app_state, test_auth_user, test_membership, test_user,
    };
    use axum::Json;
    use axum::extract::{Path, State};
    use bson::doc;
    use futures::TryStreamExt;
    use uuid::Uuid;
    use validator::Validate;

    // Regression tests for ChronoAIProject/NyxID#363: `allowed_service_ids:
    // null` in PATCH /orgs/{id}/members/{id} must clear the scope. With
    // serde's default `Option<Option<T>>` deserialization, `null` and
    // "field absent" both collapsed to outer `None`, so the service layer
    // skipped the update entirely. The nullable_field helper disambiguates.

    #[tokio::test]
    async fn removal_impact_limits_admin_and_self_to_live_org_names() {
        let db = connect_test_database("org_removal_impact").await.unwrap();
        let [org, admin, member, peer] = std::array::from_fn(|_| Uuid::new_v4().to_string());
        db.collection::<User>(USERS)
            .insert_many([
                test_user(&org, UserType::Org),
                test_user(&admin, UserType::Person),
                test_user(&member, UserType::Person),
                test_user(&peer, UserType::Person),
            ])
            .await
            .unwrap();
        db.collection::<OrgMembership>(ORG_MEMBERSHIPS)
            .insert_many([
                test_membership(&org, &admin, OrgRole::Admin, None),
                test_membership(&org, &member, OrgRole::Admin, None),
                test_membership(&org, &peer, OrgRole::Member, None),
            ])
            .await
            .unwrap();
        db.collection("assistant_agents")
            .insert_one(
                doc! {"_id":"personal","user_id":&member,"name":"private","kind":"specialist",
                "grants":{"service_ids":["org-key","foreign","disabled"]}},
            )
            .await
            .unwrap();
        db.collection("user_services")
            .insert_many([
                doc! {"_id":"org-key","user_id":&org,"slug":"calendar","is_active":true},
                doc! {"_id":"foreign","user_id":&peer,"slug":"private","is_active":true},
                doc! {"_id":"disabled","user_id":&org,"slug":"disabled","is_active":false},
                doc! {"_id":"unused","user_id":&org,"slug":"unused","is_active":true},
                doc! {"_id":"hook","user_id":&org,"slug":"webhook","is_active":true},
            ])
            .await
            .unwrap();
        db.collection("triggers").insert_many([
            doc!{"user_id":&member,"status":"active","user_service_id":"hook","label":"private"},
            doc!{"user_id":&member,"status":"active","user_service_id":"org-key"},
        ]).await.unwrap();
        db.collection("channel_bots")
            .insert_many([
                doc! {"_id":"bot","user_id":&org,"is_active":true,"label":"Support"},
                doc! {"_id":"other","user_id":&peer,"is_active":true,"label":"private"},
            ])
            .await
            .unwrap();
        for id in ["bot", "other"] {
            db.collection("nyxbot_channels")
                .insert_one(doc! {"_id":id,"user_id":&member,"channel_bot_id":id,
                "bot_owner_id":&org,"bot_label":"private","agent_id":"personal","status":"active"})
                .await
                .unwrap();
        }
        let state = test_app_state(db.clone());
        let path = || Path((org.clone(), member.clone()));
        use crate::services::feature_flag_service as flags;
        crate::services::security_readiness_service::ready_test_replica(&db).await;
        db.collection(crate::models::nyxbot_channel::THREADS_COLLECTION_NAME)
            .insert_one(doc! {"_id":"thread","channel_id":"bot","user_id":&member})
            .await
            .unwrap();
        db.collection("triggers")
            .insert_one(doc! {"_id":"report","user_id":&member,"label":"Daily",
            "delivery":{"type":"assistant","deliver_to":{"type":"chat","chat_id":"thread"}}})
            .await
            .unwrap();
        flags::set_platform_override(
            &db,
            flags::COMBINED_OFFER,
            &flags::FlagTarget::Global,
            true,
            &member,
        )
        .await
        .unwrap();
        let mut authenticated = test_auth_user(&member);
        authenticated.session_id = Some(Uuid::new_v4());
        let Json(own) = super::removal_impact(State(state.clone()), authenticated, path())
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(own).unwrap()["personal"],
            serde_json::json!([{"kind":"specialist","id":"personal","name":"private"},{"kind":"automation","id":"report","name":"Daily"}])
        );
        db.collection("assistant_groups").insert_many((0..=super::org_service::removal_impact::LIMIT)
            .map(|n|doc!{"user_id":&org,"_id":format!("group-{n}"),"member_agent_ids":["personal"]})).await.unwrap();
        let mut self_view = test_auth_user(&member);
        self_view.session_id = Some(Uuid::new_v4());
        let Json(capped) = super::removal_impact(State(state.clone()), self_view, path())
            .await
            .unwrap();
        assert_eq!(capped.personal_truncated, Some(true));
        let mut administrator = test_auth_user(&admin);
        administrator.session_id = Some(Uuid::new_v4());
        let Json(other) = super::removal_impact(State(state.clone()), administrator, path())
            .await
            .unwrap();
        assert!(
            serde_json::to_value(other)
                .unwrap()
                .get("personal")
                .is_none()
        );
        flags::set_platform_override(
            &db,
            flags::COMBINED_OFFER,
            &flags::FlagTarget::Global,
            false,
            &member,
        )
        .await
        .unwrap();
        for actor in [&admin, &member] {
            let Json(data) =
                super::removal_impact(State(state.clone()), test_auth_user(actor), path())
                    .await
                    .unwrap();
            assert_eq!(
                serde_json::to_value(data).unwrap(),
                serde_json::json!({"bots":["Support"],"connections":["calendar","webhook"]})
            );
        }
        assert!(
            super::removal_impact(State(state.clone()), test_auth_user(&peer), path())
                .await
                .is_err()
        );
        let mut key = test_auth_user(&member);
        key.auth_method = crate::mw::auth::AuthMethod::ApiKey;
        assert!(
            super::removal_impact(State(state.clone()), key, path())
                .await
                .is_err()
        );
        db.collection::<bson::Document>(ORG_MEMBERSHIPS)
            .update_one(
                doc! {"member_user_id":&member},
                doc! {"$set":{"revoked_at":bson::DateTime::now()}},
            )
            .await
            .unwrap();
        assert!(
            super::removal_impact(State(state), test_auth_user(&admin), path())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn self_leave_uses_the_revocation_fence_and_requires_a_human() {
        let db = connect_test_database("org_consent_leave").await.unwrap();
        let org = Uuid::new_v4().to_string();
        let admin = Uuid::new_v4().to_string();
        let member = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_many([
                test_user(&org, UserType::Org),
                test_user(&admin, UserType::Person),
                test_user(&member, UserType::Person),
            ])
            .await
            .unwrap();
        db.collection::<OrgMembership>(ORG_MEMBERSHIPS)
            .insert_many([
                test_membership(&org, &admin, OrgRole::Admin, None),
                test_membership(&org, &member, OrgRole::Member, None),
            ])
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let mut key = test_auth_user(&member);
        key.auth_method = crate::mw::auth::AuthMethod::ApiKey;
        assert!(
            super::leave_org(State(state.clone()), key, Path(org.clone()))
                .await
                .is_err()
        );
        assert!(
            matches!(super::leave_org(State(state.clone()), test_auth_user(&admin), Path(org.clone())).await,
            Err(AppError::Conflict(message)) if message.contains("last active admin"))
        );
        assert_eq!(
            super::leave_org(State(state), test_auth_user(&member), Path(org.clone()))
                .await
                .unwrap(),
            axum::http::StatusCode::NO_CONTENT
        );
        let row = db
            .collection::<OrgMembership>(ORG_MEMBERSHIPS)
            .find_one(doc! {"org_user_id":org, "member_user_id":member})
            .await
            .unwrap()
            .unwrap();
        assert!(row.revoked_at.is_some());
        assert_eq!(row.eligibility_revision, 1);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn scoped_admin_cannot_widen_authority_and_member_cannot_self_escalate() {
        let Some(db) = connect_test_database("org_assistant_authority_boundary").await else {
            eprintln!("Skipping MongoDB-backed test; no test database available");
            return;
        };
        let org_id = Uuid::new_v4().to_string();
        let admin_id = Uuid::new_v4().to_string();
        let member_id = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_many([
                test_user(&org_id, UserType::Org),
                test_user(&admin_id, UserType::Person),
                test_user(&member_id, UserType::Person),
            ])
            .await
            .expect("insert authority users");
        db.collection::<OrgMembership>(ORG_MEMBERSHIPS)
            .insert_many([
                test_membership(
                    &org_id,
                    &admin_id,
                    OrgRole::Admin,
                    Some(vec!["svc-a".to_string()]),
                ),
                test_membership(
                    &org_id,
                    &member_id,
                    OrgRole::Member,
                    Some(vec!["svc-a".to_string()]),
                ),
            ])
            .await
            .expect("insert authority memberships");

        let state = test_app_state(db);
        let widened = add_member(
            State(state.clone()),
            test_auth_user(&admin_id),
            Path(org_id.clone()),
            Json(AddMemberRequest {
                user_id: Uuid::new_v4().to_string(),
                role: OrgRoleWire::Admin,
                scope_source: Some(MemberScopeSourceWire::Override),
                allowed_service_ids: None,
            }),
        )
        .await;
        assert!(matches!(widened, Err(AppError::OrgRoleInsufficient(_))));

        let self_escalation = update_member(
            State(state),
            test_auth_user(&member_id),
            Path((org_id, member_id)),
            Json(UpdateMemberRequest {
                role: Some(OrgRoleWire::Admin),
                scope_source: None,
                allowed_service_ids: None,
            }),
        )
        .await;
        assert!(matches!(
            self_escalation,
            Err(AppError::OrgRoleInsufficient(_))
        ));
    }

    #[test]
    fn allowed_service_ids_absent_leaves_scope_untouched() {
        let req: UpdateMemberRequest = serde_json::from_str(r#"{"role": "member"}"#).unwrap();
        assert!(req.allowed_service_ids.is_none());
    }

    #[test]
    fn allowed_service_ids_null_clears_scope() {
        let req: UpdateMemberRequest =
            serde_json::from_str(r#"{"role": "member", "allowed_service_ids": null}"#).unwrap();
        assert_eq!(req.allowed_service_ids, Some(None));
    }

    #[test]
    fn allowed_service_ids_array_restricts_scope() {
        let req: UpdateMemberRequest = serde_json::from_str(
            r#"{"role": "member", "allowed_service_ids": ["svc-a", "svc-b"]}"#,
        )
        .unwrap();
        assert_eq!(
            req.allowed_service_ids,
            Some(Some(vec!["svc-a".to_string(), "svc-b".to_string()]))
        );
    }

    #[test]
    fn allowed_service_ids_empty_array_is_zero_scope() {
        // Empty array is a legitimate state meaning "locked out of every
        // service"; distinct from null (clear) and absent (no change).
        let req: UpdateMemberRequest =
            serde_json::from_str(r#"{"role": "member", "allowed_service_ids": []}"#).unwrap();
        assert_eq!(req.allowed_service_ids, Some(Some(vec![])));
    }

    #[test]
    fn org_role_wire_roundtrip() {
        assert_eq!(OrgRoleWire::from(OrgRole::Admin), OrgRoleWire::Admin);
        assert_eq!(OrgRoleWire::from(OrgRole::Member), OrgRoleWire::Member);
        assert_eq!(OrgRoleWire::from(OrgRole::Viewer), OrgRoleWire::Viewer);
        assert_eq!(OrgRole::from(OrgRoleWire::Admin), OrgRole::Admin);
        assert_eq!(OrgRole::from(OrgRoleWire::Member), OrgRole::Member);
        assert_eq!(OrgRole::from(OrgRoleWire::Viewer), OrgRole::Viewer);
    }

    #[test]
    fn member_scope_source_wire_roundtrip() {
        use crate::models::org_membership::MemberScopeSource;
        assert_eq!(
            MemberScopeSourceWire::from(MemberScopeSource::Inherit),
            MemberScopeSourceWire::Inherit
        );
        assert_eq!(
            MemberScopeSourceWire::from(MemberScopeSource::Override),
            MemberScopeSourceWire::Override
        );
        assert_eq!(
            MemberScopeSource::from(MemberScopeSourceWire::Inherit),
            MemberScopeSource::Inherit
        );
        assert_eq!(
            MemberScopeSource::from(MemberScopeSourceWire::Override),
            MemberScopeSource::Override
        );
    }

    #[test]
    fn resolve_scope_source_for_create_inherits_by_default() {
        use crate::models::org_membership::MemberScopeSource;
        assert_eq!(
            super::resolve_scope_source_for_create(None, None),
            MemberScopeSource::Inherit
        );
    }

    #[test]
    fn resolve_scope_source_for_create_overrides_when_service_ids_present() {
        use crate::models::org_membership::MemberScopeSource;
        let ids = vec!["svc-1".to_string()];
        assert_eq!(
            super::resolve_scope_source_for_create(None, Some(&ids)),
            MemberScopeSource::Override
        );
    }

    #[test]
    fn resolve_scope_source_for_create_explicit_wins() {
        use crate::models::org_membership::MemberScopeSource;
        let ids = vec!["svc-1".to_string()];
        assert_eq!(
            super::resolve_scope_source_for_create(
                Some(MemberScopeSourceWire::Inherit),
                Some(&ids)
            ),
            MemberScopeSource::Inherit
        );
    }

    #[test]
    fn resolve_scope_source_for_update_returns_none_when_nothing_set() {
        assert!(super::resolve_scope_source_for_update(None, None).is_none());
    }

    #[test]
    fn resolve_scope_source_for_update_uses_explicit() {
        use crate::models::org_membership::MemberScopeSource;
        assert_eq!(
            super::resolve_scope_source_for_update(Some(MemberScopeSourceWire::Override), None),
            Some(MemberScopeSource::Override)
        );
    }

    #[test]
    fn create_org_request_validation() {
        let req = CreateOrgRequest {
            display_name: String::new(),
            contact_email: None,
            avatar_url: None,
        };
        assert!(req.validate().is_err());
        let req2 = CreateOrgRequest {
            display_name: "x".repeat(129),
            contact_email: None,
            avatar_url: None,
        };
        assert!(req2.validate().is_err());
        let req3 = CreateOrgRequest {
            display_name: "Valid".to_string(),
            contact_email: Some("bad".to_string()),
            avatar_url: None,
        };
        assert!(req3.validate().is_err());
    }

    #[tokio::test]
    async fn create_fetch_by_slug_and_list_includes_slug() {
        let Some(db) = connect_test_database("org_slug_handler").await else {
            eprintln!("Skipping MongoDB-backed test; no test database available");
            return;
        };

        let actor_id = Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(USERS)
            .insert_one(test_user(&actor_id, UserType::Person))
            .await
            .expect("insert actor");

        let state = test_app_state(db);
        let auth = test_auth_user(&actor_id);

        let (status, Json(created)) = create_org(
            State(state.clone()),
            auth.clone(),
            Json(CreateOrgRequest {
                display_name: "Chrono AI".to_string(),
                contact_email: None,
                avatar_url: None,
            }),
        )
        .await
        .expect("create org");
        assert_eq!(status, axum::http::StatusCode::CREATED);
        assert_eq!(created.slug, "chrono-ai");

        let Json(fetched) = get_org(
            State(state.clone()),
            auth.clone(),
            Path(created.slug.clone()),
        )
        .await
        .expect("fetch org by slug");
        assert_eq!(fetched.id, created.id);
        assert_eq!(fetched.slug, created.slug);

        let Json(list) = list_orgs(State(state), auth).await.expect("list orgs");
        assert!(
            list.orgs
                .iter()
                .any(|org| org.id == created.id && org.slug == "chrono-ai")
        );
    }

    #[tokio::test]
    async fn backfill_index_and_duplicate_patch_conflict() {
        let Some(db) = connect_test_database("org_slug_migration").await else {
            eprintln!("Skipping MongoDB-backed test; no test database available");
            return;
        };

        let actor_id = Uuid::new_v4().to_string();
        let org_a_id = Uuid::new_v4().to_string();
        let org_b_id = Uuid::new_v4().to_string();

        let mut actor = test_user(&actor_id, UserType::Person);
        actor.email = "actor@example.com".to_string();

        let mut org_a = test_user(&org_a_id, UserType::Org);
        org_a.email = "org-a@example.com".to_string();
        org_a.display_name = Some("Acme Labs".to_string());
        org_a.slug = None;

        let mut org_b = test_user(&org_b_id, UserType::Org);
        org_b.email = "org-b@example.com".to_string();
        org_b.display_name = Some("Acme Labs".to_string());
        org_b.slug = None;

        let users = db.collection::<User>(USERS);
        users.insert_one(actor).await.expect("insert actor");
        users.insert_one(org_a).await.expect("insert dirty org a");

        let mut org_b_doc = bson::to_document(&org_b).expect("serialize dirty org b");
        org_b_doc.remove("slug");
        db.collection::<bson::Document>(USERS)
            .insert_one(org_b_doc)
            .await
            .expect("insert dirty org b without slug field");

        db.collection::<OrgMembership>(ORG_MEMBERSHIPS)
            .insert_many([
                test_membership(&org_a_id, &actor_id, OrgRole::Admin, None),
                test_membership(&org_b_id, &actor_id, OrgRole::Admin, None),
            ])
            .await
            .expect("insert admin memberships");

        migrate_backfill_org_slugs(&db)
            .await
            .expect("backfill org slugs");

        let docs: Vec<bson::Document> = db
            .collection::<bson::Document>(USERS)
            .find(doc! { "_id": { "$in": [&org_a_id, &org_b_id] } })
            .await
            .expect("find backfilled orgs")
            .try_collect()
            .await
            .expect("collect backfilled orgs");
        let mut slugs: Vec<String> = docs
            .iter()
            .map(|doc| doc.get_str("slug").expect("slug set").to_string())
            .collect();
        slugs.sort();
        assert_eq!(slugs, vec!["acme-labs", "acme-labs-2"]);

        ensure_indexes(&db).await.expect("ensure indexes");
        let indexes = db
            .run_command(doc! { "listIndexes": USERS })
            .await
            .expect("list user indexes");
        let index_docs = indexes
            .get_document("cursor")
            .expect("cursor")
            .get_array("firstBatch")
            .expect("first batch");
        let slug_index = index_docs
            .iter()
            .filter_map(|value| value.as_document())
            .find(|index| index.get_str("name") == Ok("users_org_slug_unique"))
            .expect("users_org_slug_unique index");
        assert_eq!(slug_index.get_bool("unique"), Ok(true));
        assert_eq!(
            slug_index
                .get_document("partialFilterExpression")
                .expect("partial filter")
                .get_str("user_type"),
            Ok("org")
        );
        assert_eq!(
            slug_index
                .get_document("partialFilterExpression")
                .expect("partial filter")
                .get_document("slug")
                .expect("slug filter")
                .get_str("$type"),
            Ok("string")
        );

        let state = test_app_state(db);
        let result = update_org(
            State(state),
            test_auth_user(&actor_id),
            Path(org_b_id),
            Json(UpdateOrgRequest {
                display_name: None,
                slug: Some("acme-labs".to_string()),
                avatar_url: None,
                contact_email: None,
                remote_credential_integrity_verification_opt_out: None,
            }),
        )
        .await;

        match result {
            Err(AppError::OrgSlugTaken(slug)) => assert_eq!(slug, "acme-labs"),
            Err(other) => panic!("unexpected error: {other}"),
            Ok(_) => panic!("duplicate slug patch should fail"),
        }
    }

    #[tokio::test]
    async fn update_org_remote_credential_integrity_opt_out_requires_admin_and_persists() {
        let Some(db) = connect_test_database("org_integrity_opt_out_patch").await else {
            eprintln!("Skipping MongoDB-backed test; no test database available");
            return;
        };

        let admin_id = Uuid::new_v4().to_string();
        let member_id = Uuid::new_v4().to_string();
        let org_id = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_many([
                test_user(&admin_id, UserType::Person),
                test_user(&member_id, UserType::Person),
                test_user(&org_id, UserType::Org),
            ])
            .await
            .expect("insert users");
        db.collection::<OrgMembership>(ORG_MEMBERSHIPS)
            .insert_many([
                test_membership(&org_id, &admin_id, OrgRole::Admin, None),
                test_membership(&org_id, &member_id, OrgRole::Member, None),
            ])
            .await
            .expect("insert memberships");

        let state = test_app_state(db.clone());
        let request = UpdateOrgRequest {
            display_name: None,
            slug: None,
            avatar_url: None,
            contact_email: None,
            remote_credential_integrity_verification_opt_out: Some(true),
        };

        let denied = update_org(
            State(state.clone()),
            test_auth_user(&member_id),
            Path(org_id.clone()),
            Json(request),
        )
        .await;
        assert!(matches!(denied, Err(AppError::OrgRoleInsufficient(_))));

        let Json(response) = update_org(
            State(state),
            test_auth_user(&admin_id),
            Path(org_id.clone()),
            Json(UpdateOrgRequest {
                display_name: None,
                slug: None,
                avatar_url: None,
                contact_email: None,
                remote_credential_integrity_verification_opt_out: Some(true),
            }),
        )
        .await
        .expect("admin can patch opt-out");
        assert!(response.remote_credential_integrity_verification_opt_out);

        let stored = db
            .collection::<User>(USERS)
            .find_one(doc! { "_id": &org_id })
            .await
            .expect("query org")
            .expect("org exists");
        assert!(
            stored
                .profile_config
                .release_integrity
                .remote_credential_integrity_verification_opt_out
        );
    }

    // ── invite_to_response: pure mapping tests ──────────────────────────

    #[test]
    fn invite_to_response_without_redeemer() {
        use crate::models::org_invite::OrgInvite;
        use crate::models::org_membership::{MemberScopeSource, OrgRole};
        use chrono::Utc;

        let now = Utc::now();
        let invite = OrgInvite {
            targeted: None,
            id: "inv-1".to_string(),
            org_user_id: "org-1".to_string(),
            nonce: "abc123".to_string(),
            role: OrgRole::Member,
            scope_source: MemberScopeSource::Inherit,
            allowed_service_ids: None,
            created_by: "admin-1".to_string(),
            expires_at: now + chrono::Duration::hours(24),
            redeemed_by: None,
            redeemed_at: None,
            created_at: now,
        };

        let resp = super::invite_to_response(invite, None);
        assert_eq!(resp.id, "inv-1");
        assert_eq!(resp.nonce, "abc123");
        assert_eq!(resp.role, OrgRoleWire::Member);
        assert_eq!(resp.scope_source, MemberScopeSourceWire::Inherit);
        assert!(resp.allowed_service_ids.is_none());
        assert_eq!(resp.created_by, "admin-1");
        assert!(resp.redeemed_by.is_none());
        assert!(resp.redeemed_by_email.is_none());
        assert!(resp.redeemed_by_display_name.is_none());
        assert!(resp.redeemed_at.is_none());
    }

    #[test]
    fn invite_to_response_with_redeemer() {
        use crate::models::org_invite::OrgInvite;
        use crate::models::org_membership::{MemberScopeSource, OrgRole};
        use crate::models::user::{User, UserProfileConfig, UserType};
        use chrono::Utc;

        let now = Utc::now();
        let invite = OrgInvite {
            targeted: None,
            id: "inv-2".to_string(),
            org_user_id: "org-1".to_string(),
            nonce: "def456".to_string(),
            role: OrgRole::Admin,
            scope_source: MemberScopeSource::Override,
            allowed_service_ids: Some(vec!["svc-a".to_string()]),
            created_by: "admin-1".to_string(),
            expires_at: now + chrono::Duration::hours(24),
            redeemed_by: Some("user-2".to_string()),
            redeemed_at: Some(now),
            created_at: now,
        };
        let redeemer = User {
            execution_permission_enrollment: None,
            id: "user-2".to_string(),
            email: "redeemer@test.com".to_string(),
            password_hash: None,
            display_name: Some("Redeemer User".to_string()),
            slug: None,
            avatar_url: None,
            email_verified: true,
            email_verification_token: None,
            email_verification_expires_at: None,
            password_reset_token: None,
            password_reset_expires_at: None,
            is_active: true,
            is_admin: false,
            is_operator: false,
            role_ids: vec![],
            group_ids: vec![],
            invite_code_id: None,
            mfa_enabled: false,
            social_provider: None,
            social_provider_id: None,
            user_type: UserType::Person,
            primary_org_id: None,
            created_at: now,
            updated_at: now,
            last_login_at: None,
            profile_config: UserProfileConfig::default(),
        };

        let resp = super::invite_to_response(invite, Some(&redeemer));
        assert_eq!(resp.id, "inv-2");
        assert_eq!(resp.role, OrgRoleWire::Admin);
        assert_eq!(resp.scope_source, MemberScopeSourceWire::Override);
        assert_eq!(resp.allowed_service_ids, Some(vec!["svc-a".to_string()]));
        assert_eq!(resp.redeemed_by.as_deref(), Some("user-2"));
        assert_eq!(resp.redeemed_by_email.as_deref(), Some("redeemer@test.com"));
        assert_eq!(
            resp.redeemed_by_display_name.as_deref(),
            Some("Redeemer User")
        );
        assert!(resp.redeemed_at.is_some());
    }

    #[test]
    fn invite_to_response_with_redeemer_without_display_name() {
        use crate::models::org_invite::OrgInvite;
        use crate::models::org_membership::{MemberScopeSource, OrgRole};
        use crate::models::user::{User, UserProfileConfig, UserType};
        use chrono::Utc;

        let now = Utc::now();
        let invite = OrgInvite {
            targeted: None,
            id: "inv-3".to_string(),
            org_user_id: "org-1".to_string(),
            nonce: "ghi789".to_string(),
            role: OrgRole::Viewer,
            scope_source: MemberScopeSource::Inherit,
            allowed_service_ids: None,
            created_by: "admin-1".to_string(),
            expires_at: now + chrono::Duration::hours(24),
            redeemed_by: Some("user-3".to_string()),
            redeemed_at: Some(now),
            created_at: now,
        };
        let redeemer = User {
            execution_permission_enrollment: None,
            id: "user-3".to_string(),
            email: "no-name@test.com".to_string(),
            password_hash: None,
            display_name: None,
            slug: None,
            avatar_url: None,
            email_verified: true,
            email_verification_token: None,
            email_verification_expires_at: None,
            password_reset_token: None,
            password_reset_expires_at: None,
            is_active: true,
            is_admin: false,
            is_operator: false,
            role_ids: vec![],
            group_ids: vec![],
            invite_code_id: None,
            mfa_enabled: false,
            social_provider: None,
            social_provider_id: None,
            user_type: UserType::Person,
            primary_org_id: None,
            created_at: now,
            updated_at: now,
            last_login_at: None,
            profile_config: UserProfileConfig::default(),
        };

        let resp = super::invite_to_response(invite, Some(&redeemer));
        assert_eq!(resp.redeemed_by_email.as_deref(), Some("no-name@test.com"));
        assert!(resp.redeemed_by_display_name.is_none());
    }

    // ── slug_for_response: pure mapping tests ───────────────────────────

    #[test]
    fn slug_for_response_returns_existing_slug() {
        use crate::models::user::{User, UserProfileConfig, UserType};
        use chrono::Utc;

        let now = Utc::now();
        let org = User {
            execution_permission_enrollment: None,
            id: "org-1".to_string(),
            email: "org@nyxid.local".to_string(),
            password_hash: None,
            display_name: Some("Acme Corp".to_string()),
            slug: Some("acme-corp".to_string()),
            avatar_url: None,
            email_verified: false,
            email_verification_token: None,
            email_verification_expires_at: None,
            password_reset_token: None,
            password_reset_expires_at: None,
            is_active: true,
            is_admin: false,
            is_operator: false,
            role_ids: vec![],
            group_ids: vec![],
            invite_code_id: None,
            mfa_enabled: false,
            social_provider: None,
            social_provider_id: None,
            user_type: UserType::Org,
            primary_org_id: None,
            created_at: now,
            updated_at: now,
            last_login_at: None,
            profile_config: UserProfileConfig::default(),
        };
        assert_eq!(super::slug_for_response(&org), "acme-corp");
    }

    #[test]
    fn slug_for_response_generates_slug_from_display_name() {
        use crate::models::user::{User, UserProfileConfig, UserType};
        use chrono::Utc;

        let now = Utc::now();
        let org = User {
            execution_permission_enrollment: None,
            id: "org-2".to_string(),
            email: "org@nyxid.local".to_string(),
            password_hash: None,
            display_name: Some("My Cool Org".to_string()),
            slug: None,
            avatar_url: None,
            email_verified: false,
            email_verification_token: None,
            email_verification_expires_at: None,
            password_reset_token: None,
            password_reset_expires_at: None,
            is_active: true,
            is_admin: false,
            is_operator: false,
            role_ids: vec![],
            group_ids: vec![],
            invite_code_id: None,
            mfa_enabled: false,
            social_provider: None,
            social_provider_id: None,
            user_type: UserType::Org,
            primary_org_id: None,
            created_at: now,
            updated_at: now,
            last_login_at: None,
            profile_config: UserProfileConfig::default(),
        };
        assert_eq!(super::slug_for_response(&org), "my-cool-org");
    }

    #[test]
    fn slug_for_response_falls_back_to_org_when_no_display_name_or_slug() {
        use crate::models::user::{User, UserProfileConfig, UserType};
        use chrono::Utc;

        let now = Utc::now();
        let org = User {
            execution_permission_enrollment: None,
            id: "org-3".to_string(),
            email: "org@nyxid.local".to_string(),
            password_hash: None,
            display_name: None,
            slug: None,
            avatar_url: None,
            email_verified: false,
            email_verification_token: None,
            email_verification_expires_at: None,
            password_reset_token: None,
            password_reset_expires_at: None,
            is_active: true,
            is_admin: false,
            is_operator: false,
            role_ids: vec![],
            group_ids: vec![],
            invite_code_id: None,
            mfa_enabled: false,
            social_provider: None,
            social_provider_id: None,
            user_type: UserType::Org,
            primary_org_id: None,
            created_at: now,
            updated_at: now,
            last_login_at: None,
            profile_config: UserProfileConfig::default(),
        };
        // When both slug and display_name are None, falls back to slugify("org")
        assert_eq!(super::slug_for_response(&org), "org");
    }

    // ── resolve_scope_source_for_update: additional edge cases ──────────

    #[test]
    fn resolve_scope_source_for_update_infers_override_when_service_ids_provided() {
        use crate::models::org_membership::MemberScopeSource;
        let ids: Option<Vec<String>> = Some(vec!["svc-1".to_string()]);
        assert_eq!(
            super::resolve_scope_source_for_update(None, Some(&ids)),
            Some(MemberScopeSource::Override)
        );
    }

    #[test]
    fn resolve_scope_source_for_update_infers_override_even_for_null_clear() {
        use crate::models::org_membership::MemberScopeSource;
        let ids: Option<Vec<String>> = None;
        // Passing Some(&None) means the field was explicitly set to null
        assert_eq!(
            super::resolve_scope_source_for_update(None, Some(&ids)),
            Some(MemberScopeSource::Override)
        );
    }

    #[test]
    fn resolve_scope_source_for_update_explicit_wins_over_inferred() {
        use crate::models::org_membership::MemberScopeSource;
        let ids: Option<Vec<String>> = Some(vec!["svc-1".to_string()]);
        assert_eq!(
            super::resolve_scope_source_for_update(
                Some(MemberScopeSourceWire::Inherit),
                Some(&ids),
            ),
            Some(MemberScopeSource::Inherit)
        );
    }

    // ── Wire type serde round-trips ─────────────────────────────────────

    #[test]
    fn org_role_wire_json_serialization() {
        assert_eq!(
            serde_json::to_string(&OrgRoleWire::Admin).unwrap(),
            r#""admin""#
        );
        assert_eq!(
            serde_json::to_string(&OrgRoleWire::Member).unwrap(),
            r#""member""#
        );
        assert_eq!(
            serde_json::to_string(&OrgRoleWire::Viewer).unwrap(),
            r#""viewer""#
        );
    }

    #[test]
    fn org_role_wire_json_deserialization() {
        assert_eq!(
            serde_json::from_str::<OrgRoleWire>(r#""admin""#).unwrap(),
            OrgRoleWire::Admin
        );
        assert_eq!(
            serde_json::from_str::<OrgRoleWire>(r#""member""#).unwrap(),
            OrgRoleWire::Member
        );
        assert_eq!(
            serde_json::from_str::<OrgRoleWire>(r#""viewer""#).unwrap(),
            OrgRoleWire::Viewer
        );
    }

    #[test]
    fn org_role_wire_rejects_unknown_role() {
        assert!(serde_json::from_str::<OrgRoleWire>(r#""superadmin""#).is_err());
    }

    #[test]
    fn member_scope_source_wire_json_roundtrip() {
        assert_eq!(
            serde_json::to_string(&MemberScopeSourceWire::Inherit).unwrap(),
            r#""inherit""#
        );
        assert_eq!(
            serde_json::to_string(&MemberScopeSourceWire::Override).unwrap(),
            r#""override""#
        );
        assert_eq!(
            serde_json::from_str::<MemberScopeSourceWire>(r#""inherit""#).unwrap(),
            MemberScopeSourceWire::Inherit
        );
        assert_eq!(
            serde_json::from_str::<MemberScopeSourceWire>(r#""override""#).unwrap(),
            MemberScopeSourceWire::Override
        );
    }

    // ── CreateOrgRequest validation edge cases ──────────────────────────

    #[test]
    fn create_org_request_valid_minimal() {
        let req = CreateOrgRequest {
            display_name: "A".to_string(),
            contact_email: None,
            avatar_url: None,
        };
        assert!(req.validate().is_ok());
    }

    #[test]
    fn create_org_request_valid_with_email() {
        let req = CreateOrgRequest {
            display_name: "Valid Org".to_string(),
            contact_email: Some("admin@example.com".to_string()),
            avatar_url: None,
        };
        assert!(req.validate().is_ok());
    }

    #[test]
    fn create_org_request_max_length_display_name() {
        let req = CreateOrgRequest {
            display_name: "x".repeat(128),
            contact_email: None,
            avatar_url: None,
        };
        assert!(req.validate().is_ok());
    }

    // ── UpdateOrgRequest validation ─────────────────────────────────────

    #[test]
    fn update_org_request_empty_display_name_rejected() {
        let req = UpdateOrgRequest {
            display_name: Some(String::new()),
            slug: None,
            avatar_url: None,
            contact_email: None,
            remote_credential_integrity_verification_opt_out: None,
        };
        assert!(req.validate().is_err());
    }

    #[test]
    fn update_org_request_too_long_display_name_rejected() {
        let req = UpdateOrgRequest {
            display_name: Some("x".repeat(129)),
            slug: None,
            avatar_url: None,
            contact_email: None,
            remote_credential_integrity_verification_opt_out: None,
        };
        assert!(req.validate().is_err());
    }

    #[test]
    fn update_org_request_valid_display_name() {
        let req = UpdateOrgRequest {
            display_name: Some("Updated Name".to_string()),
            slug: None,
            avatar_url: None,
            contact_email: None,
            remote_credential_integrity_verification_opt_out: None,
        };
        assert!(req.validate().is_ok());
    }

    #[test]
    fn update_org_request_all_none_passes_validation() {
        let req = UpdateOrgRequest {
            display_name: None,
            slug: None,
            avatar_url: None,
            contact_email: None,
            remote_credential_integrity_verification_opt_out: None,
        };
        assert!(req.validate().is_ok());
    }

    // ── CreateInviteRequest deserialization ──────────────────────────────

    #[test]
    fn create_invite_request_minimal() {
        let req: super::CreateInviteRequest = serde_json::from_str(r#"{"role":"member"}"#).unwrap();
        assert_eq!(req.role, OrgRoleWire::Member);
        assert!(req.scope_source.is_none());
        assert!(req.allowed_service_ids.is_none());
        assert!(req.ttl_hours.is_none());
    }

    #[test]
    fn create_invite_request_with_all_fields() {
        let req: super::CreateInviteRequest = serde_json::from_str(
            r#"{"role":"admin","scope_source":"override","allowed_service_ids":["svc-1"],"ttl_hours":48}"#,
        )
        .unwrap();
        assert_eq!(req.role, OrgRoleWire::Admin);
        assert_eq!(req.scope_source, Some(MemberScopeSourceWire::Override));
        assert_eq!(req.allowed_service_ids, Some(vec!["svc-1".to_string()]));
        assert_eq!(req.ttl_hours, Some(48));
    }

    // ── AddMemberRequest deserialization ─────────────────────────────────

    #[test]
    fn add_member_request_minimal() {
        let req: super::AddMemberRequest =
            serde_json::from_str(r#"{"user_id":"u-1","role":"viewer"}"#).unwrap();
        assert_eq!(req.user_id, "u-1");
        assert_eq!(req.role, OrgRoleWire::Viewer);
        assert!(req.scope_source.is_none());
        assert!(req.allowed_service_ids.is_none());
    }

    #[test]
    fn add_member_request_with_scope_override() {
        let req: super::AddMemberRequest = serde_json::from_str(
            r#"{"user_id":"u-2","role":"member","scope_source":"override","allowed_service_ids":["svc-a","svc-b"]}"#,
        )
        .unwrap();
        assert_eq!(req.scope_source, Some(MemberScopeSourceWire::Override));
        assert_eq!(
            req.allowed_service_ids,
            Some(vec!["svc-a".to_string(), "svc-b".to_string()])
        );
    }

    // ── SetPrimaryOrgRequest deserialization ─────────────────────────────

    #[test]
    fn set_primary_org_request_with_value() {
        let req: super::SetPrimaryOrgRequest =
            serde_json::from_str(r#"{"primary_org_id":"org-1"}"#).unwrap();
        assert_eq!(req.primary_org_id.as_deref(), Some("org-1"));
    }

    #[test]
    fn set_primary_org_request_with_null() {
        let req: super::SetPrimaryOrgRequest =
            serde_json::from_str(r#"{"primary_org_id":null}"#).unwrap();
        assert!(req.primary_org_id.is_none());
    }

    // ── OrgResponse serialization ───────────────────────────────────────

    #[test]
    fn org_response_serialization() {
        let resp = super::OrgResponse {
            id: "org-1".to_string(),
            slug: "acme".to_string(),
            display_name: Some("Acme".to_string()),
            avatar_url: None,
            contact_email: Some("admin@acme.com".to_string()),
            created_at: "2024-01-01T00:00:00Z".to_string(),
            updated_at: "2024-01-01T00:00:00Z".to_string(),
            remote_credential_integrity_verification_opt_out: false,
            your_role: OrgRoleWire::Admin,
            member_count: 5,
            is_primary: false,
            active_invite_count: 0,
            enabled_features: vec!["example_ui".to_string()],
        };
        let json = serde_json::to_value(&resp).unwrap();
        assert_eq!(json["id"], "org-1");
        assert_eq!(json["slug"], "acme");
        assert_eq!(json["your_role"], "admin");
        assert_eq!(json["member_count"], 5);
        assert_eq!(json["enabled_features"][0], "example_ui");
    }

    #[test]
    fn org_authorization_projection_excludes_user_text() {
        let detail = super::OrgResponse {
            id: "org-1".to_string(),
            slug: "Bearer Bot".to_string(),
            display_name: Some("Bearer nyxid_ag_abcdefghijklmnop".to_string()),
            avatar_url: Some("https://example.invalid/avatar".to_string()),
            contact_email: Some("token@example.invalid".to_string()),
            created_at: "2024-01-01T00:00:00Z".to_string(),
            updated_at: "2024-01-02T00:00:00Z".to_string(),
            remote_credential_integrity_verification_opt_out: false,
            your_role: OrgRoleWire::Admin,
            member_count: 1,
            is_primary: false,
            active_invite_count: 1,
            enabled_features: vec!["Bearer secret".to_string()],
        };
        let value = serde_json::to_value(
            super::OrgAuthorizationEvidenceResponse::from_org_response(&detail),
        )
        .unwrap();
        assert!(value.get("display_name").is_none());
        assert!(value.get("slug").is_none());
        assert!(value.get("contact_email").is_none());
        assert!(value.to_string().find("nyxid_").is_none());
    }

    #[test]
    fn member_authorization_projection_excludes_profile_text() {
        let detail = super::MemberResponse {
            membership_id: "membership-1".to_string(),
            user_id: "user-1".to_string(),
            display_name: Some("Bearer nyxid_ag_abcdefghijklmnop".to_string()),
            email: Some("secret@example.invalid".to_string()),
            role: OrgRoleWire::Member,
            scope_source: MemberScopeSourceWire::Override,
            allowed_service_ids: Some(vec!["service-1".to_string()]),
            effective_allowed_service_ids: Some(vec!["service-1".to_string()]),
            created_at: "2024-01-01T00:00:00Z".to_string(),
            revoked_at: None,
        };
        let value = serde_json::to_value(
            super::MemberAuthorizationEvidenceResponse::from_member_response(&detail),
        )
        .unwrap();
        assert!(value.get("display_name").is_none());
        assert!(value.get("email").is_none());
        assert!(value.to_string().find("nyxid_").is_none());
    }

    // ── ORG_INVITE_MAX_TTL_HOURS constant ───────────────────────────────

    #[test]
    fn org_invite_max_ttl_hours_is_30_days() {
        assert_eq!(super::ORG_INVITE_MAX_TTL_HOURS, 24 * 30);
    }

    // ── RedeemInviteResponse serialization ──────────────────────────────

    #[test]
    fn redeem_invite_response_serialization() {
        let resp = super::RedeemInviteResponse {
            org_id: "org-1".to_string(),
            role: OrgRoleWire::Member,
        };
        let json = serde_json::to_value(&resp).unwrap();
        assert_eq!(json["org_id"], "org-1");
        assert_eq!(json["role"], "member");
    }
}
