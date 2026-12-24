//! Feature-flag management with platform and creator-scoped authorization.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::feature_flag_metadata::FeatureFlagMetadata;
use crate::models::feature_flag_override::{FeatureFlagOverride, FlagTargetKind};
use crate::models::user::{COLLECTION_NAME as USERS, User};
use crate::mw::auth::AuthUser;
use crate::services::role_service::{self, FeatureFlagAccess};
use crate::services::{
    audit_service, feature_flag_admin_service as flag_admin, feature_flag_service,
};
use feature_flag_service::FlagTarget;
use mongodb::bson::doc;

#[derive(Debug, Serialize, ToSchema)]
pub struct AdminUserFeatureFlagOverride {
    pub user_id: String,
    pub user_email: Option<String>,
    pub user_display_name: Option<String>,
    pub enabled: bool,
    pub updated_at: String,
    pub updated_by: String,
}

impl AdminUserFeatureFlagOverride {
    fn from_row(
        row: FeatureFlagOverride,
        users: &std::collections::HashMap<
            String,
            feature_flag_service::PlatformOverrideUserDisplay,
        >,
    ) -> AppResult<Self> {
        let user_id = row.target_key.ok_or_else(|| {
            AppError::Internal("platform user override is missing its target key".to_string())
        })?;
        let user = users.get(&user_id);
        Ok(Self {
            user_id,
            user_email: user.map(|item| item.email.clone()),
            user_display_name: user.and_then(|item| item.display_name.clone()),
            enabled: row.enabled,
            updated_at: row.updated_at.to_rfc3339(),
            updated_by: row.updated_by,
        })
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AdminOrgFeatureFlagOverride {
    pub org_id: String,
    pub org_display_name: Option<String>,
    pub org_slug: Option<String>,
    pub enabled: bool,
    pub updated_at: String,
    pub updated_by: String,
}

impl AdminOrgFeatureFlagOverride {
    fn from_row(
        row: FeatureFlagOverride,
        orgs: &std::collections::HashMap<String, feature_flag_service::PlatformOverrideOrgDisplay>,
    ) -> AppResult<Self> {
        let org_id = row.org_user_id.ok_or_else(|| {
            AppError::Internal("org-scope override is missing its org id".to_string())
        })?;
        let org = orgs.get(&org_id);
        Ok(Self {
            org_display_name: org.and_then(|item| item.display_name.clone()),
            org_slug: org.and_then(|item| item.slug.clone()),
            org_id,
            enabled: row.enabled,
            updated_at: row.updated_at.to_rfc3339(),
            updated_by: row.updated_by,
        })
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExecutionEnrollmentProgress {
    pub org_id: String,
    pub generation: String,
    pub state: String,
    pub processed: i64,
    pub updated_at: String,
    pub last_error: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExecutionEnrollmentStatus {
    pub jobs: Vec<ExecutionEnrollmentProgress>,
    pub has_more: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AdminFeatureFlagItem {
    pub key: String,
    /// The description to show: the admin-authored one when set, otherwise the
    /// code-declared fallback.
    pub description: String,
    /// The code-declared description, always present. Rendered as the
    /// placeholder / reset target in the admin editor.
    pub code_description: String,
    /// The admin-authored description, when one has been written.
    pub custom_description: Option<String>,
    /// Who owns this flag (person, team, or contact). Admin-authored.
    pub owner: Option<String>,
    pub group: Option<String>,
    pub tags: Vec<String>,
    pub sunset: bool,
    pub metadata_updated_at: Option<String>,
    pub metadata_updated_by: Option<String>,
    pub default_enabled: bool,
    /// The flag that decides the default of this one, person by person.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follows: Option<String>,
    pub created_by: Option<String>,
    pub can_edit: bool,
    pub global_override: Option<bool>,
    pub org_overrides: Vec<AdminOrgFeatureFlagOverride>,
    pub user_overrides: Vec<AdminUserFeatureFlagOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_enrollment: Option<ExecutionEnrollmentStatus>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AdminFeatureFlagListResponse {
    pub flags: Vec<AdminFeatureFlagItem>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AdminFlagTargetKind {
    Global,
    Org,
    Role,
    User,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetAdminFeatureFlagRequest {
    pub target_kind: AdminFlagTargetKind,
    #[serde(default)]
    pub target_key: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ClearAdminFeatureFlagQuery {
    pub target_kind: AdminFlagTargetKind,
    #[serde(default)]
    pub target_key: Option<String>,
}

/// A parsed admin-API target: a platform-level row (`org_user_id = null`) or
/// an org-wide row for one org (wire `target_key` = that org's user id).
#[derive(Debug)]
enum AdminTarget {
    Platform(FlagTarget),
    OrgWide { org_user_id: String },
}

fn parse_target(kind: AdminFlagTargetKind, key: Option<&str>) -> AppResult<AdminTarget> {
    match kind {
        AdminFlagTargetKind::Global if key.is_none() => {
            Ok(AdminTarget::Platform(FlagTarget::Global))
        }
        AdminFlagTargetKind::Global => Err(AppError::BadRequest(
            "global target requires target_key to be null".to_string(),
        )),
        AdminFlagTargetKind::User => Ok(AdminTarget::Platform(FlagTarget::from_parts(
            FlagTargetKind::User,
            key,
        )?)),
        AdminFlagTargetKind::Org => {
            let org_id = key
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AppError::BadRequest(
                        "org target requires target_key to be the org's user id".to_string(),
                    )
                })?;
            Ok(AdminTarget::OrgWide {
                org_user_id: org_id.to_string(),
            })
        }
        AdminFlagTargetKind::Role => Err(AppError::BadRequest(
            "role targets are org-scoped; use the org feature-flag API".to_string(),
        )),
    }
}

async fn require_feature_flag_access(
    state: &AppState,
    auth: &AuthUser,
) -> AppResult<FeatureFlagAccess> {
    let user = state
        .db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": auth.user_id.to_string() })
        .await?
        .ok_or_else(|| AppError::NotFound("User not found".into()))?;
    let role = role_service::resolve_platform_role(&state.db, &user).await?;
    let access = role_service::feature_flag_access(&state.db, &user, role).await?;
    if !access.read_all && !access.manage_own {
        return Err(AppError::Forbidden("Feature flag access required".into()));
    }
    super::admin_helpers::require_privileged_session(state, auth, &user).await?;
    Ok(access)
}

async fn require_flag_write(
    state: &AppState,
    auth: &AuthUser,
    key: &str,
) -> AppResult<feature_flag_service::FlagDefinition> {
    let access = require_feature_flag_access(state, auth).await?;
    let def = feature_flag_service::get_definition(&state.db, key).await?;
    if !(access.manage_all
        || access.manage_own
            && def.created_by.as_deref() == Some(auth.user_id.to_string().as_str()))
    {
        return Err(AppError::Forbidden(
            "You may only edit feature flags you created".into(),
        ));
    }
    Ok(def)
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateFeatureFlagRequest {
    pub key: String,
    pub description: String,
    #[serde(default)]
    pub default_enabled: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CreateFeatureFlagResponse {
    pub key: String,
    pub created_by: Option<String>,
}

pub async fn create_feature_flag(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<CreateFeatureFlagRequest>,
) -> AppResult<impl IntoResponse> {
    let access = require_feature_flag_access(&state, &auth).await?;
    if !access.manage_own {
        return Err(AppError::Forbidden(
            "Feature flag creation permission required".into(),
        ));
    }
    let result = flag_admin::mutate(
        &state.db,
        &body.key,
        flag_admin::Mutation::Create {
            description: body.description,
            default_enabled: body.default_enabled,
        },
        &audit_service::AuditActor::from_auth_user(&auth),
    )
    .await?;
    let def = result.definition;
    Ok((
        StatusCode::CREATED,
        Json(CreateFeatureFlagResponse {
            key: def.key,
            created_by: def.created_by,
        }),
    ))
}

#[derive(Debug, Deserialize)]
pub struct FeatureFlagTargetsQuery {
    pub flag_key: String,
    pub kind: String,
    pub search: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct FeatureFlagTargetResponse {
    pub id: String,
    pub email: String,
    pub display_name: Option<String>,
    pub slug: Option<String>,
}

/// Limited directory projection, available only while editing an authorized flag.
pub async fn list_feature_flag_targets(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<FeatureFlagTargetsQuery>,
) -> AppResult<Json<Vec<FeatureFlagTargetResponse>>> {
    require_flag_write(&state, &auth, &query.flag_key).await?;
    let rows = feature_flag_service::search_rollout_targets(
        &state.db,
        &query.kind,
        query.search.as_deref(),
        query.limit.unwrap_or(20).clamp(1, 20),
    )
    .await?;
    audit_service::log_for_user(
        state.db.clone(),
        &auth,
        "feature_flag_targets_searched",
        Some(serde_json::json!({ "flag_key": query.flag_key, "kind": query.kind })),
    );
    Ok(Json(
        rows.into_iter()
            .map(|row| FeatureFlagTargetResponse {
                id: row.id,
                email: row.email,
                display_name: row.display_name,
                slug: row.slug,
            })
            .collect(),
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessQuery {
    #[serde(default)]
    mine: bool,
    search: Option<String>,
    after: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PersonAccess {
    id: String,
    email: String,
    display_name: Option<String>,
    enabled_features: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct AccessPage {
    flag_keys: Vec<String>,
    people: Vec<PersonAccess>,
    next_cursor: Option<String>,
}

/// GET /api/v1/admin/feature-flag-access
pub async fn list_feature_flag_access(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<AccessQuery>,
) -> AppResult<Json<AccessPage>> {
    super::admin_helpers::require_admin_or_operator(&state, &auth, "admin.feature_flags.access")
        .await?;
    if query
        .after
        .as_ref()
        .is_some_and(|cursor| cursor.len() > 128)
        || (query.mine && (query.after.is_some() || query.search.is_some()))
    {
        return Err(AppError::BadRequest("Invalid access filters".into()));
    }
    const PAGE_SIZE: usize = 20;
    let actor = auth.user_id.to_string();
    let mut accounts = feature_flag_service::search_accounts(
        &state.db,
        "person",
        query.search.as_deref(),
        PAGE_SIZE as u32 + 1,
        query.after.as_deref(),
        query.mine.then_some(actor.as_str()),
    )
    .await?;
    let next_cursor = (accounts.len() > PAGE_SIZE).then(|| accounts[PAGE_SIZE - 1].id.clone());
    accounts.truncate(PAGE_SIZE);
    let definitions = feature_flag_service::list_definitions(&state.db).await?;
    let mut resolved = feature_flag_service::personal_page(
        &state.db,
        &accounts.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        &definitions
            .iter()
            .map(|d| (d.key.as_str(), d.default_enabled, d.id.as_deref()))
            .collect::<Vec<_>>(),
    )
    .await?;
    let mut people = Vec::with_capacity(accounts.len());
    for account in accounts {
        let mut enabled_features = resolved
            .remove(&account.id)
            .ok_or_else(|| AppError::Internal("Missing personal flag evaluation".into()))?;
        super::users::retain_available_features(&state, &mut enabled_features);
        people.push(PersonAccess {
            id: account.id,
            email: account.email,
            display_name: account.display_name,
            enabled_features,
        });
    }
    Ok(Json(AccessPage {
        flag_keys: definitions.into_iter().map(|d| d.key).collect(),
        people,
        next_cursor,
    }))
}

/// GET /api/v1/admin/feature-flags
pub async fn list_feature_flags(
    State(state): State<AppState>,
    auth_user: AuthUser,
) -> AppResult<Json<AdminFeatureFlagListResponse>> {
    let access = require_feature_flag_access(&state, &auth_user).await?;
    if access.read_all && !access.manage_all {
        audit_service::log_for_user(
            state.db.clone(),
            &auth_user,
            "admin.read.by_operator",
            Some(serde_json::json!({ "endpoint": "admin.feature_flags.list" })),
        );
    }
    let actor = auth_user.user_id.to_string();
    let definitions: Vec<_> = feature_flag_service::list_definitions(&state.db)
        .await?
        .into_iter()
        .filter(|def| access.read_all || def.created_by.as_deref() == Some(actor.as_str()))
        .collect();
    let keys: std::collections::HashMap<_, _> = definitions
        .iter()
        .map(|def| (def.key.as_str(), def.id.as_deref()))
        .collect();
    let mut overrides = feature_flag_service::list_platform_overrides(&state.db).await?;
    overrides.retain(|row| {
        keys.get(row.flag_key.as_str())
            .is_some_and(|id| *id == row.definition_id.as_deref())
    });
    let mut org_rows = feature_flag_service::list_all_org_scope_overrides(&state.db).await?;
    org_rows.retain(|row| {
        keys.get(row.flag_key.as_str())
            .is_some_and(|id| *id == row.definition_id.as_deref())
    });
    let users = feature_flag_service::fetch_platform_override_users(&state.db, &overrides).await?;
    let orgs = feature_flag_service::fetch_override_org_display(&state.db, &org_rows).await?;
    let metadata = feature_flag_service::list_metadata(&state.db).await?;
    let mut flags = Vec::with_capacity(definitions.len());

    for def in &definitions {
        let global_override = overrides
            .iter()
            .find(|row| row.flag_key == def.key && row.target_kind == FlagTargetKind::Global)
            .map(|row| row.enabled);
        let org_overrides = org_rows
            .iter()
            .filter(|row| row.flag_key == def.key)
            .cloned()
            .map(|row| AdminOrgFeatureFlagOverride::from_row(row, &orgs))
            .collect::<AppResult<Vec<_>>>()?;
        let user_overrides = overrides
            .iter()
            .filter(|row| row.flag_key == def.key && row.target_kind == FlagTargetKind::User)
            .cloned()
            .map(|row| AdminUserFeatureFlagOverride::from_row(row, &users))
            .collect::<AppResult<Vec<_>>>()?;
        let meta = metadata.get(&def.key);
        let custom_description = meta.and_then(|row| row.description.clone());
        let execution_enrollment = if def.key
            == crate::services::execution_permission_enrollment::FLAG
        {
            let rows =
                crate::services::execution_permission_enrollment::jobs::progress(&state.db).await?;
            Some(ExecutionEnrollmentStatus {
                has_more: rows.len() > 100,
                jobs: rows
                    .into_iter()
                    .take(100)
                    .map(|row| ExecutionEnrollmentProgress {
                        org_id: row.org_id,
                        generation: row.generation,
                        state: row.state,
                        processed: row.processed,
                        updated_at: row.updated_at.to_rfc3339(),
                        last_error: row.last_error,
                    })
                    .collect(),
            })
        } else {
            None
        };
        flags.push(AdminFeatureFlagItem {
            execution_enrollment,
            key: def.key.to_string(),
            description: custom_description
                .clone()
                .unwrap_or_else(|| def.description.to_string()),
            code_description: def.description.to_string(),
            custom_description,
            owner: meta.and_then(|row| row.owner.clone()),
            group: meta.and_then(|row| row.group.clone()),
            tags: meta.map(|row| row.tags.clone()).unwrap_or_default(),
            sunset: meta.is_some_and(|row| row.sunset),
            metadata_updated_at: meta.map(|row| row.updated_at.to_rfc3339()),
            metadata_updated_by: meta.map(|row| row.updated_by.clone()),
            default_enabled: def.default_enabled,
            follows: def
                .id
                .is_none()
                .then(|| feature_flag_service::followed_flag(&def.key))
                .flatten()
                .map(str::to_owned),
            created_by: def.created_by.clone(),
            can_edit: access.manage_all
                || (access.manage_own && def.created_by.as_deref() == Some(actor.as_str())),
            global_override,
            org_overrides,
            user_overrides,
        });
    }

    Ok(Json(AdminFeatureFlagListResponse { flags }))
}

pub(crate) async fn get_channel_guest_pilot(
    State(state): State<AppState>,
    auth: AuthUser,
) -> AppResult<Json<crate::services::channel_guest_access::PilotSelection>> {
    use crate::services::channel_guest_access as runtime;
    crate::handlers::login_client_context::require_first_party_human(&auth)?;
    require_flag_write(&state, &auth, runtime::FLAG).await?;
    Ok(Json(runtime::pilot(&state.db).await?))
}

pub(crate) async fn set_channel_guest_pilot(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(selection): Json<crate::services::channel_guest_access::PilotSelection>,
) -> AppResult<Json<crate::services::channel_guest_access::PilotSelection>> {
    use crate::services::channel_guest_access as runtime;
    crate::handlers::login_client_context::require_first_party_human(&auth)?;
    require_flag_write(&state, &auth, runtime::FLAG).await?;
    let actor = audit_service::AuditActor::from_auth_user(&auth);
    Ok(Json(
        runtime::set_pilot(&state.db, selection, &actor).await?,
    ))
}

/// PUT /api/v1/admin/feature-flags/{flag_key}
pub async fn set_feature_flag(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(flag_key): Path<String>,
    Json(body): Json<SetAdminFeatureFlagRequest>,
) -> AppResult<Json<AdminUserFeatureFlagOverrideOrGlobal>> {
    if feature_flag_service::requires_oauth_policy_admin(&flag_key) {
        super::login_client_context::require_first_party_human(&auth_user)?;
        super::admin_helpers::require_admin(&state, &auth_user).await?;
    }
    require_flag_write(&state, &auth_user, &flag_key).await?;
    let (kind, target_id) = admin_override_target(body.target_kind, body.target_key.as_deref())?;
    let result = flag_admin::mutate(
        &state.db,
        &flag_key,
        flag_admin::Mutation::Override {
            kind,
            target_id,
            enabled: Some(body.enabled),
        },
        &audit_service::AuditActor::from_auth_user(&auth_user),
    )
    .await?;
    let row = result
        .override_row
        .ok_or_else(|| AppError::Internal("Flag override update returned no row".into()))?;

    Ok(Json(row.into()))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AdminUserFeatureFlagOverrideOrGlobal {
    pub target_kind: String,
    pub target_key: Option<String>,
    pub enabled: bool,
    pub updated_at: String,
    pub updated_by: String,
}

impl From<FeatureFlagOverride> for AdminUserFeatureFlagOverrideOrGlobal {
    fn from(row: FeatureFlagOverride) -> Self {
        Self {
            target_kind: row.target_kind.as_str().to_string(),
            // Org-wide rows store the org in `org_user_id` with a null
            // `target_key`; echo the org id back so the response mirrors the
            // request's wire shape.
            target_key: row.target_key.or(row.org_user_id),
            enabled: row.enabled,
            updated_at: row.updated_at.to_rfc3339(),
            updated_by: row.updated_by,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateFeatureFlagMetadataRequest {
    /// Replaces the code-declared description. Blank or absent clears it.
    #[serde(default)]
    pub description: Option<String>,
    /// Who owns the flag. Blank or absent clears it.
    #[serde(default)]
    pub owner: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AdminFeatureFlagMetadataResponse {
    pub key: String,
    /// Effective description after the write: the admin text when set,
    /// otherwise the code-declared fallback.
    pub description: String,
    pub code_description: String,
    pub custom_description: Option<String>,
    pub owner: Option<String>,
    pub group: Option<String>,
    pub tags: Vec<String>,
    pub sunset: bool,
    pub metadata_updated_at: Option<String>,
    pub metadata_updated_by: Option<String>,
}

impl AdminFeatureFlagMetadataResponse {
    fn build(def: &feature_flag_service::FlagDefinition, row: Option<FeatureFlagMetadata>) -> Self {
        let row = row.filter(feature_flag_service::has_metadata);
        let custom_description = row.as_ref().and_then(|meta| meta.description.clone());
        Self {
            key: def.key.to_string(),
            description: custom_description
                .clone()
                .unwrap_or_else(|| def.description.to_string()),
            code_description: def.description.to_string(),
            custom_description,
            owner: row.as_ref().and_then(|meta| meta.owner.clone()),
            group: row.as_ref().and_then(|meta| meta.group.clone()),
            tags: row
                .as_ref()
                .map(|meta| meta.tags.clone())
                .unwrap_or_default(),
            sunset: row.as_ref().is_some_and(|meta| meta.sunset),
            metadata_updated_at: row.as_ref().map(|meta| meta.updated_at.to_rfc3339()),
            metadata_updated_by: row.map(|meta| meta.updated_by),
        }
    }
}

/// PUT /api/v1/admin/feature-flags/{flag_key}/metadata
///
/// Full replace: whichever of `description` / `owner` is blank or absent is
/// cleared. Organization fields are preserved; empty metadata is presented as
/// the code default while its internal row remains safe for concurrent writes.
pub async fn update_feature_flag_metadata(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(flag_key): Path<String>,
    Json(body): Json<UpdateFeatureFlagMetadataRequest>,
) -> AppResult<Json<AdminFeatureFlagMetadataResponse>> {
    let def = require_flag_write(&state, &auth_user, &flag_key).await?;
    let row = flag_admin::mutate(
        &state.db,
        &flag_key,
        flag_admin::Mutation::Metadata(flag_admin::MetadataPatch {
            description: Some(body.description),
            owner: Some(body.owner),
            ..Default::default()
        }),
        &audit_service::AuditActor::from_auth_user(&auth_user),
    )
    .await?
    .metadata;
    Ok(Json(AdminFeatureFlagMetadataResponse::build(&def, row)))
}

#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchFeatureFlagMetadataRequest {
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub description: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub owner: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub group: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_present")]
    pub tags: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_present")]
    pub expected_tags: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_present")]
    pub sunset: Option<bool>,
}

fn deserialize_present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// PATCH /api/v1/admin/feature-flags/{flag_key}/metadata
pub async fn patch_feature_flag_metadata(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(flag_key): Path<String>,
    Json(body): Json<PatchFeatureFlagMetadataRequest>,
) -> AppResult<Json<AdminFeatureFlagMetadataResponse>> {
    let def = require_flag_write(&state, &auth_user, &flag_key).await?;
    let row = flag_admin::mutate(
        &state.db,
        &flag_key,
        flag_admin::Mutation::Metadata(flag_admin::MetadataPatch {
            description: body.description,
            owner: body.owner,
            group: body.group,
            tags: body.tags,
            sunset: body.sunset,
            expected_tags: body.expected_tags,
        }),
        &audit_service::AuditActor::from_auth_user(&auth_user),
    )
    .await?
    .metadata;
    Ok(Json(AdminFeatureFlagMetadataResponse::build(&def, row)))
}

/// DELETE /api/v1/admin/feature-flags/{flag_key}
pub async fn clear_feature_flag(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(flag_key): Path<String>,
    Query(query): Query<ClearAdminFeatureFlagQuery>,
) -> AppResult<impl IntoResponse> {
    if feature_flag_service::requires_oauth_policy_admin(&flag_key) {
        super::login_client_context::require_first_party_human(&auth_user)?;
        super::admin_helpers::require_admin(&state, &auth_user).await?;
    }
    require_flag_write(&state, &auth_user, &flag_key).await?;
    let (kind, target_id) = admin_override_target(query.target_kind, query.target_key.as_deref())?;
    flag_admin::mutate(
        &state.db,
        &flag_key,
        flag_admin::Mutation::Override {
            kind,
            target_id,
            enabled: None,
        },
        &audit_service::AuditActor::from_auth_user(&auth_user),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn admin_override_target(
    kind: AdminFlagTargetKind,
    key: Option<&str>,
) -> AppResult<(FlagTargetKind, Option<String>)> {
    Ok(match parse_target(kind, key)? {
        AdminTarget::Platform(FlagTarget::Global) => (FlagTargetKind::Global, None),
        AdminTarget::Platform(FlagTarget::User(id)) => (FlagTargetKind::User, Some(id)),
        AdminTarget::OrgWide { org_user_id } => (FlagTargetKind::Org, Some(org_user_id)),
        _ => return Err(AppError::BadRequest("Unsupported rollout target".into())),
    })
}

#[derive(Debug, Deserialize)]
pub struct FlagHistoryQuery {
    pub before: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct FlagHistoryEntry {
    pub id: String,
    pub actor_id: Option<String>,
    pub actor_name: Option<String>,
    pub actor_email: Option<String>,
    pub target_name: Option<String>,
    pub event_type: String,
    pub details: serde_json::Value,
    pub created_at: String,
    pub legacy: bool,
}
#[derive(Debug, Serialize)]
pub struct FlagHistoryResponse {
    pub entries: Vec<FlagHistoryEntry>,
    pub next_cursor: Option<String>,
    pub legacy_ambiguous_omitted: bool,
    pub origin: FlagHistoryOrigin,
}
#[derive(Debug, Serialize)]
pub struct FlagHistoryOrigin {
    pub created_by: Option<String>,
    pub creator_name: Option<String>,
    pub created_at: Option<String>,
}

pub async fn list_feature_flag_history(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(key): Path<String>,
    Query(query): Query<FlagHistoryQuery>,
) -> AppResult<Json<FlagHistoryResponse>> {
    let access = require_feature_flag_access(&state, &auth).await?;
    let def = feature_flag_service::get_definition(&state.db, &key).await?;
    let created_by_actor = def.created_by.as_deref() == Some(auth.user_id.to_string().as_str());
    if !(access.read_all || access.manage_own && created_by_actor) {
        return Err(AppError::Forbidden(
            "You may only view history for flags you created".into(),
        ));
    }
    if access.read_all && !access.manage_all {
        audit_service::log_for_user(
            state.db.clone(),
            &auth,
            "admin.read.by_operator",
            Some(serde_json::json!({"endpoint":"admin.feature_flags.history","flag_key":key})),
        );
    }
    let history = flag_admin::history(&state.db, &def, query.before.as_deref()).await?;
    let origin = FlagHistoryOrigin {
        created_by: def.created_by.clone(),
        creator_name: def
            .created_by
            .as_ref()
            .and_then(|id| history.actors.get(id))
            .and_then(|actor| {
                actor
                    .display_name
                    .clone()
                    .or_else(|| access.read_all.then(|| actor.email.clone()))
            }),
        created_at: def.created_at.map(|at| at.to_rfc3339()),
    };
    let entries = history
        .entries
        .into_iter()
        .map(|entry| {
            let actor = entry.user_id.as_ref().and_then(|id| history.actors.get(id));
            FlagHistoryEntry {
                id: entry.id,
                actor_name: actor.and_then(|u| u.display_name.clone()),
                actor_email: actor.filter(|_| access.read_all).map(|u| u.email.clone()),
                target_name: entry.event_data.as_ref().and_then(|data| {
                    data.get("org_user_id")
                        .and_then(serde_json::Value::as_str)
                        .or_else(|| data.get("target_key").and_then(serde_json::Value::as_str))
                        .and_then(|id| history.actors.get(id))
                        .and_then(|target| {
                            target
                                .display_name
                                .clone()
                                .or_else(|| target.slug.clone())
                                .or_else(|| access.read_all.then(|| target.email.clone()))
                        })
                }),
                actor_id: entry.user_id,
                event_type: entry.event_type,
                legacy: entry
                    .event_data
                    .as_ref()
                    .is_none_or(|data| data.get("definition_id").is_none()),
                details: {
                    let data = entry.event_data.unwrap_or_else(|| serde_json::json!({}));
                    let mut details = serde_json::Map::new();
                    for field in [
                        "description",
                        "owner",
                        "cleared",
                        "changed_fields",
                        "default_enabled",
                        "target_kind",
                        "target_key",
                        "org_user_id",
                        "enabled",
                        "before",
                        "after",
                    ] {
                        if let Some(value) = data.get(field) {
                            details.insert(field.into(), value.clone());
                        }
                    }
                    serde_json::Value::Object(details)
                },
                created_at: entry.created_at.to_rfc3339(),
            }
        })
        .collect();
    Ok(Json(FlagHistoryResponse {
        entries,
        next_cursor: history.next_cursor,
        legacy_ambiguous_omitted: history.legacy_ambiguous_omitted,
        origin,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::user::{COLLECTION_NAME as USERS, UserType};
    use crate::services::role_service;
    use crate::test_utils::{
        connect_test_database, init_test_audit_chain_hmac_key, test_app_state, test_auth_user,
        test_user,
    };
    use axum::extract::{Path, Query, State};
    use uuid::Uuid;

    async fn setup(prefix: &str) -> Option<(AppState, String, String, String)> {
        init_test_audit_chain_hmac_key();
        let db = connect_test_database(prefix).await?;
        role_service::seed_system_roles(&db).await.ok()?;
        db.collection::<mongodb::bson::Document>(
            crate::models::feature_flag_definition::COLLECTION_NAME,
        )
        .create_index(
            mongodb::IndexModel::builder()
                .keys(doc! { "flag_key": 1 })
                .options(
                    mongodb::options::IndexOptions::builder()
                        .unique(true)
                        .build(),
                )
                .build(),
        )
        .await
        .expect("definition key index");
        let role_ids = role_service::get_platform_role_ids(&db).await.ok()?;
        let admin_id = Uuid::new_v4().to_string();
        let operator_id = Uuid::new_v4().to_string();
        let target_id = Uuid::new_v4().to_string();
        let mut admin = test_user(&admin_id, UserType::Person);
        admin.role_ids.push(role_ids.admin);
        let mut operator = test_user(&operator_id, UserType::Person);
        operator.role_ids.push(role_ids.operator);
        db.collection(USERS)
            .insert_many([admin, operator, test_user(&target_id, UserType::Person)])
            .await
            .ok()?;
        Some((test_app_state(db), admin_id, operator_id, target_id))
    }

    async fn assign_flag_role(state: &AppState, user_id: &str, slug: &str) {
        let role = state
            .db
            .collection::<crate::models::role::Role>(crate::models::role::COLLECTION_NAME)
            .find_one(doc! { "slug": slug })
            .await
            .unwrap()
            .unwrap();
        state
            .db
            .collection::<User>(USERS)
            .update_one(
                doc! { "_id": user_id },
                doc! { "$addToSet": { "role_ids": role.id } },
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn access_lookup_uses_saved_personal_rollouts_and_platform_read_scope() {
        use crate::models::org_membership::{COLLECTION_NAME as MEMBERSHIPS, OrgRole};
        let (state, admin, operator, target) = setup("flag_access").await.unwrap();
        let lookup = |actor: &str, query| {
            list_feature_flag_access(State(state.clone()), test_auth_user(actor), Query(query))
        };
        assign_flag_role(
            &state,
            &target,
            crate::models::role::FEATURE_FLAG_ADMIN_ROLE_SLUG,
        )
        .await;
        assert!(matches!(
            lookup(&target, AccessQuery::default()).await,
            Err(AppError::Forbidden(_))
        ));
        let org = Uuid::new_v4().to_string();
        state
            .db
            .collection(USERS)
            .insert_one(test_user(&org, UserType::Org))
            .await
            .unwrap();
        state
            .db
            .collection(MEMBERSHIPS)
            .insert_one(crate::test_utils::test_membership(
                &org,
                &target,
                OrgRole::Member,
                None,
            ))
            .await
            .unwrap();
        let key = "preview:reports";
        create_feature_flag(
            State(state.clone()),
            test_auth_user(&admin),
            Json(CreateFeatureFlagRequest {
                key: key.into(),
                description: "Reports".into(),
                default_enabled: false,
            }),
        )
        .await
        .unwrap();
        for (kind, id, enabled) in [
            (AdminFlagTargetKind::Org, &org, true),
            (AdminFlagTargetKind::User, &target, false),
        ] {
            let Json(saved) = set_feature_flag(
                State(state.clone()),
                test_auth_user(&admin),
                Path(key.into()),
                Json(SetAdminFeatureFlagRequest {
                    target_kind: kind,
                    target_key: Some(id.clone()),
                    enabled,
                }),
            )
            .await
            .unwrap();
            assert_eq!(saved.enabled, enabled);
            let Json(page) = lookup(
                &operator,
                AccessQuery {
                    search: Some(format!("{target}@EXAMPLE.COM")),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(page.people.len(), 1);
            assert_eq!(page.people[0].id, target);
            assert!(page.flag_keys.iter().any(|k| k == key));
            assert_eq!(
                page.people[0].enabled_features.iter().any(|k| k == key),
                enabled
            );
            assert_eq!(
                page.people[0].enabled_features,
                feature_flag_service::resolve_personal_features(&state.db, &target)
                    .await
                    .unwrap()
            );
        }
        let Json(page) = lookup(
            &admin,
            AccessQuery {
                mine: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(page.people.len(), 1);
        assert_eq!(page.people[0].id, admin);
        assert!(page.next_cursor.is_none());
    }

    #[tokio::test]
    async fn access_lookup_pages_active_people_and_treats_search_as_literal() {
        let (state, admin, _, _) = setup("flag_access_pages").await.unwrap();
        let mut users: Vec<_> = (0..19)
            .map(|_| test_user(&Uuid::new_v4().to_string(), UserType::Person))
            .collect();
        users[0].is_active = false;
        users.push(test_user(&Uuid::new_v4().to_string(), UserType::Org));
        state.db.collection(USERS).insert_many(users).await.unwrap();
        let lookup = |search, after| {
            list_feature_flag_access(
                State(state.clone()),
                test_auth_user(&admin),
                Query(AccessQuery {
                    search,
                    after,
                    mine: false,
                }),
            )
        };
        let Json(first) = lookup(None, None).await.unwrap();
        assert_eq!(first.people.len(), 20);
        let Json(last) = lookup(None, first.next_cursor).await.unwrap();
        assert_eq!(last.people.len(), 1);
        assert!(last.people[0].id > first.people.last().unwrap().id);
        assert!(last.next_cursor.is_none());
        assert!(
            lookup(Some(".*".into()), None)
                .await
                .unwrap()
                .0
                .people
                .is_empty()
        );
        assert!(matches!(
            lookup(Some("x".repeat(129)), None).await,
            Err(AppError::BadRequest(_))
        ));
    }

    #[tokio::test]
    async fn feature_flag_operator_ownership_and_admin_access() {
        let (state, platform_admin, legacy_operator, creator) =
            setup("flag_roles").await.expect("feature flag test setup");
        assign_flag_role(
            &state,
            &creator,
            crate::models::role::FEATURE_FLAG_OPERATOR_ROLE_SLUG,
        )
        .await;
        create_feature_flag(
            State(state.clone()),
            test_auth_user(&creator),
            Json(CreateFeatureFlagRequest {
                key: "team:owned".into(),
                description: "Our feature".into(),
                default_enabled: false,
            }),
        )
        .await
        .unwrap();
        let Json(list) = list_feature_flags(State(state.clone()), test_auth_user(&creator))
            .await
            .unwrap();
        assert_eq!(list.flags.len(), 1);
        assert_eq!(list.flags[0].key, "team:owned");
        assert_eq!(list.flags[0].created_by.as_deref(), Some(creator.as_str()));
        assert!(list.flags[0].can_edit);
        let Json(enabled) = set_feature_flag(
            State(state.clone()),
            test_auth_user(&creator),
            Path("team:owned".into()),
            Json(SetAdminFeatureFlagRequest {
                target_kind: AdminFlagTargetKind::Global,
                target_key: None,
                enabled: true,
            }),
        )
        .await
        .unwrap();
        assert!(enabled.enabled);
        assert!(
            feature_flag_service::resolve_personal_features(&state.db, &creator)
                .await
                .unwrap()
                .contains(&"team:owned".to_string())
        );
        let Json(targets) = list_feature_flag_targets(
            State(state.clone()),
            test_auth_user(&creator),
            Query(FeatureFlagTargetsQuery {
                flag_key: "team:owned".into(),
                kind: "person".into(),
                search: None,
                limit: Some(2),
            }),
        )
        .await
        .unwrap();
        assert_eq!(targets.len(), 2);
        let target_json = serde_json::to_value(&targets[0]).unwrap();
        assert_eq!(target_json.as_object().unwrap().len(), 4);
        let mut inactive = test_user(&Uuid::new_v4().to_string(), UserType::Person);
        inactive.email = "inactive-target@example.invalid".into();
        inactive.is_active = false;
        state
            .db
            .collection(USERS)
            .insert_one(inactive)
            .await
            .unwrap();
        let Json(targets) = list_feature_flag_targets(
            State(state.clone()),
            test_auth_user(&creator),
            Query(FeatureFlagTargetsQuery {
                flag_key: "team:owned".into(),
                kind: "person".into(),
                search: Some("inactive-target".into()),
                limit: None,
            }),
        )
        .await
        .unwrap();
        assert!(targets.is_empty());
        clear_feature_flag(
            State(state.clone()),
            test_auth_user(&creator),
            Path("team:owned".into()),
            Query(ClearAdminFeatureFlagQuery {
                target_kind: AdminFlagTargetKind::Global,
                target_key: None,
            }),
        )
        .await
        .unwrap();
        assert!(
            !feature_flag_service::resolve_personal_features(&state.db, &creator)
                .await
                .unwrap()
                .contains(&"team:owned".to_string())
        );
        // Neither code flags nor another creator's flag may be claimed by editing metadata.
        assert!(matches!(
            patch_feature_flag_metadata(
                State(state.clone()),
                test_auth_user(&creator),
                Path("example_ui".into()),
                Json(PatchFeatureFlagMetadataRequest {
                    group: None,
                    tags: None,
                    expected_tags: None,
                    sunset: None,
                    description: None,
                    owner: Some(Some(creator.clone())),
                })
            )
            .await,
            Err(AppError::Forbidden(_))
        ));
        feature_flag_service::create_definition(
            &state.db,
            "team:other",
            "Other flag",
            false,
            &platform_admin,
        )
        .await
        .unwrap();
        assert!(matches!(
            clear_feature_flag(
                State(state.clone()),
                test_auth_user(&creator),
                Path("team:other".into()),
                Query(ClearAdminFeatureFlagQuery {
                    target_kind: AdminFlagTargetKind::Global,
                    target_key: None,
                })
            )
            .await,
            Err(AppError::Forbidden(_))
        ));
        let Json(metadata) = patch_feature_flag_metadata(
            State(state.clone()),
            test_auth_user(&creator),
            Path("team:owned".into()),
            Json(PatchFeatureFlagMetadataRequest {
                group: None,
                tags: None,
                expected_tags: None,
                sunset: None,
                description: Some(None),
                owner: Some(Some("Someone else".into())),
            }),
        )
        .await
        .unwrap();
        assert_eq!(metadata.owner.as_deref(), Some("Someone else"));
        assert!(
            require_flag_write(&state, &test_auth_user(&creator), "team:owned")
                .await
                .is_ok()
        );
        assert!(matches!(
            create_feature_flag(
                State(state.clone()),
                test_auth_user(&creator),
                Json(CreateFeatureFlagRequest {
                    key: "team:owned".into(),
                    description: "Overwrite".into(),
                    default_enabled: true,
                })
            )
            .await,
            Err(AppError::Conflict(_))
        ));
        assert!(matches!(
            create_feature_flag(
                State(state.clone()),
                test_auth_user(&creator),
                Json(CreateFeatureFlagRequest {
                    key: "example_ui".into(),
                    description: "Claim built-in".into(),
                    default_enabled: true,
                })
            )
            .await,
            Err(AppError::Conflict(_))
        ));
        // Existing platform operators keep their read-only behavior.
        let Json(list) = list_feature_flags(State(state.clone()), test_auth_user(&legacy_operator))
            .await
            .unwrap();
        assert!(list.flags.len() > 2);
        assert!(list.flags.iter().all(|flag| !flag.can_edit));
        assert!(
            require_flag_write(&state, &test_auth_user(&legacy_operator), "team:owned")
                .await
                .is_err()
        );
        // A feature flag admin is an ordinary user and can edit built-ins and other creators' flags.
        let flag_admin_id = Uuid::new_v4().to_string();
        state
            .db
            .collection(USERS)
            .insert_one(test_user(&flag_admin_id, UserType::Person))
            .await
            .unwrap();
        assign_flag_role(
            &state,
            &flag_admin_id,
            crate::models::role::FEATURE_FLAG_ADMIN_ROLE_SLUG,
        )
        .await;
        assert!(
            require_flag_write(&state, &test_auth_user(&flag_admin_id), "example_ui")
                .await
                .is_ok()
        );
        assert!(
            require_flag_write(&state, &test_auth_user(&flag_admin_id), "team:owned")
                .await
                .is_ok()
        );
        assert!(
            crate::handlers::admin_helpers::require_admin(&state, &test_auth_user(&flag_admin_id))
                .await
                .is_err()
        );
        // Revocation applies on the next request, including directory access.
        state
            .db
            .collection::<User>(USERS)
            .update_one(
                doc! { "_id": &creator },
                doc! { "$set": { "role_ids": [] } },
            )
            .await
            .unwrap();
        assert!(
            list_feature_flags(State(state.clone()), test_auth_user(&creator))
                .await
                .is_err()
        );
        assert!(
            list_feature_flag_targets(
                State(state),
                test_auth_user(&creator),
                Query(FeatureFlagTargetsQuery {
                    flag_key: "team:owned".into(),
                    kind: "person".into(),
                    search: None,
                    limit: None,
                })
            )
            .await
            .is_err()
        );
    }

    #[test]
    fn target_validation_rejects_invalid_platform_scopes() {
        assert!(parse_target(AdminFlagTargetKind::Global, Some("x")).is_err());
        assert!(parse_target(AdminFlagTargetKind::User, None).is_err());
        assert!(parse_target(AdminFlagTargetKind::Org, None).is_err());
        assert!(parse_target(AdminFlagTargetKind::Org, Some("  ")).is_err());
        assert!(parse_target(AdminFlagTargetKind::Role, Some("admin")).is_err());
        assert!(matches!(
            parse_target(AdminFlagTargetKind::Org, Some("org-1")),
            Ok(AdminTarget::OrgWide { org_user_id }) if org_user_id == "org-1"
        ));
    }

    #[tokio::test]
    async fn set_list_clear_round_trip_and_unknown_rejection() {
        let Some((state, admin_id, _operator_id, target_id)) =
            setup("admin_feature_flags_flow").await
        else {
            eprintln!("skipping admin feature flag handler test: no local MongoDB available");
            return;
        };
        let auth = test_auth_user(&admin_id);
        let flag_key = "example_ui".to_string();

        let _ = set_feature_flag(
            State(state.clone()),
            auth.clone(),
            Path(flag_key.clone()),
            Json(SetAdminFeatureFlagRequest {
                target_kind: AdminFlagTargetKind::User,
                target_key: Some(target_id.clone()),
                enabled: true,
            }),
        )
        .await
        .expect("set user override");

        let Json(list) = list_feature_flags(State(state.clone()), auth.clone())
            .await
            .expect("list flags");
        let item = list.flags.iter().find(|flag| flag.key == flag_key).unwrap();
        assert_eq!(item.user_overrides.len(), 1);
        assert_eq!(item.user_overrides[0].user_id, target_id);
        let expected_email = format!("{target_id}@example.com");
        assert_eq!(
            item.user_overrides[0].user_email.as_deref(),
            Some(expected_email.as_str())
        );
        assert_eq!(
            item.user_overrides[0].user_display_name.as_deref(),
            Some("Test User")
        );

        state
            .db
            .collection::<crate::models::user::User>(USERS)
            .delete_one(mongodb::bson::doc! { "_id": &target_id })
            .await
            .expect("delete target user");
        let Json(list) = list_feature_flags(State(state.clone()), auth.clone())
            .await
            .expect("list flags after target deletion");
        let item = list.flags.iter().find(|flag| flag.key == flag_key).unwrap();
        assert_eq!(item.user_overrides.len(), 1);
        assert_eq!(item.user_overrides[0].user_id, target_id);
        assert!(item.user_overrides[0].user_email.is_none());
        assert!(item.user_overrides[0].user_display_name.is_none());

        let missing_user_error = set_feature_flag(
            State(state.clone()),
            auth.clone(),
            Path(flag_key.clone()),
            Json(SetAdminFeatureFlagRequest {
                target_kind: AdminFlagTargetKind::User,
                target_key: Some(Uuid::new_v4().to_string()),
                enabled: true,
            }),
        )
        .await
        .expect_err("missing target user rejected");
        assert!(matches!(missing_user_error, AppError::NotFound(_)));

        clear_feature_flag(
            State(state.clone()),
            auth.clone(),
            Path(flag_key),
            Query(ClearAdminFeatureFlagQuery {
                target_kind: AdminFlagTargetKind::User,
                target_key: Some(target_id),
            }),
        )
        .await
        .expect("clear user override");

        let err = set_feature_flag(
            State(state),
            auth,
            Path("unknown".to_string()),
            Json(SetAdminFeatureFlagRequest {
                target_kind: AdminFlagTargetKind::Global,
                target_key: None,
                enabled: true,
            }),
        )
        .await
        .expect_err("unknown flag rejected");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn org_override_round_trip_and_validation() {
        let Some((state, admin_id, _operator_id, target_id)) =
            setup("admin_feature_flags_org_flow").await
        else {
            eprintln!("skipping admin feature flag org test: no local MongoDB available");
            return;
        };
        let auth = test_auth_user(&admin_id);
        let flag_key = "example_ui".to_string();
        let org_id = Uuid::new_v4().to_string();
        state
            .db
            .collection(USERS)
            .insert_one(test_user(&org_id, UserType::Org))
            .await
            .expect("insert org user");

        // Set an org-wide override. The response echoes the org id.
        let Json(row) = set_feature_flag(
            State(state.clone()),
            auth.clone(),
            Path(flag_key.clone()),
            Json(SetAdminFeatureFlagRequest {
                target_kind: AdminFlagTargetKind::Org,
                target_key: Some(org_id.clone()),
                enabled: true,
            }),
        )
        .await
        .expect("set org override");
        assert_eq!(row.target_kind, "org");
        assert_eq!(row.target_key.as_deref(), Some(org_id.as_str()));
        assert!(row.enabled);

        // The admin list shows the enriched org override; the org's own
        // override set picks up the identical row.
        let Json(list) = list_feature_flags(State(state.clone()), auth.clone())
            .await
            .expect("list flags");
        let item = list.flags.iter().find(|flag| flag.key == flag_key).unwrap();
        assert_eq!(item.org_overrides.len(), 1);
        assert_eq!(item.org_overrides[0].org_id, org_id);
        assert_eq!(
            item.org_overrides[0].org_display_name.as_deref(),
            Some("Test Org")
        );
        let org_rows = crate::services::feature_flag_service::list_overrides(&state.db, &org_id)
            .await
            .expect("org rows");
        assert_eq!(org_rows.len(), 1);

        // Nonexistent org and person accounts are rejected as not-an-org.
        for bad_org in [Uuid::new_v4().to_string(), target_id] {
            let err = set_feature_flag(
                State(state.clone()),
                auth.clone(),
                Path(flag_key.clone()),
                Json(SetAdminFeatureFlagRequest {
                    target_kind: AdminFlagTargetKind::Org,
                    target_key: Some(bad_org),
                    enabled: true,
                }),
            )
            .await
            .expect_err("non-org target rejected");
            assert!(matches!(err, AppError::NotFound(_)));
        }

        // Clear removes the row from both views.
        clear_feature_flag(
            State(state.clone()),
            auth.clone(),
            Path(flag_key.clone()),
            Query(ClearAdminFeatureFlagQuery {
                target_kind: AdminFlagTargetKind::Org,
                target_key: Some(org_id.clone()),
            }),
        )
        .await
        .expect("clear org override");
        let Json(list) = list_feature_flags(State(state), auth)
            .await
            .expect("list after clear");
        let item = list.flags.iter().find(|flag| flag.key == flag_key).unwrap();
        assert!(item.org_overrides.is_empty());
    }

    #[tokio::test]
    async fn metadata_edit_round_trip_and_access_control() {
        let Some((state, admin_id, operator_id, _target_id)) =
            setup("admin_feature_flags_metadata").await
        else {
            eprintln!("skipping admin feature flag metadata test: no local MongoDB available");
            return;
        };
        let admin = test_auth_user(&admin_id);
        let operator = test_auth_user(&operator_id);
        let flag_key = "example_ui".to_string();

        // Before any edit, the list serves the code-declared description with
        // no owner.
        let Json(list) = list_feature_flags(State(state.clone()), admin.clone())
            .await
            .expect("list flags");
        let item = list.flags.iter().find(|flag| flag.key == flag_key).unwrap();
        assert_eq!(item.description, "Test-only placeholder flag.");
        assert_eq!(item.code_description, "Test-only placeholder flag.");
        assert!(item.custom_description.is_none());
        assert!(item.owner.is_none());
        assert!(item.metadata_updated_at.is_none());

        let Json(saved) = update_feature_flag_metadata(
            State(state.clone()),
            admin.clone(),
            Path(flag_key.clone()),
            Json(UpdateFeatureFlagMetadataRequest {
                description: Some("Gates the redesigned panel.".to_string()),
                owner: Some("Platform team".to_string()),
            }),
        )
        .await
        .expect("write metadata");
        assert_eq!(saved.description, "Gates the redesigned panel.");
        assert_eq!(saved.code_description, "Test-only placeholder flag.");
        assert_eq!(saved.owner.as_deref(), Some("Platform team"));
        assert_eq!(
            saved.metadata_updated_by.as_deref(),
            Some(admin_id.as_str())
        );

        // The list now serves the admin description while still exposing the
        // code fallback, so the editor can offer a reset.
        let Json(list) = list_feature_flags(State(state.clone()), operator.clone())
            .await
            .expect("operator list");
        let item = list.flags.iter().find(|flag| flag.key == flag_key).unwrap();
        assert_eq!(item.description, "Gates the redesigned panel.");
        assert_eq!(item.code_description, "Test-only placeholder flag.");
        assert_eq!(
            item.custom_description.as_deref(),
            Some("Gates the redesigned panel.")
        );
        assert_eq!(item.owner.as_deref(), Some("Platform team"));

        // Operators may read but not write.
        let forbidden = update_feature_flag_metadata(
            State(state.clone()),
            operator,
            Path(flag_key.clone()),
            Json(UpdateFeatureFlagMetadataRequest {
                description: Some("nope".to_string()),
                owner: None,
            }),
        )
        .await
        .expect_err("operator metadata write is forbidden");
        assert!(matches!(forbidden, AppError::Forbidden(_)));

        // Clearing both fields falls back to the code description.
        let Json(cleared) = update_feature_flag_metadata(
            State(state.clone()),
            admin.clone(),
            Path(flag_key.clone()),
            Json(UpdateFeatureFlagMetadataRequest {
                description: None,
                owner: Some("   ".to_string()),
            }),
        )
        .await
        .expect("clear metadata");
        assert_eq!(cleared.description, "Test-only placeholder flag.");
        assert!(cleared.custom_description.is_none());
        assert!(cleared.owner.is_none());
        assert!(cleared.metadata_updated_at.is_none());

        // Unknown keys are rejected rather than creating orphan rows.
        let unknown = update_feature_flag_metadata(
            State(state),
            admin,
            Path("does-not-exist".to_string()),
            Json(UpdateFeatureFlagMetadataRequest {
                description: Some("x".to_string()),
                owner: None,
            }),
        )
        .await
        .expect_err("unknown flag rejected");
        assert!(matches!(unknown, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn admin_operator_read_write_split_is_enforced() {
        let Some((state, admin_id, operator_id, _target_id)) =
            setup("admin_feature_flags_access_split").await
        else {
            eprintln!("skipping admin feature flag access test: no local MongoDB available");
            return;
        };
        let flag_key = "example_ui".to_string();
        let operator = test_auth_user(&operator_id);
        let admin = test_auth_user(&admin_id);

        let _ = list_feature_flags(State(state.clone()), operator.clone())
            .await
            .expect("operator GET should succeed");

        let operator_put = set_feature_flag(
            State(state.clone()),
            operator.clone(),
            Path(flag_key.clone()),
            Json(SetAdminFeatureFlagRequest {
                target_kind: AdminFlagTargetKind::Global,
                target_key: None,
                enabled: true,
            }),
        )
        .await
        .expect_err("operator PUT should be forbidden");
        assert!(matches!(operator_put, AppError::Forbidden(_)));

        let operator_delete = clear_feature_flag(
            State(state.clone()),
            operator,
            Path(flag_key.clone()),
            Query(ClearAdminFeatureFlagQuery {
                target_kind: AdminFlagTargetKind::Global,
                target_key: None,
            }),
        )
        .await
        .err()
        .expect("operator DELETE should be forbidden");
        assert!(matches!(operator_delete, AppError::Forbidden(_)));

        let _ = list_feature_flags(State(state.clone()), admin.clone())
            .await
            .expect("admin GET should succeed");
        let _ = set_feature_flag(
            State(state.clone()),
            admin.clone(),
            Path(flag_key.clone()),
            Json(SetAdminFeatureFlagRequest {
                target_kind: AdminFlagTargetKind::Global,
                target_key: None,
                enabled: true,
            }),
        )
        .await
        .expect("admin PUT should succeed");
        clear_feature_flag(
            State(state),
            admin,
            Path(flag_key),
            Query(ClearAdminFeatureFlagQuery {
                target_kind: AdminFlagTargetKind::Global,
                target_key: None,
            }),
        )
        .await
        .expect("admin DELETE should succeed");
    }
    #[tokio::test]
    async fn history_is_scoped_to_flag_permissions_and_reports_creation() {
        let (state, admin, _, creator) = setup("flag_history_access").await.unwrap();
        assign_flag_role(
            &state,
            &creator,
            crate::models::role::FEATURE_FLAG_OPERATOR_ROLE_SLUG,
        )
        .await;
        create_feature_flag(
            State(state.clone()),
            test_auth_user(&creator),
            Json(CreateFeatureFlagRequest {
                key: "team:owned-history".into(),
                description: "Owned flag".into(),
                default_enabled: false,
            }),
        )
        .await
        .unwrap();
        let Json(page) = list_feature_flag_history(
            State(state.clone()),
            test_auth_user(&creator),
            Path("team:owned-history".into()),
            Query(FlagHistoryQuery { before: None }),
        )
        .await
        .unwrap();
        assert_eq!(page.origin.created_by.as_deref(), Some(creator.as_str()));
        assert_eq!(page.entries.len(), 1);
        assert!(page.entries[0].details.get("definition_id").is_none());
        assert!(matches!(
            list_feature_flag_history(
                State(state.clone()),
                test_auth_user(&creator),
                Path("example_ui".into()),
                Query(FlagHistoryQuery { before: None })
            )
            .await,
            Err(AppError::Forbidden(_))
        ));
        let Json(page) = list_feature_flag_history(
            State(state),
            test_auth_user(&admin),
            Path("team:owned-history".into()),
            Query(FlagHistoryQuery { before: None }),
        )
        .await
        .unwrap();
        assert_eq!(page.entries.len(), 1);
    }
}

#[cfg(test)]
mod sparse_metadata_request_tests {
    use super::PatchFeatureFlagMetadataRequest;
    #[test]
    fn admin_form_metadata_patch_distinguishes_omission_null_and_value() {
        let empty: PatchFeatureFlagMetadataRequest = serde_json::from_str("{}").unwrap();
        assert_eq!(empty.description, None);
        assert_eq!(empty.owner, None);
        let clear: PatchFeatureFlagMetadataRequest =
            serde_json::from_str(r#"{"description":null,"owner":"Team"}"#).unwrap();
        assert_eq!(clear.description, Some(None));
        assert_eq!(clear.owner, Some(Some("Team".into())));
        assert!(
            serde_json::from_str::<PatchFeatureFlagMetadataRequest>(r#"{"typo":true}"#).is_err()
        );
    }
    #[test]
    fn organization_patch_rejects_null_for_nonnullable_fields() {
        for body in [
            serde_json::json!({"tags":null}),
            serde_json::json!({"sunset":null}),
            serde_json::json!({"expected_tags":null}),
        ] {
            assert!(serde_json::from_value::<PatchFeatureFlagMetadataRequest>(body).is_err());
        }
        let patch: PatchFeatureFlagMetadataRequest =
            serde_json::from_value(serde_json::json!({"group":null,"sunset":false,"tags":[]}))
                .unwrap();
        assert_eq!(patch.group, Some(None));
        assert_eq!(patch.sunset, Some(false));
        assert_eq!(patch.tags, Some(vec![]));
    }
}
