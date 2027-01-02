//! External Machine resource grants. This module does not dispatch work.
//! Every admission/renewal caller must retain its transaction through job/lease
//! insertion; returning a checked snapshot and committing later is not a fence.
use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database, IndexModel,
    bson::{self, Document, doc},
    options::IndexOptions,
};
use nyxid_machine::authority::Capabilities;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::api_key_mutation_service::{map_transaction_error, transaction_result};
use crate::{
    crypto::jwt::Claims,
    errors::{AppError, AppResult},
    models::{
        api_key::{ApiKey, ApiKeyPurpose, COLLECTION_NAME as KEYS},
        consent::{COLLECTION_NAME as CONSENTS, Consent, ProtectedConsentRef},
        machine_access::{Assignment, Policy},
        machine_external_grant::{
            COLLECTION_NAME, ExternalGrantBinding, ExternalRevocationSelector, GrantStatus,
            MachineExternalGrant, MachineRestrictions,
        },
        node::{COLLECTION_NAME as NODES, Node},
        oauth_client::{COLLECTION_NAME as CLIENTS, OauthClient},
        user::{COLLECTION_NAME as USERS, User},
        user_service::{COLLECTION_NAME as SERVICES, UserService},
    },
};

pub const DEFAULT_GRANT_DAYS: i64 = 30;
const MAX_ASSIGNMENTS: usize = 100;

// A task-local, exact-owner barrier lets regressions establish a real Mongo
// snapshot before a competing production caller commits its write fence.
#[cfg(test)]
#[derive(Clone)]
pub(super) struct SourceSnapshotHook {
    database: String,
    owner: String,
    reached: std::sync::Arc<tokio::sync::Semaphore>,
    resume: std::sync::Arc<tokio::sync::Semaphore>,
    reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(test)]
tokio::task_local! {
    pub(super) static SOURCE_SNAPSHOT_HOOK: SourceSnapshotHook;
}

#[cfg(test)]
impl SourceSnapshotHook {
    pub(super) fn new(db: &Database, owner: &str) -> Self {
        Self {
            database: db.name().to_owned(),
            owner: owner.to_owned(),
            reached: std::sync::Arc::new(tokio::sync::Semaphore::new(0)),
            resume: std::sync::Arc::new(tokio::sync::Semaphore::new(0)),
            reads: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }
    pub(super) async fn wait(&self) {
        self.reached.acquire().await.unwrap().forget();
    }
    pub(super) fn release(&self) {
        self.resume.add_permits(1);
    }
    pub(super) fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
async fn source_snapshot_loaded(db: &Database, owner: &str) {
    let Some(hook) = SOURCE_SNAPSHOT_HOOK.try_with(Clone::clone).ok() else {
        return;
    };
    if hook.database != db.name() || hook.owner != owner {
        return;
    }
    if hook.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
        hook.reached.add_permits(1);
        hook.resume.acquire().await.unwrap().forget();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = MachineGrantAssignment)]
#[serde(deny_unknown_fields)]
pub struct GrantAssignment {
    #[schema(value_type = crate::api_docs::MachineCapabilities)]
    pub capabilities: Capabilities,
    pub file_roots: Vec<String>,
    #[serde(default)]
    pub service_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = MachineGrantSelection)]
#[serde(deny_unknown_fields)]
pub struct GrantSelection {
    /// Human consent only. External authority does not yet carry contexts.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub separation: Option<nyxid_machine::context::Choice>,
    #[serde(default)]
    pub legacy_warning_acknowledged: bool,
    pub assignments: BTreeMap<String, GrantAssignment>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}

/// Stable, intentionally coarse reasons safe for owner-facing projections.
/// These values never contain source identifiers, secrets, database errors, or
/// token state. A missing reason on a valid value means the live check passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = MachineValidityReason)]
#[serde(rename_all = "snake_case")]
pub enum ValidityReason {
    Missing,
    Disabled,
    Expired,
    Revoked,
    Changed,
    Ineligible,
}

/// Effective owner-facing OAuth Machine status. This describes saved authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthMachineStatus {
    OwnerUnavailable,
    ClientMissing,
    ClientDisabled,
    ClientMachineScopeMissing,
    ClientProxyScopeMissing,
    ConsentMissing,
    ConsentExpired,
    ConsentRevisionMissing,
    ConsentMachineScopeMissing,
    ConsentProxyScopeMissing,
    GrantMissing,
    GrantStale,
    GrantRevoked,
    GrantExpired,
    Valid,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppAuthorizationStatus {
    Authorized,
    PartiallyAuthorized,
    MachineReauthorizationRequired,
    ReauthorizationRequired,
    MachineUnavailable,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RequiredAction {
    Reauthorize { start: ConsentStart },
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsentStart {
    FromApplication,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct AppAuthorization {
    pub status: AppAuthorizationStatus,
    pub machine_reason: OAuthMachineStatus,
    pub required_action: Option<RequiredAction>,
}

impl From<OAuthMachineStatus> for AppAuthorization {
    fn from(machine_reason: OAuthMachineStatus) -> Self {
        use AppAuthorizationStatus::*;
        use OAuthMachineStatus::*;
        let reconnect = Some(RequiredAction::Reauthorize {
            start: ConsentStart::FromApplication,
        });
        let (status, required_action) = match machine_reason {
            Valid => (Authorized, None),
            OwnerUnavailable | ClientMissing | ClientDisabled => (Unavailable, None),
            ClientMachineScopeMissing | ClientProxyScopeMissing => (MachineUnavailable, None),
            ConsentMissing | ConsentExpired | ConsentRevisionMissing => {
                (ReauthorizationRequired, reconnect)
            }
            ConsentMachineScopeMissing | ConsentProxyScopeMissing => {
                (PartiallyAuthorized, reconnect)
            }
            GrantMissing | GrantStale | GrantRevoked | GrantExpired => {
                (MachineReauthorizationRequired, reconnect)
            }
        };
        Self {
            status,
            machine_reason,
            required_action,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidityStatus {
    pub valid: bool,
    pub reason: Option<ValidityReason>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantValidity {
    pub source: ValidityStatus,
    pub grant: ValidityStatus,
    pub combined: bool,
}

#[derive(Serialize)]
pub struct OAuthMachineServiceDisplay {
    pub label: Option<String>,
    pub deleted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
}

pub struct OAuthGrantRead {
    pub grant: Option<MachineExternalGrant>,
    pub validity: GrantValidity,
    pub status: Option<OAuthMachineStatus>,
    pub services: BTreeMap<String, OAuthMachineServiceDisplay>,
}

#[derive(Clone, PartialEq, Eq)]
pub enum SourceReference {
    ApiKey {
        api_key_id: String,
    },
    OAuth {
        oauth_client_id: String,
        consent: Option<ProtectedConsentRef>,
    },
}

impl std::fmt::Debug for SourceReference {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SourceReference { [REDACTED] }")
    }
}

fn invalid(message: &str) -> AppError {
    AppError::ValidationError(message.into())
}
fn conflict() -> AppError {
    AppError::Conflict("Machine grant or source changed; review current authority".into())
}
fn has_scope(scopes: &str, value: &str) -> bool {
    scopes.split_whitespace().any(|s| s == value)
}
fn expiry_filter() -> Document {
    doc! {"$or":[{"expires_at":bson::Bson::Null},{"expires_at":{"$gt":bson::DateTime::now()}}]}
}
fn source_epoch(row: &Document) -> AppResult<i64> {
    match row.get("machine_external_security_revision") {
        None => Ok(0),
        Some(bson::Bson::Int64(v)) if *v >= 0 => Ok(*v),
        Some(bson::Bson::Int32(v)) if *v >= 0 => Ok(i64::from(*v)),
        _ => Err(AppError::MachineAuthorityStale),
    }
}

/// Run once at startup before mounting the owner routes. Never TTL grant history.
pub async fn create_indexes(db: &Database) -> AppResult<()> {
    let indexes = [
        IndexModel::builder()
            .keys(doc! {"user_id":1,"binding.oauth_client_id":1})
            .options(
                IndexOptions::builder()
                    .name("active_oauth_machine_grant".to_string())
                    .unique(true)
                    .partial_filter_expression(doc! {"status":"active","binding.kind":"oauth"})
                    .build(),
            )
            .build(),
        IndexModel::builder()
            .keys(doc! {"user_id":1,"binding.api_key_id":1})
            .options(
                IndexOptions::builder()
                    .name("active_key_machine_grant".to_string())
                    .unique(true)
                    .partial_filter_expression(doc! {"status":"active","binding.kind":"api_key"})
                    .build(),
            )
            .build(),
        IndexModel::builder()
            .keys(doc! {"binding.oauth_client_id":1,"status":1,"_id":1})
            .build(),
        IndexModel::builder()
            .keys(doc! {"user_id":1,"status":1,"_id":1})
            .build(),
        IndexModel::builder()
            .keys(doc! {"user_id":1,"created_at":-1,"_id":-1})
            .options(
                IndexOptions::builder()
                    .name("owner_machine_grant_pages".to_string())
                    .build(),
            )
            .build(),
        IndexModel::builder()
            .keys(doc! {"status":1,"expires_at":1,"_id":1})
            .build(),
        IndexModel::builder()
            .keys(doc! {"status":1,"_id":1})
            .build(),
    ];
    db.collection::<Document>(COLLECTION_NAME)
        .create_indexes(indexes)
        .await?;
    db.collection::<Document>(crate::models::api_key_credential::COLLECTION_NAME)
        .create_index(IndexModel::builder()
            .keys(doc! {"is_active":1,"revoked_at":1,"machine_external_expiry_enqueued_at":1,"expires_at":1,"_id":1})
            .build())
        .await?;
    db.collection::<Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"credential_api_key_id":1})
                .options(
                    IndexOptions::builder()
                        .name("machine_source_conversation_key".to_string())
                        .build(),
                )
                .build(),
        )
        .await?;
    Ok(())
}

// These are lexical bounds only. The signed protocol and Node must canonicalize
// the path and enforce symlink/TOCTOU safety on the remote filesystem.
fn normalized_root(root: &str) -> bool {
    if root == "/" {
        return true;
    }
    root.starts_with('/')
        && root.len() <= 4096
        && !root.contains('\0')
        && !root.contains('\\')
        && (root == "/" || !root.ends_with('/'))
        && !root
            .split('/')
            .skip(1)
            .any(|part| part == "." || part == ".." || part.is_empty())
}
fn within(root: &str, ceiling: &str) -> bool {
    root == ceiling
        || ceiling == "/"
        || root
            .strip_prefix(ceiling)
            .is_some_and(|suffix| suffix.starts_with('/'))
}
fn selection_shape(selection: &GrantSelection) -> AppResult<()> {
    if selection.assignments.is_empty() || selection.assignments.len() > MAX_ASSIGNMENTS {
        return Err(invalid("Choose between one and 100 Machines"));
    }
    if selection
        .expires_at
        .is_some_and(|expiry| expiry <= Utc::now())
    {
        return Err(invalid("Grant expiry must be in the future"));
    }
    for (id, value) in &selection.assignments {
        Uuid::parse_str(id).map_err(|_| invalid("Machine IDs must be UUIDs"))?;
        let c = &value.capabilities;
        if c.browser || c.computer || c.developer_browser || !(c.shell || c.files) {
            return Err(invalid(
                "External Machine grants support shell and files only",
            ));
        }
        if value.file_roots.is_empty()
            || value.file_roots.len() > 16
            || value.file_roots.iter().any(|r| !normalized_root(r))
        {
            return Err(invalid(
                "Choose one to 16 normalized absolute workspace roots",
            ));
        }
        if value.service_ids.len() > 100
            || value
                .service_ids
                .iter()
                .any(|id| Uuid::parse_str(id).is_err())
        {
            return Err(invalid("Service IDs must be a bounded list of UUIDs"));
        }
        if !c.shell && !value.service_ids.is_empty() {
            return Err(invalid("Gateway services require shell capability"));
        }
    }
    Ok(())
}

async fn owner_in_session(
    db: &Database,
    user: &str,
    session: &mut ClientSession,
) -> AppResult<i64> {
    let row = db
        .collection::<Document>(USERS)
        .find_one(doc! {"_id":user,"is_active":true})
        .session(&mut *session)
        .await?
        .ok_or(AppError::MachineNotAllowed)?;
    let owner: User = bson::from_document(row.clone()).map_err(|_| AppError::MachineNotAllowed)?;
    if !owner.user_type.is_person() {
        return Err(AppError::MachineNotAllowed);
    }
    let epoch = source_epoch(&row)?;
    #[cfg(test)]
    source_snapshot_loaded(db, user).await;
    touch_source(db, USERS, doc! {"_id":user,"is_active":true}, session).await?;
    Ok(epoch)
}

/// Genuine write, not a no-op: creates conflicts with source mutation/removal.
async fn touch_source(
    db: &Database,
    collection: &str,
    filter: Document,
    session: &mut ClientSession,
) -> AppResult<()> {
    let result = db
        .collection::<Document>(collection)
        .update_one(filter, doc! {"$inc":{"machine_external_fence":1_i64}})
        .session(session)
        .await?;
    if result.matched_count != 1 {
        return Err(AppError::MachinePermissionRevoked);
    }
    Ok(())
}

pub async fn validate_selection_in_session(
    db: &Database,
    user: &str,
    selection: &GrantSelection,
    session: &mut ClientSession,
) -> AppResult<()> {
    require_legacy_consent(selection)?;
    validate_existing_selection_in_session(db, user, selection, session).await
}

fn require_legacy_consent(selection: &GrantSelection) -> AppResult<()> {
    match selection.separation {
        Some(nyxid_machine::context::Choice::SharedLegacy)
            if selection.legacy_warning_acknowledged =>
        {
            Ok(())
        }
        Some(
            nyxid_machine::context::Choice::Automatic
            | nyxid_machine::context::Choice::RequireSeparated,
        ) => Err(invalid(
            "External OAuth and API-key Machine authority does not support separated contexts. Choose shared_legacy explicitly and acknowledge the complete legacy warning, or use an assistant context on a supported node.",
        )),
        _ => Err(invalid(&format!(
            "machine_selection_required: Explicit shared_legacy consent and warning acknowledgement are required for a new external Machine grant. {}",
            nyxid_machine::context::SHARED_LEGACY_WARNING
        ))),
    }
}

/// Revalidation of already-approved authority must not demand new consent.
/// The stored mode and all live source, ACL and capability fences still apply.
async fn validate_existing_selection_in_session(
    db: &Database,
    user: &str,
    selection: &GrantSelection,
    session: &mut ClientSession,
) -> AppResult<()> {
    selection_shape(selection)?;
    owner_in_session(db, user, session).await?;
    for (id, choice) in &selection.assignments {
        let node = db
            .collection::<Node>(NODES)
            .find_one(doc! {
                "_id": id,
                "user_id": user,
                "is_active": true,
                "metadata.provisioning_source": {
                    "$nin": super::node_service::HOSTED_MACHINE_PROVISIONING_SOURCES.as_slice()
                },
            })
            .session(&mut *session)
            .await?
            .ok_or(AppError::MachineNotAllowed)?;
        let profile = node
            .machine
            .as_ref()
            .ok_or(AppError::MachineCapabilityDisabled)?;
        if !profile.enabled() || !choice.capabilities.subset_of(Capabilities::legacy(profile)) {
            return Err(AppError::MachineCapabilityDisabled);
        }
        if choice.file_roots.iter().any(|r| {
            !profile
                .roots
                .iter()
                .any(|c| normalized_root(c) && within(r, c))
        }) {
            return Err(AppError::MachinePathOutsideRoots);
        }
        // Serialize approval with ownership/capability changes as well.
        touch_source(
            db,
            NODES,
            doc! {"_id":id,"user_id":user,"is_active":true},
            session,
        )
        .await?;
        super::api_key_scope_service::validate_service_ids_with_session(
            db,
            user,
            &choice.service_ids,
            super::api_key_scope_service::ScopeAuthorization::ActorPermissions {
                actor_user_id: user,
            },
            session,
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
pub async fn validate_selection(
    db: &Database,
    user: &str,
    selection: &GrantSelection,
) -> AppResult<()> {
    let mut session = db.client().start_session().await?;
    session.start_transaction().await?;
    let result = validate_selection_in_session(db, user, selection, &mut session).await;
    session.abort_transaction().await?;
    result
}

fn key_eligible(key: &ApiKey, user: &str) -> bool {
    key.user_id == user
        && key.is_active
        && key.purpose == ApiKeyPurpose::General
        && key.expires_at.is_none_or(|x| x > Utc::now())
        && crate::mw::auth::scope_allows_rest_proxy(&key.scopes)
        && key.assistant_agent_owner_id.is_none()
        && key.assistant_group_id.is_none()
}

async fn load_key(
    db: &Database,
    user: &str,
    id: &str,
    session: &mut ClientSession,
) -> AppResult<ApiKey> {
    let key = db
        .collection::<ApiKey>(KEYS)
        .find_one(doc! {"_id":id,"user_id":user})
        .session(&mut *session)
        .await?
        .ok_or(AppError::MachineNotAllowed)?;
    if !key_eligible(&key, user)
        || !super::key_service::client_keys::allowed(db, &key, Some(&mut *session)).await?
    {
        return Err(AppError::MachineNotAllowed);
    }
    if key_has_chat_binding(db, id, session).await? {
        return Err(AppError::MachineNotAllowed);
    }
    Ok(key)
}

async fn key_has_chat_binding(
    db: &Database,
    id: &str,
    session: &mut ClientSession,
) -> AppResult<bool> {
    // Durable chat binding is authoritative, never a product/display label.
    for (collection, field) in [
        (
            crate::models::assistant_agent_credential::COLLECTION_NAME,
            "api_key_id",
        ),
        (
            crate::models::assistant_conversation::COLLECTION_NAME,
            "credential_api_key_id",
        ),
    ] {
        if db
            .collection::<Document>(collection)
            .find_one(doc! {field:id})
            .projection(doc! {"_id":1})
            .session(&mut *session)
            .await?
            .is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn key_selection(
    db: &Database,
    key: &ApiKey,
    selection: &GrantSelection,
    session: &mut ClientSession,
) -> AppResult<()> {
    for (node, choice) in &selection.assignments {
        if !key.allow_all_nodes && !key.allowed_node_ids.contains(node) {
            return Err(AppError::MachineNotAllowed);
        }
        for service in &choice.service_ids {
            if key.allow_all_services || key.allowed_service_ids.contains(service) {
                continue;
            }
            let automatic = if key.allow_auto_connected_services {
                db.collection::<UserService>(SERVICES).find_one(doc! {"_id":service,"user_id":&key.user_id,"is_active":true,"deleted_at":bson::Bson::Null,"$or":[{"source":"auto_provision"},{"credential_binding":"platform"}]}).session(&mut *session).await?.is_some()
            } else {
                false
            };
            if !automatic {
                return Err(AppError::MachineNotAllowed);
            }
        }
    }
    Ok(())
}

fn build_grant(
    user: &str,
    binding: ExternalGrantBinding,
    selection: &GrantSelection,
    user_epoch: i64,
    client_epoch: Option<i64>,
) -> MachineExternalGrant {
    let now = Utc::now();
    let mut policy = Policy::default();
    let mut restrictions = BTreeMap::new();
    for (node, choice) in &selection.assignments {
        policy.assignments.insert(
            node.clone(),
            Assignment {
                capabilities: choice.capabilities,
                mode: "shared_legacy".into(),
                revision: 1,
                legacy: false,
                saved_login_ids: Some(Vec::new()),
            },
        );
        restrictions.insert(
            node.clone(),
            MachineRestrictions {
                file_roots: choice
                    .file_roots
                    .iter()
                    .cloned()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                service_ids: choice
                    .service_ids
                    .iter()
                    .cloned()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
            },
        );
    }
    MachineExternalGrant {
        id: Uuid::new_v4().to_string(),
        user_id: user.into(),
        binding,
        policy,
        restrictions,
        revision: 1,
        status: GrantStatus::Active,
        admission_fence: 0,
        user_security_revision: user_epoch,
        client_security_revision: client_epoch,
        expires_at: selection
            .expires_at
            .unwrap_or(now + Duration::days(DEFAULT_GRANT_DAYS)),
        created_at: now,
        updated_at: now,
        revoked_at: None,
        revoked_reason: None,
    }
}

fn grant_audit_intent(
    user: &str,
    row: &MachineExternalGrant,
    event_type: &str,
) -> AppResult<crate::models::security_effect_intent::SecurityEffectIntent> {
    use super::audit_service::{
        AuditActor,
        required::{self, TextField},
    };
    let actor = AuditActor {
        user_id: user.to_owned(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    };
    required::intent_preserving_actor(
        &actor,
        event_type,
        Some(serde_json::json!({
            "grant_id": required::text(TextField::Identifier, &row.id),
            "revision": row.revision,
        })),
    )
}

fn grant_invalidated_intent(
    row: &GrantInvalidationSnapshot,
    revision: i64,
    reason: &str,
) -> AppResult<crate::models::security_effect_intent::SecurityEffectIntent> {
    use super::audit_service::required::{self, TextField};
    required::intent(
        None,
        "machine_external_grant_invalidated",
        Some(serde_json::json!({
            "grant_id": required::text(TextField::Identifier, &row.id),
            "owner_user_id": required::text(TextField::Identifier, &row.user_id),
            "revision": revision,
            "reason": required::text(TextField::Identifier, reason),
        })),
    )
}

pub async fn approve_api_key(
    db: &Database,
    user: &str,
    key_id: &str,
    expected_state_version: i64,
    selection: &GrantSelection,
) -> AppResult<MachineExternalGrant> {
    let mut session = db.client().start_session().await?;
    let db = db.clone();
    let user = user.to_owned();
    let key_id = key_id.to_owned();
    let selection = selection.clone();
    session.start_transaction().write_concern(mongodb::options::WriteConcern::majority()).and_run2(async move |session| {
        let (db,user,key_id,selection)=(&db,user.as_str(),key_id.as_str(),&selection);
        transaction_result(async {
            validate_selection_in_session(db,user,selection,session).await?;
            let key = load_key(db,user,key_id,session).await?;
            if key.state_version != expected_state_version { return Err(conflict()); }
            key_selection(db,&key,selection,session).await?;
            super::api_key_mutation_service::approve_machine_grant_source_in_session(
                db,user,key_id,expected_state_version,session).await?;
            let mut intents = Vec::new();
            let existing = principal_filter(user,"api_key","binding.api_key_id",key_id);
            if let Some(existing) = db.collection::<MachineExternalGrant>(COLLECTION_NAME).find_one(existing).session(&mut *session).await? {
                if existing.expires_at > Utc::now() { return Err(conflict()); }
                invalidate_collect(db,doc! {"_id":&existing.id,"status":"active","revision":existing.revision},"grant_expired",session,Some(&mut intents)).await?;
            }
            let epoch = owner_in_session(db,user,session).await?;
            let row = build_grant(user,ExternalGrantBinding::ApiKey {api_key_id:key_id.into(),api_key_state_version_at_approval:expected_state_version},selection,epoch,None);
            db.collection::<MachineExternalGrant>(COLLECTION_NAME).insert_one(&row).session(&mut *session).await?;
            intents.push(grant_audit_intent(user, &row, "machine_external_grant_changed")?);
            super::security_effect_service::enqueue_in_session(db, session, &intents).await?;
            Ok(row)
        }.await)
    }).await.map_err(map_transaction_error)
}

fn principal_filter(user: &str, kind: &str, field: &str, id: &str) -> Document {
    let mut filter = doc! {"user_id":user,"binding.kind":kind,"status":"active"};
    filter.insert(field, id);
    filter
}

/// Called only after the signed one-time consent request was consumed, and the
/// new Consent revision written, in this SAME transaction.
pub async fn approve_oauth_in_session(
    db: &Database,
    user: &str,
    client: &str,
    consent: &Consent,
    selection: &GrantSelection,
    session: &mut ClientSession,
) -> AppResult<MachineExternalGrant> {
    let reference = ProtectedConsentRef {
        consent_id: consent.id.clone(),
        consent_revision: consent
            .revision
            .clone()
            .filter(|v| !v.is_empty())
            .ok_or(AppError::MachinePermissionRevoked)?,
    };
    validate_selection_in_session(db, user, selection, session).await?;
    let client_epoch = validate_oauth_source(db, user, client, &reference, session).await?;
    consent_selection(consent, selection)?;
    // A new contract requires a newly approved consent revision. Even trusted
    // service callers cannot attach a replacement grant to an old token era.
    if db.collection::<Document>(COLLECTION_NAME).find_one(doc! {
        "user_id":user,"binding.kind":"oauth","binding.oauth_client_id":client,
        "binding.consent_id":&reference.consent_id,"binding.consent_revision":&reference.consent_revision
    }).projection(doc! {"_id":1}).session(&mut *session).await?.is_some() {
        return Err(conflict());
    }
    let mut intents = Vec::new();
    invalidate_collect(
        db,
        principal_filter(user, "oauth", "binding.oauth_client_id", client),
        "consent_reapproved",
        session,
        Some(&mut intents),
    )
    .await?;
    let user_epoch = owner_in_session(db, user, session).await?;
    let row = build_grant(
        user,
        ExternalGrantBinding::OAuth {
            oauth_client_id: client.into(),
            consent_id: reference.consent_id,
            consent_revision: reference.consent_revision,
        },
        selection,
        user_epoch,
        Some(client_epoch),
    );
    db.collection::<MachineExternalGrant>(COLLECTION_NAME)
        .insert_one(&row)
        .session(&mut *session)
        .await?;
    intents.push(grant_audit_intent(
        user,
        &row,
        "machine_external_grant_changed",
    )?);
    super::security_effect_service::enqueue_in_session(db, session, &intents).await?;
    Ok(row)
}

fn consent_selection(consent: &Consent, selection: &GrantSelection) -> AppResult<()> {
    for choice in selection.assignments.values() {
        if !consent.allow_all_services
            && choice.service_ids.iter().any(|id| {
                consent
                    .allowed_service_ids
                    .as_ref()
                    .is_none_or(|ids| !ids.contains(id))
            })
        {
            return Err(AppError::MachineNotAllowed);
        }
    }
    Ok(())
}

/// Capture the live source epochs while serializing a prepared consent request
/// with owner/client security changes. The caller saves the request in this same
/// transaction; approval must compare both captured epochs before granting.
pub(crate) async fn prepare_oauth_source_in_session(
    db: &Database,
    user: &str,
    client: &str,
    session: &mut ClientSession,
) -> AppResult<(i64, i64)> {
    let user_epoch = owner_in_session(db, user, session).await?;
    let client_epoch = oauth_client_in_session(db, client, session).await?;
    Ok((user_epoch, client_epoch))
}

async fn oauth_client_in_session(
    db: &Database,
    client: &str,
    session: &mut ClientSession,
) -> AppResult<i64> {
    let client_row = db
        .collection::<Document>(CLIENTS)
        .find_one(doc! {"_id":client,"is_active":true})
        .session(&mut *session)
        .await?
        .ok_or(AppError::MachinePermissionRevoked)?;
    let source: OauthClient =
        bson::from_document(client_row.clone()).map_err(|_| AppError::MachineNotAllowed)?;
    if !has_scope(&source.allowed_scopes, "machine")
        || !crate::mw::auth::scope_allows_rest_proxy(&source.allowed_scopes)
    {
        return Err(AppError::MachinePermissionRevoked);
    }
    touch_source(db, CLIENTS, doc! {"_id":client,"is_active":true}, session).await?;
    source_epoch(&client_row)
}

async fn validate_oauth_source(
    db: &Database,
    user: &str,
    client: &str,
    reference: &ProtectedConsentRef,
    session: &mut ClientSession,
) -> AppResult<i64> {
    if reference.consent_id.is_empty() || reference.consent_revision.is_empty() {
        return Err(AppError::MachinePermissionRevoked);
    }
    let client_epoch = oauth_client_in_session(db, client, session).await?;
    let consent = db.collection::<Consent>(CONSENTS).find_one(doc! {"_id":&reference.consent_id,"user_id":user,"client_id":client,"revision":&reference.consent_revision}).session(&mut *session).await?.ok_or(AppError::MachinePermissionRevoked)?;
    if !has_scope(&consent.scopes, "machine")
        || !crate::mw::auth::scope_allows_rest_proxy(&consent.scopes)
        || consent.expires_at.is_some_and(|x| x <= Utc::now())
    {
        return Err(AppError::MachinePermissionRevoked);
    }
    let mut filter = super::consent_service::version_filter(&consent);
    filter.extend(expiry_filter());
    // issuance_fence is intentionally excluded from consent fingerprints.
    let updated = db
        .collection::<Consent>(CONSENTS)
        .update_one(
            filter,
            doc! {"$set":{"issuance_fence":Uuid::new_v4().to_string()}},
        )
        .session(&mut *session)
        .await?;
    if updated.matched_count != 1 {
        return Err(AppError::MachinePermissionRevoked);
    }
    Ok(client_epoch)
}

/// Only the execution version captured before the mutation is cancelled. A
/// source-wide selector would also match a later explicit reauthorization when
/// an old outbox receipt is replayed; source_fence is a dedupe value, not a
/// predicate compared by the current external consumer.
async fn enqueue_grant_revision_in_session(
    db: &Database,
    user: &str,
    grant_id: &str,
    through_revision: i64,
    admission_fence: i64,
    reason: &str,
    session: &mut ClientSession,
) -> AppResult<()> {
    if through_revision < 1 || admission_fence < 1 {
        return Err(AppError::MachineAuthorityStale);
    }
    super::machine_external_service::enqueue_external_in_session(
        db,
        &ExternalRevocationSelector::Grant {
            user_id: user.to_owned(),
            grant_id: grant_id.to_owned(),
            through_revision,
        },
        admission_fence,
        reason,
        session,
    )
    .await
}

#[derive(Deserialize)]
struct GrantInvalidationSnapshot {
    #[serde(rename = "_id")]
    id: String,
    user_id: String,
    revision: i64,
    #[serde(default)]
    admission_fence: i64,
}

async fn invalidate_collect(
    db: &Database,
    mut filter: Document,
    reason: &str,
    session: &mut ClientSession,
    mut intents: Option<&mut Vec<crate::models::security_effect_intent::SecurityEffectIntent>>,
) -> AppResult<u64> {
    filter.insert("status", "active");
    let mut cursor = db
        .collection::<GrantInvalidationSnapshot>(COLLECTION_NAME)
        .find(filter)
        .projection(doc! {"_id":1,"user_id":1,"revision":1,"admission_fence":1})
        .session(&mut *session)
        .await?;
    let rows: Vec<GrantInvalidationSnapshot> = cursor.stream(&mut *session).try_collect().await?;
    let now = bson::DateTime::now();
    for row in &rows {
        let revision = row
            .revision
            .checked_add(1)
            .ok_or(AppError::MachineAuthorityStale)?;
        let fence = row
            .admission_fence
            .checked_add(1)
            .ok_or(AppError::MachineAuthorityStale)?;
        let changed = db.collection::<Document>(COLLECTION_NAME).update_one(
            doc! {"_id":&row.id,"user_id":&row.user_id,"status":"active","revision":row.revision},
            doc! {"$set":{"status":"revoked","revoked_at":now,"updated_at":now,"revoked_reason":reason,"revision":revision,"admission_fence":fence}},
        ).session(&mut *session).await?;
        if changed.matched_count != 1 {
            return Err(conflict());
        }
        enqueue_grant_revision_in_session(
            db,
            &row.user_id,
            &row.id,
            row.revision,
            fence,
            reason,
            session,
        )
        .await?;
        if let Some(out) = intents.as_deref_mut() {
            out.push(grant_invalidated_intent(row, revision, reason)?);
        }
    }
    Ok(rows.len() as u64)
}

async fn invalidate_and_audit(
    db: &Database,
    filter: Document,
    reason: &str,
    session: &mut ClientSession,
) -> AppResult<u64> {
    let mut intents = Vec::new();
    let count = invalidate_collect(db, filter, reason, session, Some(&mut intents)).await?;
    super::security_effect_service::enqueue_in_session(db, session, &intents).await?;
    Ok(count)
}
pub async fn invalidate_api_key_in_session(
    db: &Database,
    user: &str,
    key: &str,
    reason: &str,
    session: &mut ClientSession,
) -> AppResult<u64> {
    invalidate_and_audit(
        db,
        principal_filter(user, "api_key", "binding.api_key_id", key),
        reason,
        session,
    )
    .await
}
pub(super) async fn has_active_oauth_in_session(
    db: &Database,
    user: &str,
    client: &str,
    session: &mut ClientSession,
) -> AppResult<bool> {
    let mut filter = principal_filter(user, "oauth", "binding.oauth_client_id", client);
    filter.insert("expires_at", doc! {"$gt":bson::DateTime::now()});
    Ok(db
        .collection::<Document>(COLLECTION_NAME)
        .find_one(filter)
        .projection(doc! {"_id":1})
        .session(&mut *session)
        .await?
        .is_some())
}

pub async fn invalidate_oauth_in_session(
    db: &Database,
    user: &str,
    client: &str,
    reason: &str,
    session: &mut ClientSession,
) -> AppResult<u64> {
    invalidate_and_audit(
        db,
        principal_filter(user, "oauth", "binding.oauth_client_id", client),
        reason,
        session,
    )
    .await
}

async fn invalidate_bounded(
    db: &Database,
    mut filter: Document,
    reason: &str,
    limit: i64,
    session: &mut ClientSession,
) -> AppResult<u64> {
    filter.insert("status", "active");
    let mut cursor = db
        .collection::<Document>(COLLECTION_NAME)
        .find(filter)
        .projection(doc! {"_id":1})
        .sort(doc! {"_id":1})
        .limit(limit.clamp(1, 1000))
        .session(&mut *session)
        .await?;
    let mut ids = Vec::new();
    while let Some(row) = cursor.next(&mut *session).await.transpose()? {
        ids.push(
            row.get_str("_id")
                .map_err(|_| AppError::MachineAuthorityStale)?
                .to_string(),
        );
    }
    if ids.is_empty() {
        return Ok(0);
    }
    invalidate_and_audit(
        db,
        doc! {"_id":{"$in":ids},"status":"active"},
        reason,
        session,
    )
    .await
}
/// Call after the client source security epoch increment in the SAME transaction.
/// Repeat bounded batches outside that mutation for cancellation convergence.
pub async fn invalidate_client_in_session(
    db: &Database,
    client: &str,
    reason: &str,
    limit: i64,
    session: &mut ClientSession,
) -> AppResult<u64> {
    let source = db
        .collection::<Document>(CLIENTS)
        .find_one(doc! {"_id":client})
        .session(&mut *session)
        .await?
        .ok_or(AppError::MachinePermissionRevoked)?;
    let epoch = source_epoch(&source)?;
    invalidate_bounded(
        db,
        doc! {"binding.kind":"oauth","binding.oauth_client_id":client,"client_security_revision":{"$lt":epoch}},
        reason,
        limit,
        session,
    )
    .await
}
pub async fn invalidate_user_in_session(
    db: &Database,
    user: &str,
    reason: &str,
    limit: i64,
    session: &mut ClientSession,
) -> AppResult<u64> {
    let source = db
        .collection::<Document>(USERS)
        .find_one(doc! {"_id":user})
        .session(&mut *session)
        .await?
        .ok_or(AppError::MachinePermissionRevoked)?;
    let epoch = source_epoch(&source)?;
    invalidate_bounded(
        db,
        doc! {"user_id":user,"user_security_revision":{"$lt":epoch}},
        reason,
        limit,
        session,
    )
    .await
}

/// A bounded pass over active grants, including grants beyond a source
/// mutation's inline batch. The source epoch/revision remains the authority;
/// the cursor is only progress and can safely restart after a crash.
pub struct SourceSweepBatch {
    #[cfg(test)]
    pub examined: u64,
    #[cfg(test)]
    pub invalidated: u64,
    /// Continue the same pass after this ID; None means restart on the next pass.
    pub next_after: Option<String>,
}

/// Invoke from Machine maintenance, never from ordinary auth/proxy traffic.
/// Each invalid source/grant and its exact cancellation receipt commit in the
/// same transaction. Live admission already refuses expiry or epoch drift even
/// before this bounded pass reaches the row. Transient database errors abort
/// the batch; they must not be mistaken for a revoked source.
pub async fn sweep_invalid_sources(
    db: &Database,
    after_grant_id: Option<&str>,
    limit: i64,
) -> AppResult<SourceSweepBatch> {
    let db = db.clone();
    let after = after_grant_id.map(str::to_owned);
    let limit = limit.clamp(1, 1000);
    let mut session = db.client().start_session().await?;
    session.start_transaction().write_concern(mongodb::options::WriteConcern::majority()).and_run2(async move |session| {
        transaction_result(async {
            let mut filter = doc! {"status":"active"};
            if let Some(after) = &after {
                filter.insert("_id", doc! {"$gt":after});
            }
            let mut cursor = db.collection::<MachineExternalGrant>(COLLECTION_NAME)
                .find(filter).sort(doc! {"_id":1}).limit(limit)
                .session(&mut *session).await?;
            let grants: Vec<MachineExternalGrant> = crate::db::read_documents(&mut cursor, session).await?;
            let mut _invalidated = 0;
            let mut intents = Vec::new();
            for grant in &grants {
                match validate_grant_source(&db, grant, session).await {
                    Ok(()) => {}
                    Err(AppError::MachinePermissionRevoked | AppError::MachineNotAllowed | AppError::MachineAuthorityStale) => {
                        let reason = if grant.expires_at <= Utc::now() {"grant_expired"} else {"source_invalid"};
                        _invalidated += invalidate_collect(&db,
                            doc! {"_id":&grant.id,"user_id":&grant.user_id,"revision":grant.revision},
                            reason, session, Some(&mut intents)).await?;
                    }
                    Err(error) => return Err(error),
                }
            }
            super::security_effect_service::enqueue_in_session(&db, session, &intents).await?;
            Ok(SourceSweepBatch {
                #[cfg(test)] examined: grants.len() as u64,
                #[cfg(test)] invalidated: _invalidated,
                next_after: if grants.len() == limit as usize {grants.last().map(|g|g.id.clone())} else {None},
            })
        }.await)
    }).await.map_err(map_transaction_error)
}

pub async fn get_active_for_key(
    db: &Database,
    user: &str,
    key: &str,
) -> AppResult<Option<MachineExternalGrant>> {
    Ok(db
        .collection(COLLECTION_NAME)
        .find_one(principal_filter(user, "api_key", "binding.api_key_id", key))
        .await?)
}
pub async fn get_active_for_oauth(
    db: &Database,
    user: &str,
    client: &str,
) -> AppResult<Option<MachineExternalGrant>> {
    Ok(db
        .collection(COLLECTION_NAME)
        .find_one(principal_filter(
            user,
            "oauth",
            "binding.oauth_client_id",
            client,
        ))
        .await?)
}

/// Owner edits preserve ID; reauthorization after revoke always creates a new ID.
/// Key HTTP editors use edit_api_key to bind the browser's source CAS as well.
pub async fn edit(
    db: &Database,
    user: &str,
    id: &str,
    expected_revision: i64,
    selection: &GrantSelection,
) -> AppResult<MachineExternalGrant> {
    edit_inner(db, user, id, expected_revision, None, selection).await
}
pub async fn edit_api_key(
    db: &Database,
    user: &str,
    id: &str,
    expected_revision: i64,
    expected_key_version: i64,
    selection: &GrantSelection,
) -> AppResult<MachineExternalGrant> {
    edit_inner(
        db,
        user,
        id,
        expected_revision,
        Some(expected_key_version),
        selection,
    )
    .await
}
async fn edit_inner(
    db: &Database,
    user: &str,
    id: &str,
    expected_revision: i64,
    key_version: Option<i64>,
    selection: &GrantSelection,
) -> AppResult<MachineExternalGrant> {
    let mut session = db.client().start_session().await?;
    let db = db.clone();
    let user = user.to_owned();
    let id = id.to_owned();
    let selection = selection.clone();
    session.start_transaction().write_concern(mongodb::options::WriteConcern::majority()).and_run2(async move |session| {
        let (db,user,id,selection)=(&db,user.as_str(),id.as_str(),&selection);transaction_result(async {
        let old=db.collection::<MachineExternalGrant>(COLLECTION_NAME).find_one(doc! {"_id":id,"user_id":user,"status":"active","revision":expected_revision}).session(&mut *session).await?.ok_or_else(conflict)?;
        if old.expires_at<=Utc::now() { return Err(AppError::MachinePermissionRevoked); }
        validate_selection_in_session(db,user,selection,session).await?;
        validate_grant_source(db,&old,session).await?;
        match &old.binding {
            ExternalGrantBinding::ApiKey{api_key_id,..} => {
                let key=load_key(db,user,api_key_id,session).await?;
                if key_version.is_some_and(|v| v!=key.state_version) {return Err(conflict());}
                key_selection(db,&key,selection,session).await?;
            }
            ExternalGrantBinding::OAuth{consent_id,..} => {
                if key_version.is_some() {return Err(AppError::MachineNotAllowed);}
                let consent=db.collection::<Consent>(CONSENTS).find_one(doc! {"_id":consent_id}).session(&mut *session).await?.ok_or(AppError::MachinePermissionRevoked)?;
                consent_selection(&consent,selection)?;
            }
        }
        let next_revision=old.revision.checked_add(1).ok_or(AppError::MachineAuthorityStale)?;
        let policy_revision=old.policy.revision.checked_add(1).ok_or(AppError::MachineAuthorityStale)?;
        let mut row=build_grant(user,old.binding.clone(),selection,old.user_security_revision,old.client_security_revision);
        row.id=old.id.clone();row.created_at=old.created_at;row.revision=next_revision;row.admission_fence=old.admission_fence.checked_add(1).ok_or(AppError::MachineAuthorityStale)?;
        row.expires_at=selection.expires_at.unwrap_or(old.expires_at);
        row.policy.revision=policy_revision;
        for (node,assignment) in &mut row.policy.assignments {
            assignment.revision=old.policy.assignments.get(node).filter(|previous| previous.capabilities==assignment.capabilities && old.restrictions.get(node)==row.restrictions.get(node)).map_or(policy_revision,|previous|previous.revision);
        }
        let changed=db.collection::<MachineExternalGrant>(COLLECTION_NAME).replace_one(doc! {"_id":id,"user_id":user,"status":"active","revision":expected_revision},&row).session(&mut *session).await?;
        if changed.matched_count!=1 {return Err(conflict());}
        enqueue_grant_revision_in_session(db,user,id,old.revision,row.admission_fence,"grant_changed",session).await?;
        let intent = grant_audit_intent(user, &row, "machine_external_grant_changed")?;
        super::security_effect_service::enqueue_in_session(db, session, &[intent]).await?;
        Ok(row)
    }.await)}).await.map_err(map_transaction_error)
}

pub async fn revoke(
    db: &Database,
    user: &str,
    id: &str,
    expected_revision: i64,
) -> AppResult<MachineExternalGrant> {
    let mut session = db.client().start_session().await?;
    let db = db.clone();
    let user = user.to_owned();
    let id = id.to_owned();
    session.start_transaction().write_concern(mongodb::options::WriteConcern::majority()).and_run2(async move |session| {
        let (db,user,id)=(&db,user.as_str(),id.as_str());transaction_result(async {
        owner_in_session(db,user,session).await?;
        let filter=doc! {"_id":id,"user_id":user,"status":"active","revision":expected_revision};
        if invalidate_collect(db,filter,"owner_revoked",session,None).await?!=1 {return Err(conflict());}
        let row = db.collection::<MachineExternalGrant>(COLLECTION_NAME).find_one(doc! {"_id":id,"user_id":user}).session(&mut *session).await?.ok_or_else(conflict)?;
        let intent = grant_audit_intent(user, &row, "machine_external_grant_revoked")?;
        super::security_effect_service::enqueue_in_session(db, session, &[intent]).await?;
        Ok(row)
    }.await)}).await.map_err(map_transaction_error)
}

async fn validate_grant_source(
    db: &Database,
    grant: &MachineExternalGrant,
    session: &mut ClientSession,
) -> AppResult<()> {
    if grant.status != GrantStatus::Active || grant.expires_at <= Utc::now() {
        return Err(AppError::MachinePermissionRevoked);
    }
    if owner_in_session(db, &grant.user_id, session).await? != grant.user_security_revision {
        return Err(AppError::MachinePermissionRevoked);
    }
    match &grant.binding {
        ExternalGrantBinding::ApiKey { api_key_id, .. } => {
            load_key(db, &grant.user_id, api_key_id, session).await?;
            let mut filter = doc! {"_id":api_key_id,"user_id":&grant.user_id,"is_active":true};
            filter.extend(expiry_filter());
            touch_source(db, KEYS, filter, session).await?;
        }
        ExternalGrantBinding::OAuth {
            oauth_client_id,
            consent_id,
            consent_revision,
        } => {
            let reference = ProtectedConsentRef {
                consent_id: consent_id.clone(),
                consent_revision: consent_revision.clone(),
            };
            let epoch =
                validate_oauth_source(db, &grant.user_id, oauth_client_id, &reference, session)
                    .await?;
            if grant.client_security_revision != Some(epoch) {
                return Err(AppError::MachinePermissionRevoked);
            }
        }
    }
    Ok(())
}

/// A typed view created from already verified authentication, never Deserialize.
/// The MCP/auth adapter must verify signature, audience/resource and sender proof
/// before invoking these constructors; this module repeats live source checks.
#[derive(Clone)]
pub struct VerifiedExternalSource {
    user_id: String,
    source: Source,
    expires_at: DateTime<Utc>,
    service_ceiling: Option<Vec<String>>,
    node_ceiling: Option<Vec<String>>,
    discovery_possible: bool,
}
#[derive(Clone)]
enum Source {
    OAuth {
        client_id: String,
        consent: ProtectedConsentRef,
    },
    ApiKey {
        api_key_id: String,
        credential_id: Option<String>,
    },
}
impl VerifiedExternalSource {
    /// The already-loaded Key carries this hint. Explicit Machine calls still
    /// perform live admission even when this snapshot predates a new grant.
    pub fn discovery_possible(&self) -> bool {
        self.discovery_possible
    }

    pub(super) fn authentication_expires_at(&self) -> DateTime<Utc> {
        self.expires_at
    }

    /// Reconstruct only authority that NyxID already admitted and persisted.
    /// This is not authentication or a bearer: every consumer must re-admit
    /// the original grant ID/revision in its job/lease transaction.
    pub(super) fn from_persisted_job(
        job: &crate::models::machine_job::MachineJob,
    ) -> AppResult<Self> {
        use crate::models::machine_job::MachineJobBinding;
        let Some(MachineJobBinding::External {
            version: 1,
            principal,
            protected_consent,
            authentication_expires_at,
            service_ceiling,
            ..
        }) = &job.binding
        else {
            return Err(AppError::MachinePermissionRevoked);
        };
        Self::from_persisted_binding(
            &job.user_id,
            &job.node_id,
            principal,
            protected_consent.as_ref(),
            *authentication_expires_at,
            service_ceiling,
        )
    }

    pub(super) fn from_persisted_confirmation(
        confirmation: &crate::models::machine_external_execution::ExternalConfirmation,
    ) -> AppResult<Self> {
        Self::from_persisted_binding(
            &confirmation.user_id,
            &confirmation.node_id,
            &confirmation.principal,
            confirmation.protected_consent.as_ref(),
            confirmation
                .authentication_expires_at
                .ok_or(AppError::MachinePermissionRevoked)?,
            &confirmation.service_ceiling,
        )
    }

    fn from_persisted_binding(
        owner: &str,
        node: &str,
        principal: &crate::models::machine_external_grant::ExternalPrincipalRef,
        consent: Option<&ProtectedConsentRef>,
        expires_at: DateTime<Utc>,
        service_ceiling: &[String],
    ) -> AppResult<Self> {
        use crate::models::machine_external_grant::ExternalPrincipalRef;
        if owner.is_empty() || node.is_empty() || expires_at <= Utc::now() {
            return Err(AppError::MachinePermissionRevoked);
        }
        let source = match principal {
            ExternalPrincipalRef::OAuth {
                user_id,
                oauth_client_id,
            } if user_id == owner && !oauth_client_id.is_empty() => {
                let consent = consent
                    .filter(|c| !c.consent_id.is_empty() && !c.consent_revision.is_empty())
                    .ok_or(AppError::MachinePermissionRevoked)?;
                Source::OAuth {
                    client_id: oauth_client_id.clone(),
                    consent: consent.clone(),
                }
            }
            ExternalPrincipalRef::ApiKey {
                user_id,
                api_key_id,
                api_key_credential_id,
            } if user_id == owner
                && !api_key_id.is_empty()
                && api_key_credential_id
                    .as_ref()
                    .is_none_or(|id| !id.is_empty())
                && consent.is_none() =>
            {
                Source::ApiKey {
                    api_key_id: api_key_id.clone(),
                    credential_id: api_key_credential_id.clone(),
                }
            }
            _ => return Err(AppError::MachinePermissionRevoked),
        };
        Ok(Self {
            user_id: owner.to_owned(),
            source,
            expires_at,
            service_ceiling: Some(service_ceiling.to_vec()),
            node_ceiling: Some(vec![node.to_owned()]),
            discovery_possible: true,
        })
    }

    pub fn principal(&self) -> crate::models::machine_external_grant::ExternalPrincipalRef {
        use crate::models::machine_external_grant::ExternalPrincipalRef;
        match &self.source {
            Source::OAuth { client_id, .. } => ExternalPrincipalRef::OAuth {
                user_id: self.user_id.clone(),
                oauth_client_id: client_id.clone(),
            },
            Source::ApiKey {
                api_key_id,
                credential_id,
            } => ExternalPrincipalRef::ApiKey {
                user_id: self.user_id.clone(),
                api_key_id: api_key_id.clone(),
                api_key_credential_id: credential_id.clone(),
            },
        }
    }
    pub fn protected_consent(&self) -> Option<&ProtectedConsentRef> {
        match &self.source {
            Source::OAuth { consent, .. } => Some(consent),
            Source::ApiKey { .. } => None,
        }
    }
    pub fn from_verified_oauth(claims: &Claims) -> AppResult<Self> {
        if claims.token_type != "access"
            || claims.delegated == Some(true)
            || claims.act.is_some()
            || claims.sa == Some(true)
            || claims.relay == Some(true)
            || claims.assistant_forward == Some(true)
            || !has_scope(&claims.scope, "machine")
            || !crate::mw::auth::scope_allows_rest_proxy(&claims.scope)
        {
            return Err(AppError::MachineNotAllowed);
        }
        let consent = claims
            .protected_consent
            .clone()
            .filter(|c| !c.consent_id.is_empty() && !c.consent_revision.is_empty())
            .ok_or(AppError::MachinePermissionRevoked)?;
        let client_id = claims
            .client_id
            .clone()
            .filter(|id| !id.is_empty() && id != &Uuid::nil().to_string())
            .ok_or(AppError::MachineNotAllowed)?;
        let expires_at = DateTime::from_timestamp(claims.exp, 0)
            .filter(|x| *x > Utc::now())
            .ok_or(AppError::MachinePermissionRevoked)?;
        Ok(Self {
            user_id: claims.sub.clone(),
            source: Source::OAuth { client_id, consent },
            expires_at,
            service_ceiling: if claims.allow_all_services == Some(true) {
                None
            } else {
                Some(claims.allowed_service_ids.clone().unwrap_or_default())
            },
            node_ceiling: if claims.allow_all_nodes == Some(false) {
                Some(claims.allowed_node_ids.clone().unwrap_or_default())
            } else {
                None
            },
            discovery_possible: true,
        })
    }
    pub fn from_verified_api_key(key: &ApiKey, credential_id: Option<&str>) -> AppResult<Self> {
        if !key_eligible(key, &key.user_id) {
            return Err(AppError::MachineNotAllowed);
        }
        Ok(Self {
            user_id: key.user_id.clone(),
            source: Source::ApiKey {
                api_key_id: key.id.clone(),
                credential_id: credential_id.map(str::to_owned),
            },
            expires_at: key.expires_at.unwrap_or(DateTime::<Utc>::MAX_UTC),
            // Parent live service resolution includes explicit auto-connects;
            // an admission snapshot is returned below for persisted job binding.
            service_ceiling: None,
            node_ceiling: (!key.allow_all_nodes).then(|| key.allowed_node_ids.clone()),
            discovery_possible: key.machine_external_grants_present,
        })
    }
}

/// Cancellation validates and fences its current source without requiring an
/// active Machine grant. It cannot admit execution, output access or renewal.
pub(super) async fn admit_stop_source_in_session(
    db: &Database,
    source: &VerifiedExternalSource,
    session: &mut ClientSession,
) -> AppResult<()> {
    if source.authentication_expires_at() <= Utc::now() {
        return Err(AppError::MachinePermissionRevoked);
    }
    owner_in_session(db, &source.user_id, session).await?;
    match &source.source {
        Source::ApiKey {
            api_key_id,
            credential_id,
        } => {
            load_key(db, &source.user_id, api_key_id, session).await?;
            let mut filter = doc! {"_id":api_key_id,"user_id":&source.user_id,"is_active":true};
            filter.extend(expiry_filter());
            touch_source(db, KEYS, filter, session).await?;
            if let Some(child) = credential_id {
                super::machine_external_source_service::fence_child_in_session(
                    db,
                    &source.user_id,
                    api_key_id,
                    child,
                    session,
                )
                .await?;
            }
        }
        Source::OAuth { client_id, consent } => {
            validate_oauth_source(db, &source.user_id, client_id, consent, session).await?;
        }
    }
    Ok(())
}

#[derive(Clone)]
pub struct AdmittedGrant {
    pub grant: MachineExternalGrant,
    pub assignment: Assignment,
    pub restrictions: MachineRestrictions,
    pub authentication_expires_at: DateTime<Utc>,
    #[cfg(test)]
    pub api_key_credential_id: Option<String>,
}

impl std::fmt::Debug for VerifiedExternalSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("VerifiedExternalSource { [REDACTED] }")
    }
}
impl std::fmt::Debug for Source {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Source { [REDACTED] }")
    }
}
impl std::fmt::Debug for AdmittedGrant {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("AdmittedGrant { [REDACTED] }")
    }
}

/// Must be called in the same transaction as job/lease/confirmation admission or
/// renewal. Expected ID+revision prevents a new grant adopting an old job.
pub async fn admit_in_session(
    db: &Database,
    source: &VerifiedExternalSource,
    node: &str,
    expected: Option<(&str, i64)>,
    session: &mut ClientSession,
) -> AppResult<AdmittedGrant> {
    if source.expires_at <= Utc::now()
        || source
            .node_ceiling
            .as_ref()
            .is_some_and(|ids| !ids.iter().any(|id| id == node))
    {
        return Err(AppError::MachinePermissionRevoked);
    }
    let mut filter = match &source.source {
        Source::OAuth { client_id, .. } => principal_filter(
            &source.user_id,
            "oauth",
            "binding.oauth_client_id",
            client_id,
        ),
        Source::ApiKey { api_key_id, .. } => {
            principal_filter(&source.user_id, "api_key", "binding.api_key_id", api_key_id)
        }
    };
    if let Some((id, revision)) = expected {
        filter.insert("_id", id);
        filter.insert("revision", revision);
    }
    let grant = db
        .collection::<MachineExternalGrant>(COLLECTION_NAME)
        .find_one(filter)
        .session(&mut *session)
        .await?
        .ok_or(AppError::MachinePermissionRevoked)?;
    validate_grant_source(db, &grant, session).await?;
    let assignment = grant
        .policy
        .assignments
        .get(node)
        .cloned()
        .ok_or(AppError::MachineNotAllowed)?;
    let mut restrictions = grant
        .restrictions
        .get(node)
        .cloned()
        .ok_or(AppError::MachineNotAllowed)?;
    if assignment.mode != "shared_legacy"
        || assignment
            .saved_login_ids
            .as_ref()
            .is_none_or(|ids| !ids.is_empty())
    {
        return Err(AppError::MachineNotAllowed);
    }
    let mut selection = GrantSelection {
        separation: None,
        legacy_warning_acknowledged: false,
        assignments: BTreeMap::from([(
            node.into(),
            GrantAssignment {
                capabilities: assignment.capabilities,
                file_roots: restrictions.file_roots.clone(),
                service_ids: Vec::new(),
            },
        )]),
        expires_at: None,
    };
    validate_existing_selection_in_session(db, &source.user_id, &selection, session).await?;
    let mut expires_at = source.expires_at.min(grant.expires_at);
    let _credential_id = match (&source.source, &grant.binding) {
        (
            Source::OAuth { client_id, consent },
            ExternalGrantBinding::OAuth {
                oauth_client_id,
                consent_id,
                consent_revision,
            },
        ) if client_id == oauth_client_id
            && &consent.consent_id == consent_id
            && &consent.consent_revision == consent_revision =>
        {
            let live = db
                .collection::<Consent>(CONSENTS)
                .find_one(doc! {"_id":consent_id})
                .session(&mut *session)
                .await?
                .ok_or(AppError::MachinePermissionRevoked)?;
            if let Some(expiry) = live.expires_at {
                expires_at = expires_at.min(expiry);
            }
            restrictions.service_ids.retain(|id| {
                live.allow_all_services
                    || live
                        .allowed_service_ids
                        .as_ref()
                        .is_some_and(|ids| ids.contains(id))
            });
            None
        }
        (
            Source::ApiKey {
                api_key_id,
                credential_id,
            },
            ExternalGrantBinding::ApiKey {
                api_key_id: bound, ..
            },
        ) if api_key_id == bound => {
            let key = load_key(db, &source.user_id, api_key_id, session).await?;
            if let Some(expiry) = key.expires_at {
                expires_at = expires_at.min(expiry);
            }
            if !key.allow_all_nodes && !key.allowed_node_ids.iter().any(|id| id == node) {
                return Err(AppError::MachineNotAllowed);
            }
            let mut allowed = Vec::new();
            for id in &restrictions.service_ids {
                selection.assignments.get_mut(node).unwrap().service_ids = vec![id.clone()];
                match key_selection(db, &key, &selection, session).await {
                    Ok(()) => allowed.push(id.clone()),
                    Err(AppError::MachineNotAllowed) => {}
                    Err(error) => return Err(error),
                }
            }
            restrictions.service_ids = allowed;
            if let Some(child) = credential_id {
                let fenced = super::machine_external_source_service::fence_child_in_session(
                    db,
                    &source.user_id,
                    api_key_id,
                    child,
                    session,
                )
                .await?;
                if let Some(expiry) = fenced.expires_at {
                    expires_at = expires_at.min(expiry);
                }
            }
            credential_id.clone()
        }
        _ => return Err(AppError::MachinePermissionRevoked),
    };
    if let Some(ceiling) = &source.service_ceiling {
        restrictions.service_ids.retain(|id| ceiling.contains(id));
    }
    let mut live_services = Vec::new();
    for id in &restrictions.service_ids {
        match super::api_key_scope_service::validate_service_ids_with_session(
            db,
            &source.user_id,
            std::slice::from_ref(id),
            super::api_key_scope_service::ScopeAuthorization::ActorPermissions {
                actor_user_id: &source.user_id,
            },
            session,
        )
        .await
        {
            Ok(()) => live_services.push(id.clone()),
            Err(AppError::ValidationError(_) | AppError::Forbidden(_)) => {}
            Err(error) => return Err(error),
        }
    }
    restrictions.service_ids = live_services;
    // The execution gateway must repeat the full current service ACL. The
    // persisted job must use this snapshot intersected with explicit services.
    let changed=db.collection::<Document>(COLLECTION_NAME).update_one(doc! {"_id":&grant.id,"revision":grant.revision,"status":"active","expires_at":{"$gt":bson::DateTime::now()}},doc! {"$inc":{"admission_fence":1_i64}}).session(session).await?;
    if changed.matched_count != 1 {
        return Err(AppError::MachinePermissionRevoked);
    }
    Ok(AdmittedGrant {
        grant,
        assignment,
        restrictions,
        authentication_expires_at: expires_at,
        #[cfg(test)]
        api_key_credential_id: _credential_id,
    })
}

/// Prefer the unique active contract even when reauthorization shares a BSON
/// millisecond with its predecessor. Otherwise retain the latest revoked row.
pub async fn get_latest_for_key(
    db: &Database,
    user: &str,
    key: &str,
) -> AppResult<Option<MachineExternalGrant>> {
    Ok(db
        .collection(COLLECTION_NAME)
        .find_one(doc! {"user_id":user,"binding.kind":"api_key","binding.api_key_id":key})
        .sort(doc! {"status":1,"created_at":-1,"_id":-1})
        .await?)
}

pub async fn source_and_grant_valid(
    db: &Database,
    grant: &MachineExternalGrant,
) -> AppResult<bool> {
    Ok(evaluate_validity_for_grant(db, grant).await?.combined)
}

fn valid_status() -> ValidityStatus {
    ValidityStatus {
        valid: true,
        reason: None,
    }
}

fn invalid_status(reason: ValidityReason) -> ValidityStatus {
    ValidityStatus {
        valid: false,
        reason: Some(reason),
    }
}

#[derive(Deserialize)]
struct GrantAuthority {
    user_id: String,
    revision: i64,
    status: GrantStatus,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    expires_at: DateTime<Utc>,
    binding: ExternalGrantBinding,
    user_security_revision: i64,
    client_security_revision: Option<i64>,
}

impl From<&MachineExternalGrant> for GrantAuthority {
    fn from(grant: &MachineExternalGrant) -> Self {
        Self {
            user_id: grant.user_id.clone(),
            revision: grant.revision,
            status: grant.status,
            expires_at: grant.expires_at,
            binding: grant.binding.clone(),
            user_security_revision: grant.user_security_revision,
            client_security_revision: grant.client_security_revision,
        }
    }
}

fn grant_authority_projection() -> Document {
    doc! {"created_at": 1, "user_id": 1, "revision": 1, "status": 1, "expires_at": 1, "binding": 1,
    "user_security_revision": 1, "client_security_revision": 1}
}

/// Evidence read in one database snapshot. These fields are never returned as
/// authentication material; they only relate the live source to a grant.
#[derive(Clone)]
struct LiveSourceStatus {
    status: ValidityStatus,
    oauth_failure: Option<OAuthMachineStatus>,
    user_epoch: Option<i64>,
    client_epoch: Option<i64>,
    consent: Option<ProtectedConsentRef>,
    oauth_consent_exists: Option<bool>,
    oauth_service_ceiling: Option<Vec<String>>,
}
impl LiveSourceStatus {
    fn invalid(reason: ValidityReason) -> Self {
        Self {
            status: invalid_status(reason),
            oauth_failure: None,
            user_epoch: None,
            client_epoch: None,
            consent: None,
            oauth_consent_exists: None,
            oauth_service_ceiling: None,
        }
    }

    fn check_client(&mut self, active: bool, scopes: &str, epoch: i64) {
        use OAuthMachineStatus::*;
        self.client_epoch = Some(epoch);
        if !active {
            self.oauth_failure(ValidityReason::Disabled, ClientDisabled);
        } else if !has_scope(scopes, "machine") {
            self.oauth_failure(ValidityReason::Ineligible, ClientMachineScopeMissing);
        } else if !crate::mw::auth::scope_allows_rest_proxy(scopes) {
            self.oauth_failure(ValidityReason::Ineligible, ClientProxyScopeMissing);
        }
    }

    fn check_consent(&mut self, live_consent: Option<&Consent>) {
        use OAuthMachineStatus::*;
        self.oauth_consent_exists = Some(live_consent.is_some());
        let Some(live_consent) = live_consent else {
            self.oauth_failure(ValidityReason::Missing, ConsentMissing);
            return;
        };
        self.consent = live_consent
            .revision
            .as_ref()
            .filter(|revision| !revision.is_empty())
            .map(|revision| ProtectedConsentRef {
                consent_id: live_consent.id.clone(),
                consent_revision: revision.clone(),
            });
        if live_consent
            .expires_at
            .is_some_and(|expires_at| expires_at <= Utc::now())
        {
            self.oauth_failure(ValidityReason::Expired, ConsentExpired);
        } else if self.consent.is_none() {
            self.oauth_failure(ValidityReason::Ineligible, ConsentRevisionMissing);
        } else if !has_scope(&live_consent.scopes, "machine") {
            self.oauth_failure(ValidityReason::Ineligible, ConsentMachineScopeMissing);
        } else if !crate::mw::auth::scope_allows_rest_proxy(&live_consent.scopes) {
            self.oauth_failure(ValidityReason::Ineligible, ConsentProxyScopeMissing);
        } else if !live_consent.allow_all_services {
            self.oauth_service_ceiling =
                Some(live_consent.allowed_service_ids.clone().unwrap_or_default());
        }
    }

    fn oauth_failure(&mut self, reason: ValidityReason, detail: OAuthMachineStatus) {
        self.status = invalid_status(reason);
        self.oauth_failure = Some(detail);
    }
}

async fn owner_status_in_session(
    db: &Database,
    user: &str,
    session: &mut ClientSession,
) -> AppResult<LiveSourceStatus> {
    let owner_row = db
        .collection::<Document>(USERS)
        .find_one(doc! {"_id": user})
        .session(&mut *session)
        .await?;
    let Some(owner_row) = owner_row else {
        return Ok(LiveSourceStatus::invalid(ValidityReason::Missing));
    };
    let owner: User =
        bson::from_document(owner_row.clone()).map_err(|_| AppError::MachineAuthorityStale)?;
    let mut result = LiveSourceStatus {
        status: valid_status(),
        oauth_failure: None,
        user_epoch: Some(source_epoch(&owner_row)?),
        client_epoch: None,
        consent: None,
        oauth_consent_exists: None,
        oauth_service_ceiling: None,
    };
    if !owner.is_active {
        result.status = invalid_status(ValidityReason::Disabled);
        return Ok(result);
    }
    if !owner.user_type.is_person() {
        result.status = invalid_status(ValidityReason::Ineligible);
        return Ok(result);
    }
    Ok(result)
}

async fn source_status_in_session(
    db: &Database,
    user: &str,
    source: &SourceReference,
    session: &mut ClientSession,
) -> AppResult<LiveSourceStatus> {
    let mut result = owner_status_in_session(db, user, session).await?;
    if !result.status.valid {
        return Ok(result);
    }
    match source {
        SourceReference::ApiKey { api_key_id } => {
            let key = db
                .collection::<ApiKey>(KEYS)
                .find_one(doc! {"_id": api_key_id, "user_id": user})
                .session(&mut *session)
                .await?;
            result.status = if let Some(key) = key {
                if !key.is_active {
                    invalid_status(ValidityReason::Disabled)
                } else if key
                    .expires_at
                    .is_some_and(|expires_at| expires_at <= Utc::now())
                {
                    invalid_status(ValidityReason::Expired)
                } else if !key_eligible(&key, user)
                    || !super::key_service::client_keys::allowed(db, &key, Some(&mut *session))
                        .await?
                    || key_has_chat_binding(db, api_key_id, session).await?
                {
                    invalid_status(ValidityReason::Ineligible)
                } else {
                    valid_status()
                }
            } else {
                invalid_status(ValidityReason::Missing)
            };
        }
        SourceReference::OAuth {
            oauth_client_id, ..
        } => {
            use OAuthMachineStatus::*;
            let client_row = db
                .collection::<Document>(CLIENTS)
                .find_one(doc! {"_id": oauth_client_id})
                .session(&mut *session)
                .await?;
            let Some(client_row) = client_row else {
                result.oauth_failure(ValidityReason::Missing, ClientMissing);
                return Ok(result);
            };
            let epoch = source_epoch(&client_row)?;
            let client: OauthClient =
                bson::from_document(client_row).map_err(|_| AppError::MachineAuthorityStale)?;
            result.check_client(client.is_active, &client.allowed_scopes, epoch);
            if !result.status.valid {
                return Ok(result);
            }
            // Current source authentication is independent of the old grant's
            // consent reference. Binding drift invalidates the grant below.
            let live_consent = db
                .collection::<Consent>(CONSENTS)
                .find_one(doc! {"user_id": user, "client_id": oauth_client_id})
                .session(&mut *session)
                .await?;
            result.check_consent(live_consent.as_ref());
        }
    }
    Ok(result)
}

async fn oauth_grant_services_in_session(
    db: &Database,
    user: &str,
    grant: &MachineExternalGrant,
    oauth_service_ceiling: Option<&[String]>,
    session: &mut ClientSession,
) -> AppResult<BTreeMap<String, OAuthMachineServiceDisplay>> {
    let mut displays: BTreeMap<_, _> = grant
        .policy
        .assignments
        .keys()
        .filter_map(|node| grant.restrictions.get(node))
        .flat_map(|restriction| &restriction.service_ids)
        .map(|id| {
            (
                id.clone(),
                OAuthMachineServiceDisplay {
                    label: None,
                    deleted: true,
                    disabled: None,
                },
            )
        })
        .collect();
    let ceiling =
        oauth_service_ceiling.map(|ids| ids.iter().map(String::as_str).collect::<BTreeSet<_>>());
    let ids: Vec<_> = displays
        .keys()
        .map(String::as_str)
        .filter(|id| ceiling.as_ref().is_none_or(|ceiling| ceiling.contains(id)))
        .collect();
    if ids.is_empty() {
        return Ok(displays);
    }

    let services = super::service_display::load_in_session(db, user, &ids, true, session).await?;
    for (id, display) in services {
        displays.insert(
            id,
            OAuthMachineServiceDisplay {
                label: display.label.or(display.slug),
                deleted: false,
                disabled: display.disabled.then_some(true),
            },
        );
    }
    Ok(displays)
}

/// Read the displayed OAuth grant and its source together. No authority is
/// inferred from an OAuth token, and this read never changes saved permissions.
pub async fn read_oauth_grant(
    db: &Database,
    user: &str,
    client: &str,
) -> AppResult<OAuthGrantRead> {
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .await?;
    let row = db
        .collection::<MachineExternalGrant>(COLLECTION_NAME)
        .find_one(doc! {"user_id":user,"binding.kind":"oauth","binding.oauth_client_id":client})
        .sort(doc! {"status":1,"created_at":-1,"_id":-1})
        .session(&mut session)
        .await?;
    let source = SourceReference::OAuth {
        oauth_client_id: client.to_owned(),
        consent: None,
    };
    let mut live = source_status_in_session(db, user, &source, &mut session).await?;
    // The path accepts arbitrary client IDs. Return detailed client state only
    // when this owner has a consent or retained grant for that client.
    let can_disclose = if row.is_some() {
        true
    } else if let Some(exists) = live.oauth_consent_exists {
        exists
    } else {
        db.collection::<Document>(CONSENTS)
            .find_one(doc! {"user_id":user,"client_id":client})
            .projection(doc! {"_id":1})
            .session(&mut session)
            .await?
            .is_some()
    };
    let status = live.oauth_failure;
    let service_ceiling = live.oauth_service_ceiling.take();
    let validity = snapshot_validity(
        &source,
        row.as_ref().map(GrantAuthority::from).as_ref(),
        None,
        live,
    );
    let status = oauth_machine_status(status, &validity);
    let services = match row.as_ref() {
        Some(row) if validity.source.valid => {
            oauth_grant_services_in_session(db, user, row, service_ceiling.as_deref(), &mut session)
                .await?
        }
        _ => BTreeMap::new(),
    };
    session.abort_transaction().await?;
    Ok(OAuthGrantRead {
        grant: row,
        validity,
        status: can_disclose.then_some(status),
        services,
    })
}

fn oauth_machine_status(
    failure: Option<OAuthMachineStatus>,
    validity: &GrantValidity,
) -> OAuthMachineStatus {
    use OAuthMachineStatus::*;
    if !validity.source.valid {
        failure.unwrap_or(OwnerUnavailable)
    } else {
        match validity.grant.reason {
            None => Valid,
            Some(ValidityReason::Missing) => GrantMissing,
            Some(ValidityReason::Expired) => GrantExpired,
            Some(ValidityReason::Revoked) => GrantRevoked,
            Some(_) => GrantStale,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct ConsentClientDisplay {
    #[serde(rename = "_id")]
    pub id: String,
    pub client_name: String,
    is_active: bool,
    allowed_scopes: String,
    #[serde(default)]
    machine_external_security_revision: i64,
}

/// One retained grant per client in the consent inventory's snapshot. No
/// per-card reads or assignment/service disclosure queries are needed.
pub(super) async fn app_authorizations_in_session(
    db: &Database,
    user: &str,
    consents: &[Consent],
    clients: &BTreeMap<String, ConsentClientDisplay>,
    session: &mut ClientSession,
) -> AppResult<BTreeMap<String, AppAuthorization>> {
    let owner = owner_status_in_session(db, user, session).await?;
    let ids: Vec<_> = consents.iter().map(|c| &c.client_id).collect();
    let mut cursor = db.collection::<Document>(COLLECTION_NAME).aggregate([
        doc! {"$match": {"user_id": user, "binding.kind": "oauth", "binding.oauth_client_id": {"$in": ids}}},
        doc! {"$project": grant_authority_projection()},
        doc! {"$group": {"_id": "$binding.oauth_client_id", "grant": {"$top": {
            "sortBy": {"status": 1, "created_at": -1, "_id": -1}, "output": "$$ROOT"
        }}}},
        doc! {"$replaceWith": "$grant"},
    ]).with_type::<GrantAuthority>().session(&mut *session).await?;
    let mut grants = BTreeMap::new();
    while let Some(grant) = cursor.next(&mut *session).await.transpose()? {
        if let ExternalGrantBinding::OAuth {
            oauth_client_id, ..
        } = &grant.binding
        {
            grants.insert(oauth_client_id.clone(), grant);
        }
    }
    let mut authorizations = BTreeMap::new();
    for consent in consents {
        let mut live = owner.clone();
        if live.status.valid {
            if let Some(client) = clients.get(&consent.client_id) {
                if client.machine_external_security_revision < 0 {
                    return Err(AppError::MachineAuthorityStale);
                }
                live.check_client(
                    client.is_active,
                    &client.allowed_scopes,
                    client.machine_external_security_revision,
                );
                if live.status.valid {
                    live.check_consent(Some(consent));
                }
            } else {
                live.oauth_failure(ValidityReason::Missing, OAuthMachineStatus::ClientMissing);
            }
        }
        let source = SourceReference::OAuth {
            oauth_client_id: consent.client_id.clone(),
            consent: None,
        };
        let row = grants.get(&consent.client_id);
        let failure = live.oauth_failure;
        let validity = snapshot_validity(&source, row, None, live);
        authorizations.insert(
            consent.client_id.clone(),
            oauth_machine_status(failure, &validity).into(),
        );
    }
    Ok(authorizations)
}

fn source_binding_matches(
    grant: &GrantAuthority,
    source: &SourceReference,
    live: &LiveSourceStatus,
) -> bool {
    if live
        .user_epoch
        .is_some_and(|epoch| epoch != grant.user_security_revision)
    {
        return false;
    }
    match (&grant.binding, source) {
        (
            ExternalGrantBinding::ApiKey {
                api_key_id: bound, ..
            },
            SourceReference::ApiKey { api_key_id },
        ) => bound == api_key_id,
        (
            ExternalGrantBinding::OAuth {
                oauth_client_id: bound,
                consent_id,
                consent_revision,
            },
            SourceReference::OAuth {
                oauth_client_id,
                consent,
            },
        ) => {
            bound == oauth_client_id
                && live
                    .client_epoch
                    .is_none_or(|epoch| grant.client_security_revision == Some(epoch))
                && consent.as_ref().is_none_or(|reference| {
                    reference.consent_id == *consent_id
                        && reference.consent_revision == *consent_revision
                })
                && live.consent.as_ref().is_none_or(|reference| {
                    reference.consent_id == *consent_id
                        && reference.consent_revision == *consent_revision
                })
        }
        _ => false,
    }
}

/// Owner-facing checks, not execution authority. Source validity describes the
/// current parent Key or Client/Consent, never a client's unobserved token or a
/// particular child login. Execution retains its existing fenced evaluator.
pub async fn evaluate_validity(
    db: &Database,
    user: &str,
    source: &SourceReference,
    grant: Option<&MachineExternalGrant>,
) -> AppResult<GrantValidity> {
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .await?;
    let current = if let Some(grant) = grant {
        db.collection::<GrantAuthority>(COLLECTION_NAME)
            .find_one(doc! {"_id": &grant.id, "user_id": user})
            .projection(grant_authority_projection())
            .session(&mut session)
            .await?
    } else {
        None
    };
    let live = source_status_in_session(db, user, source, &mut session).await?;
    let validity = snapshot_validity(source, current.as_ref(), grant, live);
    session.abort_transaction().await?;
    Ok(validity)
}

fn snapshot_validity(
    source: &SourceReference,
    current: Option<&GrantAuthority>,
    expected: Option<&MachineExternalGrant>,
    live: LiveSourceStatus,
) -> GrantValidity {
    let grant_status = match current {
        None => invalid_status(ValidityReason::Missing),
        Some(row)
            if expected
                .is_some_and(|old| old.user_id != row.user_id || old.revision != row.revision) =>
        {
            invalid_status(ValidityReason::Changed)
        }
        Some(row) if row.status == GrantStatus::Revoked => invalid_status(ValidityReason::Revoked),
        Some(row) if row.expires_at <= Utc::now() => invalid_status(ValidityReason::Expired),
        Some(row) if !source_binding_matches(row, source, &live) => {
            invalid_status(ValidityReason::Changed)
        }
        Some(_) => valid_status(),
    };
    let combined = live.status.valid && grant_status.valid;
    GrantValidity {
        source: live.status,
        grant: grant_status,
        combined,
    }
}

pub async fn evaluate_validity_for_grant(
    db: &Database,
    grant: &MachineExternalGrant,
) -> AppResult<GrantValidity> {
    let source = match &grant.binding {
        ExternalGrantBinding::ApiKey { api_key_id, .. } => SourceReference::ApiKey {
            api_key_id: api_key_id.clone(),
        },
        ExternalGrantBinding::OAuth {
            oauth_client_id,
            consent_id,
            consent_revision,
        } => SourceReference::OAuth {
            oauth_client_id: oauth_client_id.clone(),
            consent: Some(ProtectedConsentRef {
                consent_id: consent_id.clone(),
                consent_revision: consent_revision.clone(),
            }),
        },
    };
    evaluate_validity(db, &grant.user_id, &source, Some(grant)).await
}

/// User disable/delete integration hook. Call in the transaction containing the
/// actual source security update, BEFORE deleting the user. No unrelated auth
/// path invokes this. The epoch immediately rejects every old grant, even if
/// the user is reenabled before the bounded cancellation sweep finishes.
pub async fn user_security_changed_in_session(
    db: &Database,
    user: &str,
    reason: &str,
    session: &mut ClientSession,
) -> AppResult<u64> {
    let changed=db.collection::<Document>(USERS).update_one(doc! {"_id":user},doc! {"$inc":{"machine_external_security_revision":1_i64,"machine_external_fence":1_i64}}).session(&mut *session).await?;
    if changed.matched_count != 1 {
        return Err(AppError::MachinePermissionRevoked);
    }
    invalidate_user_in_session(db, user, reason, 1000, session).await
}

#[cfg(test)]
#[path = "machine_external_grant_tests.rs"]
mod tests;
