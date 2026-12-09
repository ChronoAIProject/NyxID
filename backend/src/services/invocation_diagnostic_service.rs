//! Bounded secondary evidence for a failed invocation, never a replacement error.
use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, Ordering},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use chrono::Utc;
use mongodb::{
    Database,
    bson::{self, doc},
    options::ReturnDocument,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::{
    config::AppConfig,
    errors::{AppError, AppResult},
    models::{
        api_key::ApiKeyPurpose,
        invocation_diagnostic::{COLLECTION_NAME, InvocationDiagnostic, InvocationDiagnosticState},
        service_concurrency::ServiceConcurrencyPolicy,
        user_endpoint::UserEndpoint,
        user_service::UserService,
    },
    mw::auth::{AuthMethod, AuthUser},
    services::{
        assistant_agent_credential_service::{self, ModelCatalogRef},
        coordination_service::TokenBucketStore,
        feature_flag_service,
        monitoring_service::{
            self, CallerCredential, CheckResult, CheckStatus, Client, ProbeResult, Source,
        },
        org_agent_service,
        org_service::{self, OwnerAccess},
        service_concurrency_service, user_service_service,
    },
};

pub(crate) const HANDLE_HEADER: &str = "x-nyxid-diagnostic-handle";
pub(crate) const EXPIRES_HEADER: &str = "x-nyxid-diagnostic-expires-in";

/// Includes feature/ACL reads, cluster admission, both upstream requests and body reads.
/// The probe path includes caller authorization and one live downstream check.
/// Keep it bounded, but allow a normal remote provider round trip to finish.
pub(crate) const BUDGET: Duration = Duration::from_secs(3);
pub(crate) const HANDLE_TTL_SECS: i64 = 60;
// Issuing a handle must never hold the caller's original error for long.
#[cfg(not(test))]
pub(crate) const ISSUE_BUDGET: Duration = Duration::from_millis(250);
// Tests assert that a handle is issued, not this latency bound. A loaded CI
// runner can stall the first insert past 250 ms and drop the handle.
#[cfg(test)]
pub(crate) const ISSUE_BUDGET: Duration = Duration::from_secs(5);
const DUPLICATE_ISSUE_WINDOW: Duration = Duration::from_secs(10);
const MAX_RECENT_ISSUES: usize = 4096;
const HANDLE_PREFIX: &str = "nyx_diag_";
static IN_FLIGHT: Semaphore = Semaphore::const_new(32);
static RECENT_ISSUES: LazyLock<Mutex<HashMap<IssueFingerprint, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone, Hash, PartialEq, Eq)]
struct IssueFingerprint {
    actor_id: String,
    auth_method: &'static str,
    api_key_id: Option<String>,
    api_key_credential_id: Option<String>,
    client_id: Option<String>,
    exact_user_service_id: String,
}

struct IssueReservation {
    fingerprint: Option<IssueFingerprint>,
}

impl IssueReservation {
    fn commit(mut self) {
        self.fingerprint = None;
    }
}

impl Drop for IssueReservation {
    fn drop(&mut self) {
        let Some(fingerprint) = self.fingerprint.take() else {
            return;
        };
        RECENT_ISSUES
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&fingerprint);
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Observation {
    Caller,
    Agent,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Assessment {
    OperationSpecificLikely,
    DependencyUnavailable,
    HealthAssertionFailed,
    BrokerError,
    NodeOffline,
    Timeout,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed,
    NonDelegable,
    NoHealthPath,
    RateLimited,
    Timeout,
    Unavailable,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Diagnostic {
    #[serde(skip, default)]
    pub(crate) attempted: bool,
    pub observation: Observation,
    pub assessment: Assessment,
    pub outcome: Outcome,
}

#[derive(Clone, Serialize)]
pub struct IssuedHandle {
    pub handle: String,
    pub expires_in: i64,
}

impl std::fmt::Debug for IssuedHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedHandle")
            .field("handle", &"[REDACTED]")
            .field("expires_in", &self.expires_in)
            .finish()
    }
}

impl IssuedHandle {
    pub(crate) fn decorate(&self, response: &mut axum::response::Response) {
        use axum::http::{HeaderValue, header::CACHE_CONTROL};
        response.headers_mut().insert(
            HANDLE_HEADER,
            HeaderValue::from_str(&self.handle).expect("opaque ASCII handle"),
        );
        response.headers_mut().insert(
            EXPIRES_HEADER,
            HeaderValue::from_str(&self.expires_in.to_string()).expect("integer header"),
        );
        response
            .headers_mut()
            .append(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }

    pub(crate) fn content(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "text",
            "text": serde_json::json!({
                "nyxid_invocation_diagnostic": self,
                "instruction": "Optional secondary evidence. Redeem this handle once with the current NyxID identity. Preserve the original error and do not retry the failed operation automatically."
            }).to_string()
        })
    }
}

#[derive(Debug)]
pub(crate) enum RedeemResult {
    Completed {
        diagnostic: Diagnostic,
        exact_user_service_id: String,
        fresh: bool,
    },
    NotReady,
}

fn auth_method_name(method: &AuthMethod) -> &'static str {
    match method {
        AuthMethod::Session => "session",
        AuthMethod::AccessToken => "access_token",
        AuthMethod::Relay => "relay",
        AuthMethod::ApiKey => "api_key",
        AuthMethod::ServiceAccount => "service_account",
        AuthMethod::Delegated => "delegated",
    }
}

pub(crate) fn can_probe(
    method: &AuthMethod,
    api_key_purpose: Option<ApiKeyPurpose>,
    client_id: Option<&str>,
) -> bool {
    matches!(
        (method, api_key_purpose),
        (AuthMethod::AccessToken, _) | (AuthMethod::ApiKey, Some(ApiKeyPurpose::General))
    ) && client_id != Some("chrono-probe")
}

pub(crate) struct IssueIdentity<'a> {
    actor_id: &'a str,
    auth_method: &'a AuthMethod,
    api_key_id: Option<&'a str>,
    api_key_credential_id: Option<&'a str>,
    client_id: Option<&'a str>,
    api_key_purpose: Option<ApiKeyPurpose>,
}

impl<'a> IssueIdentity<'a> {
    pub(crate) fn new(
        actor_id: &'a str,
        auth_method: &'a AuthMethod,
        api_key_id: Option<&'a str>,
        api_key_credential_id: Option<&'a str>,
        client_id: Option<&'a str>,
    ) -> Self {
        Self {
            actor_id,
            auth_method,
            api_key_id,
            api_key_credential_id,
            client_id,
            api_key_purpose: None,
        }
    }

    pub(crate) fn with_api_key_purpose(mut self, purpose: ApiKeyPurpose) -> Self {
        self.api_key_purpose = Some(purpose);
        self
    }
}

pub(crate) async fn issue(
    db: &Database,
    config: &AppConfig,
    identity: IssueIdentity<'_>,
    exact_user_service_id: &str,
) -> AppResult<Option<IssuedHandle>> {
    // Configuration is captured at startup. Off/non-delegable requests must
    // return before even reserving a throttle slot or issuing a MongoDB command.
    if !config.invocation_diagnostics_enabled
        || !can_probe(
            identity.auth_method,
            identity.api_key_purpose,
            identity.client_id,
        )
    {
        return Ok(None);
    }
    monitoring_service::configured_base_url(config)?;
    let Some(reservation) = reserve_issue(&identity, exact_user_service_id) else {
        return Ok(None);
    };
    let raw = format!(
        "{HANDLE_PREFIX}{}",
        crate::crypto::token::generate_random_token()
    );
    let now = Utc::now();
    let row = InvocationDiagnostic {
        id: uuid::Uuid::new_v4().to_string(),
        handle_hash: crate::crypto::token::hash_token(&raw),
        actor_user_id: identity.actor_id.to_owned(),
        original_auth_method: auth_method_name(identity.auth_method).to_owned(),
        original_api_key_id: identity.api_key_id.map(str::to_owned),
        original_api_key_credential_id: identity.api_key_credential_id.map(str::to_owned),
        original_client_id: identity.client_id.map(str::to_owned),
        exact_user_service_id: exact_user_service_id.to_owned(),
        state: InvocationDiagnosticState::Pending,
        diagnostic: None,
        claim_id: None,
        claimed_at: None,
        completed_at: None,
        created_at: now,
        expires_at: now + chrono::Duration::seconds(HANDLE_TTL_SECS),
    };
    tokio::time::timeout(
        ISSUE_BUDGET,
        db.collection::<InvocationDiagnostic>(COLLECTION_NAME)
            .insert_one(row),
    )
    .await
    .map_err(|_| AppError::MonitoringUnavailable)??;
    reservation.commit();
    Ok(Some(IssuedHandle {
        handle: raw,
        expires_in: HANDLE_TTL_SECS,
    }))
}

fn reserve_issue(
    identity: &IssueIdentity<'_>,
    exact_user_service_id: &str,
) -> Option<IssueReservation> {
    let fingerprint = IssueFingerprint {
        actor_id: identity.actor_id.to_owned(),
        auth_method: auth_method_name(identity.auth_method),
        api_key_id: identity.api_key_id.map(str::to_owned),
        api_key_credential_id: identity.api_key_credential_id.map(str::to_owned),
        client_id: identity.client_id.map(str::to_owned),
        exact_user_service_id: exact_user_service_id.to_owned(),
    };
    let now = Instant::now();
    let mut recent = RECENT_ISSUES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(previous) = recent.get(&fingerprint) {
        if now.duration_since(*previous) < DUPLICATE_ISSUE_WINDOW {
            return None;
        }
        recent.remove(&fingerprint);
    }
    if recent.len() >= MAX_RECENT_ISSUES {
        recent.retain(|_, issued_at| now.duration_since(*issued_at) < DUPLICATE_ISSUE_WINDOW);
        if recent.len() >= MAX_RECENT_ISSUES {
            return None;
        }
    }
    recent.insert(fingerprint.clone(), now);
    Some(IssueReservation {
        fingerprint: Some(fingerprint),
    })
}

pub(crate) async fn redeem(
    db: &Database,
    config: &AppConfig,
    auth: &AuthUser,
    handle: &str,
    caller_credential: Option<CallerCredential<'_>>,
) -> AppResult<RedeemResult> {
    if !valid_handle(handle) {
        return Err(not_found());
    }
    let rows = db.collection::<InvocationDiagnostic>(COLLECTION_NAME);
    let actor_id = auth.user_id.to_string();
    let client_id = auth
        .acting_client_id
        .as_deref()
        .or(auth.oauth_client_id.as_deref());
    let identity = identity_filter(
        &actor_id,
        &auth.auth_method,
        auth.api_key_id.as_deref(),
        auth.api_key_credential_id.as_deref(),
        client_id,
        handle,
    );
    let Some(row) = rows.find_one(identity.clone()).await? else {
        return Err(not_found());
    };
    if row.expires_at <= Utc::now() {
        return Err(not_found());
    }
    let Some(service) = authorized_service(db, auth, &row.exact_user_service_id).await? else {
        return Err(not_found());
    };
    if let Some(result) = completed(&row)? {
        return Ok(RedeemResult::Completed {
            diagnostic: result,
            exact_user_service_id: row.exact_user_service_id,
            fresh: false,
        });
    }

    let observation = match (&auth.auth_method, auth.api_key_purpose, caller_credential) {
        (AuthMethod::AccessToken, _, Some(CallerCredential::Bearer(_)))
            if client_id != Some("chrono-probe") =>
        {
            Some(Observation::Caller)
        }
        (
            AuthMethod::ApiKey,
            crate::models::api_key::ApiKeyPurpose::General,
            Some(CallerCredential::ApiKey(_)),
        ) => Some(Observation::Agent),
        _ => None,
    };
    let delegable = observation.is_some();
    let execution_owner_id = auth.proxy_resolution_user_id();
    if delegable && concurrency_capacity_exhausted(db, &execution_owner_id, &service).await? {
        return Ok(RedeemResult::NotReady);
    }

    let claim_id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now();
    let mut claim_filter = identity;
    claim_filter.insert("state", "pending");
    let claimed = rows
        .find_one_and_update(
            claim_filter,
            doc! {"$set":{
                "state":"running",
                "claim_id":&claim_id,
                "claimed_at":bson::DateTime::from_chrono(now),
            }},
        )
        .return_document(ReturnDocument::After)
        .await?;
    let Some(claimed) = claimed else {
        let Some(current) = rows
            .find_one(identity_filter(
                &actor_id,
                &auth.auth_method,
                auth.api_key_id.as_deref(),
                auth.api_key_credential_id.as_deref(),
                client_id,
                handle,
            ))
            .await?
        else {
            return Err(not_found());
        };
        if let Some(result) = completed(&current)? {
            return Ok(RedeemResult::Completed {
                diagnostic: result,
                exact_user_service_id: current.exact_user_service_id,
                fresh: false,
            });
        }
        return Ok(RedeemResult::NotReady);
    };

    let diagnostic = if delegable {
        diagnose(
            db,
            config,
            auth,
            &claimed.exact_user_service_id,
            caller_credential,
            observation.expect("delegable diagnostics have an observation identity"),
        )
        .await
        .unwrap_or_else(|| Diagnostic::unknown(Outcome::Unavailable))
    } else {
        Diagnostic::unknown(Outcome::NonDelegable)
    };
    let encoded =
        bson::to_document(&diagnostic).map_err(|error| AppError::Internal(error.to_string()))?;
    let completed_at = Utc::now();
    let update = rows
        .update_one(
            doc! {"_id":&claimed.id,"state":"running","claim_id":&claim_id},
            doc! {"$set":{
                "state":"completed",
                "diagnostic":encoded,
                "completed_at":bson::DateTime::from_chrono(completed_at),
                "claim_id":bson::Bson::Null,
            }},
        )
        .await?;
    if update.matched_count == 0 {
        return Ok(RedeemResult::NotReady);
    }
    Ok(RedeemResult::Completed {
        diagnostic,
        exact_user_service_id: claimed.exact_user_service_id,
        fresh: true,
    })
}

fn valid_handle(handle: &str) -> bool {
    handle.len() == HANDLE_PREFIX.len() + 64
        && handle.starts_with(HANDLE_PREFIX)
        && handle[HANDLE_PREFIX.len()..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
}

fn identity_filter(
    actor_id: &str,
    auth_method: &AuthMethod,
    api_key_id: Option<&str>,
    api_key_credential_id: Option<&str>,
    client_id: Option<&str>,
    handle: &str,
) -> bson::Document {
    doc! {
        "handle_hash":crate::crypto::token::hash_token(handle),
        "actor_user_id":actor_id,
        "original_auth_method":auth_method_name(auth_method),
        "original_api_key_id":api_key_id,
        "original_api_key_credential_id":api_key_credential_id,
        "original_client_id":client_id,
        "expires_at":{"$gt":bson::DateTime::now()},
    }
}

fn completed(row: &InvocationDiagnostic) -> AppResult<Option<Diagnostic>> {
    if row.state != InvocationDiagnosticState::Completed {
        return Ok(None);
    }
    let document = row
        .diagnostic
        .clone()
        .ok_or_else(|| AppError::Internal("Completed diagnostic is missing its result".into()))?;
    bson::from_document(document)
        .map(Some)
        .map_err(|error| AppError::Internal(error.to_string()))
}

fn not_found() -> AppError {
    AppError::NotFound("Invocation diagnostic not found".into())
}

async fn authorized_service(
    db: &Database,
    auth: &AuthUser,
    exact_id: &str,
) -> AppResult<Option<UserService>> {
    let Some(service) = super::service_history::collection::<UserService>(
        db,
        crate::models::user_service::COLLECTION_NAME,
    )
    .find_one(doc! {"_id":exact_id})
    .await?
    else {
        return Ok(None);
    };
    if !service.is_active || service.deleted_at.is_some() || service.service_type != "http" {
        return Ok(None);
    }
    let has_service_scope =
        auth.allow_all_services || auth.allowed_service_ids.contains(&service.id);
    let implicit_model_transport = if has_service_scope {
        false
    } else {
        let catalog = service
            .catalog_service_id
            .as_deref()
            .map(ModelCatalogRef::Id);
        assistant_agent_credential_service::allows_implicit_model_transport(db, auth, catalog)
            .await?
    };
    if !has_service_scope && !implicit_model_transport {
        return Ok(None);
    }

    if implicit_model_transport {
        let allowed = match auth.org_agent_access.as_deref() {
            Some(access) => access.shared().map_or_else(
                || access.allows_service(&service),
                |shared| shared.allows_model_connection(&service),
            ),
            None => owner_acl_allows(db, auth, &service).await?,
        };
        if !allowed {
            return Ok(None);
        }
    } else {
        match org_agent_service::authorize_execution(db, auth, Some(exact_id)).await {
            Ok(()) => {}
            Err(AppError::Forbidden(_))
            | Err(AppError::NotFound(_))
            | Err(AppError::ApiKeyScopeForbidden(_)) => return Ok(None),
            Err(error) => return Err(error),
        }
        if auth.org_agent_access.is_none() && !owner_acl_allows(db, auth, &service).await? {
            return Ok(None);
        }
    }
    Ok(Some(service))
}

async fn owner_acl_allows(
    db: &Database,
    auth: &AuthUser,
    service: &UserService,
) -> AppResult<bool> {
    let execution_owner_id = auth.proxy_resolution_user_id();
    let access =
        org_service::resolve_owner_access(db, &execution_owner_id, &service.user_id).await?;
    let usable = match &access {
        OwnerAccess::Direct | OwnerAccess::AsOrgAdmin { .. } => true,
        OwnerAccess::AsOrgMember { role, .. } => {
            user_service_service::role_can_proxy_service(*role, service)
        }
        OwnerAccess::Forbidden => false,
    };
    Ok(usable && access.allows_resource(&service.id))
}

async fn concurrency_capacity_exhausted(
    db: &Database,
    actor_id: &str,
    service: &UserService,
) -> AppResult<bool> {
    let Some(catalog_service_id) = service.catalog_service_id.as_deref() else {
        return Ok(false);
    };
    let Some(catalog) = db
        .collection::<bson::Document>(crate::models::downstream_service::COLLECTION_NAME)
        .find_one(doc! {"_id":catalog_service_id})
        .projection(doc! {"concurrency_policy":1})
        .await?
    else {
        return Ok(false);
    };
    let policy = match catalog.get("concurrency_policy") {
        None | Some(bson::Bson::Null) => return Ok(false),
        Some(policy) => bson::from_bson::<ServiceConcurrencyPolicy>(policy.clone())
            .map_err(|error| AppError::Internal(error.to_string()))?,
    };
    let Some(limit) = service_concurrency_service::effective_limit(db, &policy, actor_id).await?
    else {
        return Ok(false);
    };
    let Some(row) = db
        .collection::<bson::Document>(crate::models::service_concurrency::COLLECTION_NAME)
        .find_one(doc! {
            "service_id":&policy.service_id,
            "person_id":actor_id,
        })
        .projection(doc! {"leases.expires_at":1})
        .await?
    else {
        return Ok(false);
    };
    let now = bson::DateTime::now();
    let active = row.get_array("leases").map_or(0, |leases| {
        leases
            .iter()
            .filter(|lease| {
                lease
                    .as_document()
                    .and_then(|lease| lease.get_datetime("expires_at").ok())
                    .is_some_and(|expires_at| expires_at > &now)
            })
            .count()
    });
    Ok(active >= limit as usize)
}

impl Diagnostic {
    fn unknown(outcome: Outcome) -> Self {
        Self {
            attempted: false,
            observation: Observation::Unknown,
            assessment: Assessment::Unknown,
            outcome,
        }
    }
}

/// Only provider/transport failures qualify. Local validation, authorization,
/// approval, capacity, billing and caller cancellation never trigger a probe.
pub(crate) fn eligible_error(error: &AppError) -> bool {
    matches!(
        error,
        AppError::Internal(_)
            | AppError::NodeOffline(_)
            | AppError::NodeNotFound(_)
            | AppError::NodeProxyTimeout
            | AppError::NodeCredentialMissing(_)
            | AppError::NodeHttpSignatureUnsupported
            | AppError::WsProxyDownstream(_)
            | AppError::ServicePoolAttemptsExhausted { .. }
            | AppError::ServicePoolDeadlineExceeded { .. }
    )
}

/// The ID must come from execution resolution, never a slug/catalog lookup.
/// The original credential is borrowed for this invocation only; no tasks own it.
pub(crate) fn diagnose<'a>(
    db: &'a Database,
    config: &'a AppConfig,
    auth: &'a AuthUser,
    exact_id: &'a str,
    caller_credential: Option<CallerCredential<'a>>,
    observation: Observation,
) -> futures::future::BoxFuture<'a, Option<Diagnostic>> {
    // Seal the shared admission future so each large proxy/MCP handler does
    // not repeatedly expand its feature, ACL and MongoDB futures for Send.
    Box::pin(diagnose_bounded(
        db,
        config,
        auth,
        exact_id,
        caller_credential,
        observation,
    ))
}

async fn diagnose_bounded(
    db: &Database,
    config: &AppConfig,
    auth: &AuthUser,
    exact_id: &str,
    caller_credential: Option<CallerCredential<'_>>,
    observation: Observation,
) -> Option<Diagnostic> {
    monitoring_service::configured_base_url(config).ok()?;
    let _permit = match IN_FLIGHT.try_acquire() {
        Ok(permit) => permit,
        Err(_) => return None,
    };
    let attempted = AtomicBool::new(false);
    let result = match tokio::time::timeout(
        BUDGET,
        diagnose_inner(
            db,
            config,
            auth,
            exact_id,
            caller_credential,
            observation,
            &attempted,
        ),
    )
    .await
    {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Some(Diagnostic::unknown(Outcome::Unavailable)),
        Err(_) => Some(Diagnostic::unknown(Outcome::Timeout)),
    };
    result.map(|mut result| {
        result.attempted = attempted.load(Ordering::Relaxed);
        result
    })
}

async fn diagnose_inner(
    db: &Database,
    config: &AppConfig,
    auth: &AuthUser,
    exact_id: &str,
    caller_credential: Option<CallerCredential<'_>>,
    observation: Observation,
    attempted: &AtomicBool,
) -> AppResult<Option<Diagnostic>> {
    let actor_id = auth.user_id.to_string();
    if !feature_flag_service::personal_flag_enabled(
        db,
        &actor_id,
        feature_flag_service::SERVICE_MONITORING_FLAG_KEY,
    )
    .await?
    {
        return Ok(None);
    }
    let Some(service) = authorized_service(db, auth, exact_id).await? else {
        return Ok(None);
    };
    // No requests to the monitoring service itself, including user-named aliases.
    let Some(endpoint) = super::service_history::collection::<UserEndpoint>(
        db,
        crate::models::user_endpoint::COLLECTION_NAME,
    )
    .find_one(doc! {"_id": &service.endpoint_id})
    .await?
    else {
        return Ok(None);
    };
    if same_origin(
        &endpoint.url,
        config.chrono_probe_url.as_deref().unwrap_or_default(),
    ) {
        return Ok(None);
    }
    let Some(credential) = caller_credential else {
        // There is deliberately no system-key fallback. The current status API
        // does not bind an observation to this credential, so it cannot prove
        // caller reachability and is not imported as secondary evidence either.
        return Ok(Some(Diagnostic::unknown(Outcome::NonDelegable)));
    };
    let admission = TokenBucketStore::admit_over_period(
        db,
        "invocation-diagnostic",
        &format!("{actor_id}:{exact_id}"),
        1,
        Duration::from_secs(10),
        1,
    )
    .await?;
    if !admission.allowed {
        return Ok(Some(Diagnostic::unknown(Outcome::RateLimited)));
    }
    let client = Client::for_caller(config, credential, exact_id, BUDGET)?;
    // The caller probe endpoint can discover paths when none is known. Automatic
    // diagnostics only use an already configured/verified health recipe.
    attempted.store(true, Ordering::Relaxed);
    let status = client.status().await?;
    if !known_health_path(&status.health) {
        return Ok(Some(Diagnostic::unknown(Outcome::NoHealthPath)));
    }
    let result = client.probe(None).await?;
    if result.health.path != status.health.path {
        return Ok(Some(Diagnostic::unknown(Outcome::Unavailable)));
    }
    Ok(Some(project(&result, observation)))
}

fn same_origin(left: &str, right: &str) -> bool {
    match (url::Url::parse(left), url::Url::parse(right)) {
        (Ok(left), Ok(right)) => left.origin() == right.origin(),
        _ => false,
    }
}

fn known_health_path(check: &CheckResult) -> bool {
    !check.path.is_empty()
        && !matches!(check.source, Source::None)
        && check.reason != "no_health_path"
}

fn recent(check: &CheckResult) -> bool {
    let now = Utc::now();
    check.checked_at.is_some_and(|at| {
        at >= now - chrono::Duration::seconds(60) && at <= now + chrono::Duration::seconds(5)
    })
}

fn project(result: &ProbeResult, observation: Observation) -> Diagnostic {
    let health = &result.health;
    if !recent(health) {
        return Diagnostic::unknown(Outcome::Unavailable);
    }
    let assessment = match health.reason.as_str() {
        "broker_error" => Assessment::BrokerError,
        "node_offline" => Assessment::NodeOffline,
        "timeout" => Assessment::Timeout,
        "no_health_path" => return Diagnostic::unknown(Outcome::NoHealthPath),
        _ => match health.status {
            CheckStatus::Healthy if health.reachable == Some(true) => {
                match result.readiness.as_ref() {
                    Some(check)
                        if check.configured == Some(false)
                            || matches!(check.status, CheckStatus::NotConfigured) =>
                    {
                        Assessment::OperationSpecificLikely
                    }
                    Some(check)
                        if recent(check)
                            && matches!(check.status, CheckStatus::NotReady)
                            && check.reachable == Some(true) =>
                    {
                        Assessment::DependencyUnavailable
                    }
                    None => Assessment::OperationSpecificLikely,
                    Some(check)
                        if recent(check)
                            && matches!(check.status, CheckStatus::Ready)
                            && check.reachable == Some(true) =>
                    {
                        Assessment::OperationSpecificLikely
                    }
                    Some(_) => Assessment::Unknown,
                }
            }
            CheckStatus::Unhealthy if health.reachable == Some(true) => {
                Assessment::HealthAssertionFailed
            }
            _ => Assessment::Unknown,
        },
    };
    Diagnostic {
        attempted: true,
        observation: if assessment == Assessment::Unknown {
            Observation::Unknown
        } else {
            observation
        },
        assessment,
        outcome: Outcome::Completed,
    }
}

#[cfg(test)]
pub(crate) mod tests;
