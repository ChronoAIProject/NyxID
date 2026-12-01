use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
    response::Response,
};
use bytes::Bytes;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::zoho_lark_transfer::{Preview, ResourceIdentity, Transfer, TransferScope},
    mw::auth::AuthUser,
    services::{
        assistant_upload_service::byte_budget::{self, ByteReservation},
        billing::{BillingIngress, route_inventory::BillingRoutePolicy},
        node_routing_service::NodeRoute,
        proxy_service::{self, ProxyTarget, UserServiceResolution},
    },
};

const MAX_FILE_BYTES: usize = 20 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 1024 * 1024;
const MAX_RECEIPT_BYTES: usize = 16 * 1024;
const LARK_UPLOAD: &str = "/drive/v1/files/upload_all";
const LARK_PREFLIGHT: &str = "/drive/v1/files/upload_prepare";

fn require_actor(auth: &AuthUser) -> AppResult<()> {
    super::require_transfer_actor(auth)?;
    if auth.execution_permission.is_some() {
        return Err(AppError::Forbidden(
            "Execution permissions for this caller do not cover attachment transfers".into(),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Leg {
    Zoho,
    Lark,
}

impl Leg {
    fn catalog_slug(self) -> &'static str {
        match self {
            Self::Zoho => "api-zoho-mail",
            Self::Lark => "api-lark",
        }
    }

    fn denied(self) -> AppError {
        AppError::Forbidden(
            match self {
                Self::Zoho => "The selected Zoho attachment or connection is not accessible",
                Self::Lark => {
                    "The selected Lark Drive folder or connection does not permit this transfer"
                }
            }
            .into(),
        )
    }

    fn unavailable(self) -> AppError {
        AppError::BadRequest(
            match self {
                Self::Zoho => "Zoho attachment metadata or download is unavailable",
                Self::Lark => "Lark Drive folder verification is unavailable",
            }
            .into(),
        )
    }

    fn refusal(self, error: AppError) -> AppError {
        if matches!(
            error,
            AppError::NodeHttpSignatureUnsupported
                | AppError::NodeOffline(_)
                | AppError::AssistantTurnRequired
        ) {
            return error;
        }
        if matches!(
            error.status_code(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        ) {
            self.denied()
        } else {
            self.unavailable()
        }
    }

    fn allows_base(self, base: &str) -> bool {
        let base = base.trim_end_matches('/');
        #[cfg(test)]
        if url::Url::parse(base).is_ok_and(|url| {
            url.scheme() == "http"
                && url.host_str() == Some("127.0.0.1")
                && url.port().is_some()
                && url.query().is_none()
                && url.fragment().is_none()
                && matches!(
                    (self, url.path()),
                    (Self::Zoho, "/api") | (Self::Lark, "/open-apis")
                )
        }) {
            return true;
        }
        match self {
            Self::Zoho => [
                "zoho.com",
                "zoho.eu",
                "zoho.in",
                "zoho.com.au",
                "zoho.jp",
                "zohocloud.ca",
                "zoho.sa",
                "zoho.com.cn",
            ]
            .iter()
            .any(|region| base == format!("https://mail.{region}/api")),
            Self::Lark => base == "https://open.larksuite.com/open-apis",
        }
    }
}

#[derive(Clone)]
pub(crate) struct ExactRequest {
    leg: Leg,
    connection: String,
    binding: String,
    method: Method,
    path: String,
    query: Option<String>,
    source: Option<(String, String, String)>,
    dispatch: Option<DispatchAttempt>,
    node_id: Option<String>,
}

#[derive(Clone)]
struct DispatchAttempt {
    owner: String,
    id: String,
    attempt: String,
    evidence: SendEvidence,
}

#[derive(Clone, Default)]
pub(super) struct SendEvidence(Arc<AtomicBool>);

impl SendEvidence {
    pub(super) fn possible_send(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl ExactRequest {
    pub(crate) fn is_upload_all(&self) -> bool {
        self.dispatch.is_some()
            && matches!(self.leg, Leg::Lark)
            && self.method == Method::POST
            && self.path == LARK_UPLOAD
    }

    pub(crate) fn reject_before_dispatch(&self) {
        if let Some(dispatch) = &self.dispatch {
            dispatch.evidence.0.store(false, Ordering::Release);
        }
    }

    /// Called only after the real transport finishes request preparation and
    /// final authority checks, immediately before its send/enqueue boundary.
    pub(crate) async fn begin_dispatch(&self, state: &AppState) -> AppResult<()> {
        if let Some(dispatch) = &self.dispatch {
            super::begin_dispatch(state, &dispatch.owner, &dispatch.id, &dispatch.attempt).await?;
            dispatch.evidence.0.store(true, Ordering::Release);
        }
        Ok(())
    }

    pub(crate) fn verify_resolution(&self, resolution: &UserServiceResolution) -> AppResult<()> {
        if resolution.user_service_id != self.connection
            || connection_binding(self.leg, resolution)? != self.binding
        {
            return Err(self.leg.denied());
        }
        Ok(())
    }

    pub(crate) fn verify_target(
        &self,
        target: &ProxyTarget,
        method: &Method,
        path: &str,
        query: Option<&str>,
    ) -> AppResult<()> {
        if !self.leg.allows_base(&target.base_url)
            || target.catalog_slug.as_deref() != Some(self.leg.catalog_slug())
            || target.target_id.is_some()
            || self.method != *method
            || self.path.trim_start_matches('/') != path.trim_start_matches('/')
            || self.query.as_deref() != query
        {
            return Err(self.leg.denied());
        }
        Ok(())
    }

    pub(crate) fn pin_node_route(&self, route: Option<&mut NodeRoute>) -> AppResult<()> {
        match (self.node_id.as_deref(), route) {
            (None, None) => Ok(()),
            (Some(expected), Some(route)) if expected == route.node_id.as_str() => {
                route.fallback_node_ids.clear();
                Ok(())
            }
            _ => Err(AppError::NodeOffline(
                "The selected attachment transfer node is unavailable".into(),
            )),
        }
    }

    pub(crate) fn pin_node_request(
        &self,
        request: &mut crate::services::node_ws_manager::NodeProxyRequest,
    ) -> AppResult<()> {
        let base = url::Url::parse(request.base_url.trim_end_matches('/'))
            .map_err(|_| self.leg.denied())?;
        // The signed destination transport uses the origin as its base and
        // requires that the node return redirects rather than follow them.
        request.base_url = base.origin().ascii_serialization();
        request.path = format!("{}/{}", base.path(), request.path.trim_start_matches('/')).into();
        request.target_id = Some("nyxid:zoho-lark-transfer".into());
        Ok(())
    }

    pub(crate) fn revalidate<'a>(
        &'a self,
        state: &'a AppState,
        auth: &'a AuthUser,
    ) -> futures::future::BoxFuture<'a, AppResult<()>> {
        Box::pin(async move {
            #[cfg(test)]
            if self.dispatch.is_some() {
                tests::before_upload_guard().await;
            }
            require_actor(auth)?;
            if let Some((id, binding, path)) = &self.source {
                let source = BoundConnection::resolve(state, auth, Leg::Zoho, id).await?;
                if source.binding != *binding {
                    return Err(Leg::Zoho.denied());
                }
                source
                    .require_live_policy(state, auth, &Method::GET, path)
                    .await?;
            }
            let current = BoundConnection::resolve(state, auth, self.leg, &self.connection).await?;
            if current.binding != self.binding {
                return Err(self.leg.denied());
            }
            current
                .require_live_policy(state, auth, &self.method, &self.path)
                .await?;
            if let Some(chat) = auth.assistant_chat.as_deref() {
                // The normal proxy turn gate can be rollout-dependent. This
                // specific confirmed transfer always fences the persisted turn.
                super::chat::require_current_turn(&state.db, chat).await?;
            }
            if let Some(dispatch) = &self.dispatch {
                super::require_live_attempt(
                    &state.db,
                    &dispatch.owner,
                    &dispatch.id,
                    &dispatch.attempt,
                )
                .await?;
            }
            Ok(())
        })
    }
}

struct BoundConnection {
    leg: Leg,
    connection: String,
    slug: String,
    binding: String,
    namespace: String,
    policy_service_id: String,
    source_fence: Option<(String, String, String)>,
    dispatch: Option<DispatchAttempt>,
    node_id: Option<String>,
}

impl BoundConnection {
    async fn resolve(
        state: &AppState,
        auth: &AuthUser,
        leg: Leg,
        connection: &str,
    ) -> AppResult<Self> {
        if !auth.allow_all_services && !auth.allowed_service_ids.iter().any(|id| id == connection) {
            return Err(leg.denied());
        }
        let resolved = proxy_service::read_proxy_authority_snapshot_by_user_service_id(
            &state.db,
            &state.encryption_keys,
            &auth.user_id.to_string(),
            connection,
            None,
        )
        .await
        .map_err(|error| leg.refusal(error))?
        .ok_or_else(|| leg.denied())?;
        if resolved.org_routing.is_some() {
            return Err(leg.denied());
        }
        Ok(Self {
            leg,
            connection: connection.to_owned(),
            slug: resolved.target.service.slug.clone(),
            binding: connection_binding(leg, &resolved)?,
            namespace: resolved.target.base_url.trim_end_matches('/').to_owned(),
            policy_service_id: resolved.target.service.id.clone(),
            source_fence: None,
            dispatch: None,
            node_id: resolved.node_id,
        })
    }

    async fn require_live_policy(
        &self,
        state: &AppState,
        auth: &AuthUser,
        method: &Method,
        path: &str,
    ) -> AppResult<()> {
        let owner = auth.user_id.to_string();
        let operation = crate::services::operation_descriptor::build_http_descriptor(
            method.as_str(),
            path,
            None,
        );
        let policy = crate::services::approval_service::resolve_org_aware_approval(
            &state.db,
            &owner,
            &owner,
            &self.policy_service_id,
            &operation,
            false,
            auth.api_key_id.as_deref(),
        )
        .await?;
        if policy.effect == crate::models::service_approval_config::ApprovalEffect::Deny {
            return Err(self.leg.denied());
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn request(
        &self,
        state: &AppState,
        auth: &AuthUser,
        method: Method,
        path: &str,
        query: Option<&str>,
        content_type: Option<&str>,
        body: Body,
    ) -> AppResult<Response> {
        require_actor(auth)?;
        let mut url = format!("{path}?_nyxid_via={}", self.connection);
        if let Some(query) = query {
            url.push('&');
            url.push_str(query);
        }
        let accept = if matches!(self.leg, Leg::Zoho) && path.contains("/attachments/") {
            "application/octet-stream"
        } else {
            "application/json"
        };
        let mut request = Request::builder()
            .method(method.clone())
            .uri(url)
            .header(header::ACCEPT, accept)
            .header(header::ACCEPT_ENCODING, "identity");
        if let Some(content_type) = content_type {
            request = request.header(header::CONTENT_TYPE, content_type);
        }
        let mut request = request.body(body).map_err(|_| self.leg.unavailable())?;
        request
            .extensions_mut()
            .insert(BillingRoutePolicy::Metered(BillingIngress::Proxy));
        request.extensions_mut().insert(ExactRequest {
            leg: self.leg,
            connection: self.connection.clone(),
            binding: self.binding.clone(),
            method,
            path: path.to_owned(),
            query: query.map(str::to_owned),
            source: self.source_fence.clone(),
            dispatch: self.dispatch.clone(),
            node_id: self.node_id.clone(),
        });
        crate::handlers::proxy::proxy_request_by_slug_boxed(
            state,
            auth,
            &self.slug,
            path,
            request,
            &mut String::new(),
        )
        .await
    }
}

fn connection_binding(leg: Leg, resolved: &UserServiceResolution) -> AppResult<String> {
    let target = &resolved.target;
    if target.catalog_slug.as_deref() != Some(leg.catalog_slug())
        || !leg.allows_base(&target.base_url)
        || resolved.master_credential
        || resolved.is_auto_connected
        || resolved.pool_selection.is_some()
        || resolved.api_key_id.is_none()
        || target.auth_method != "bearer"
        || !target.auth_key_name.eq_ignore_ascii_case("authorization")
        || !matches!(
            (leg, target.service.auth_scheme.as_deref()),
            (Leg::Zoho, Some("Zoho-oauthtoken")) | (Leg::Lark, None | Some("Bearer"))
        )
        || target.service.inference.is_some()
        || target.service.forward_access_token
        || target.service.inject_delegation_token
        || target.service.identity_propagation_mode != "none"
        || !target.service.destination_targets.is_empty()
        || !target.catalog_headers().is_empty()
        || !target.user_service_default_headers.is_empty()
    {
        return Err(leg.denied());
    }
    let fields = (
        &resolved.user_service_id,
        &target.service.id,
        &target.service.slug,
        &target.base_url,
        &target.connection_id,
        &resolved.api_key_id,
        resolved.credential_epoch,
        &resolved.node_id,
        &target.service.proxy_operation_policy,
        resolved
            .org_routing
            .as_ref()
            .map(|route| &route.org_user_id),
        resolved
            .org_routing
            .as_ref()
            .map(|route| &route.membership_id),
    );
    let bytes = serde_json::to_vec(&fields).map_err(|_| leg.unavailable())?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn validate_scope(scope: &TransferScope) -> AppResult<()> {
    let uuid =
        |value: &str| uuid::Uuid::parse_str(value).is_ok_and(|uuid| uuid.to_string() == value);
    let number = |value: &str| {
        value
            .parse::<u64>()
            .is_ok_and(|number| number.to_string() == value && number > 0)
    };
    if !uuid(&scope.source_connection_id)
        || !uuid(&scope.destination_connection_id)
        || !number(&scope.account_id)
        || !number(&scope.folder_id)
        || !number(&scope.message_id)
        || !number(&scope.attachment_id)
        || !valid_token(&scope.destination_folder_token)
        || scope.destination_folder_token.eq_ignore_ascii_case("root")
    {
        return Err(AppError::BadRequest(
            "Select a valid Zoho attachment and Lark Drive folder".into(),
        ));
    }
    Ok(())
}

fn message_path(scope: &TransferScope) -> String {
    format!(
        "/accounts/{}/folders/{}/messages/{}",
        scope.account_id, scope.folder_id, scope.message_id
    )
}

#[derive(Deserialize)]
struct ZohoStatus {
    code: u16,
}

#[derive(Deserialize)]
struct ZohoMetadata {
    status: ZohoStatus,
    data: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZohoMessage {
    message_id: String,
    attachments: Vec<ZohoAttachment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZohoAttachment {
    attachment_id: String,
    attachment_name: String,
    attachment_size: usize,
}

fn safe_filename(name: &str) -> bool {
    !name.trim().is_empty()
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
        && name.chars().count() <= 250
}

fn parse_zoho_metadata(body: &[u8], scope: &TransferScope) -> AppResult<(String, usize)> {
    let result: ZohoMetadata = serde_json::from_slice(body).map_err(|_| Leg::Zoho.unavailable())?;
    if matches!(result.status.code, 400 | 401 | 403 | 404) {
        return Err(Leg::Zoho.denied());
    }
    if result.status.code != 200 {
        return Err(Leg::Zoho.unavailable());
    }
    let data = result.data.ok_or_else(|| Leg::Zoho.denied())?;
    let data: ZohoMessage = serde_json::from_value(data).map_err(|_| Leg::Zoho.unavailable())?;
    if data.message_id != scope.message_id {
        return Err(Leg::Zoho.denied());
    }
    let mut matches = data
        .attachments
        .into_iter()
        .filter(|row| row.attachment_id == scope.attachment_id);
    let row = matches
        .next()
        .filter(|_| matches.next().is_none())
        .ok_or_else(|| Leg::Zoho.denied())?;
    if !safe_filename(&row.attachment_name) || row.attachment_size > MAX_FILE_BYTES {
        return Err(AppError::BadRequest(
            "The attachment name or size is outside the Lark Drive upload limits".into(),
        ));
    }
    Ok((row.attachment_name, row.attachment_size))
}

async fn metadata_body(leg: Leg, result: AppResult<Response>, limit: usize) -> AppResult<Bytes> {
    let response = result.map_err(|error| leg.refusal(error))?;
    let status = response.status();
    if matches!(
        response.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ) {
        return Err(leg.denied());
    }
    let bytes = to_bytes(response.into_body(), limit)
        .await
        .map_err(|_| leg.unavailable())?;
    if status != StatusCode::OK {
        let denied = match leg {
            Leg::Lark => serde_json::from_slice::<LarkResult>(&bytes)
                .is_ok_and(|result| lark_permission_denied(status, result.code)),
            Leg::Zoho if status == StatusCode::BAD_REQUEST => {
                serde_json::from_slice::<ZohoMetadata>(&bytes)
                    .is_ok_and(|result| matches!(result.status.code, 400 | 401 | 403 | 404))
            }
            Leg::Zoho => false,
        };
        return Err(if denied {
            leg.denied()
        } else {
            leg.unavailable()
        });
    }
    Ok(bytes)
}

async fn attachment_metadata(
    state: &AppState,
    auth: &AuthUser,
    source: &BoundConnection,
    scope: &TransferScope,
) -> AppResult<(String, usize)> {
    let response = source
        .request(
            state,
            auth,
            Method::GET,
            &format!("{}/attachmentinfo", message_path(scope)),
            None,
            None,
            Body::empty(),
        )
        .await;
    let body = metadata_body(Leg::Zoho, response, MAX_METADATA_BYTES).await?;
    parse_zoho_metadata(&body, scope)
}

#[derive(Deserialize)]
struct LarkResult {
    code: i64,
    data: Option<serde_json::Value>,
}

fn lark_permission_denied(status: StatusCode, code: i64) -> bool {
    let documented = match code {
        1061003 => StatusCode::NOT_FOUND,
        1061041 | 1061044 => StatusCode::BAD_REQUEST,
        1061004 | 1061073 | 1061500 => StatusCode::FORBIDDEN,
        _ => return false,
    };
    status == StatusCode::OK || status == documented
}

impl LarkResult {
    fn permitted<T: serde::de::DeserializeOwned>(self) -> AppResult<T> {
        match self.code {
            0 => self
                .data
                .and_then(|data| serde_json::from_value(data).ok())
                .ok_or_else(|| Leg::Lark.unavailable()),
            code if lark_permission_denied(StatusCode::OK, code) => Err(Leg::Lark.denied()),
            _ => Err(Leg::Lark.unavailable()),
        }
    }
}

#[derive(Deserialize)]
struct LarkPreparation {
    upload_id: String,
}

#[derive(Deserialize)]
struct LarkReceipt {
    file_token: String,
}

async fn folder_visible(
    state: &AppState,
    auth: &AuthUser,
    destination: &BoundConnection,
    scope: &TransferScope,
) -> AppResult<()> {
    let query = format!(
        "folder_token={}&page_size=1",
        scope.destination_folder_token
    );
    let response = destination
        .request(
            state,
            auth,
            Method::GET,
            "/drive/v1/files",
            Some(&query),
            None,
            Body::empty(),
        )
        .await;
    let bytes = metadata_body(Leg::Lark, response, MAX_METADATA_BYTES).await?;
    let result: LarkResult = serde_json::from_slice(&bytes).map_err(|_| Leg::Lark.unavailable())?;
    result.permitted::<serde::de::IgnoredAny>()?;
    Ok(())
}

pub(super) async fn preview(
    state: &AppState,
    auth: &AuthUser,
    scope: &TransferScope,
) -> AppResult<(Preview, ResourceIdentity)> {
    require_actor(auth)?;
    validate_scope(scope)?;
    let source =
        BoundConnection::resolve(state, auth, Leg::Zoho, &scope.source_connection_id).await?;
    let destination =
        BoundConnection::resolve(state, auth, Leg::Lark, &scope.destination_connection_id).await?;
    let (filename, size) = attachment_metadata(state, auth, &source, scope).await?;
    folder_visible(state, auth, &destination, scope).await?;
    let resource = ResourceIdentity {
        source_namespace: source.namespace.clone(),
        destination_namespace: destination.namespace.clone(),
        account_id: scope.account_id.clone(),
        message_id: scope.message_id.clone(),
        attachment_id: scope.attachment_id.clone(),
        destination_folder_token: scope.destination_folder_token.clone(),
    };
    Ok((
        Preview {
            filename,
            size,
            source_binding: source.binding,
            destination_binding: destination.binding,
        },
        resource,
    ))
}

async fn verify_upload_permission(
    state: &AppState,
    auth: &AuthUser,
    destination: &BoundConnection,
    scope: &TransferScope,
    reviewed: &Preview,
) -> AppResult<()> {
    // Lark's preparation API requires edit permission on the exact folder. It
    // creates an expiring upload session and accepts only metadata. Upload All
    // independently enforces the permission when it creates the Drive file.
    let request_body = serde_json::json!({
        "file_name": reviewed.filename,
        "parent_type": "explorer",
        "parent_node": scope.destination_folder_token,
        "size": reviewed.size,
    });
    let response = destination
        .request(
            state,
            auth,
            Method::POST,
            LARK_PREFLIGHT,
            None,
            Some("application/json; charset=utf-8"),
            Body::from(request_body.to_string()),
        )
        .await;
    let bytes = metadata_body(Leg::Lark, response, MAX_RECEIPT_BYTES).await?;
    let result: LarkResult = serde_json::from_slice(&bytes).map_err(|_| Leg::Lark.unavailable())?;
    if !valid_token(&result.permitted::<LarkPreparation>()?.upload_id) {
        return Err(Leg::Lark.unavailable());
    }
    Ok(())
}

pub(super) struct PreparedUpload {
    scope: TransferScope,
    reviewed: Preview,
    body: Bytes,
    content_type: String,
    _reservation: ByteReservation,
}

pub(super) enum UploadOutcome {
    Succeeded { file_token: String },
    Rejected(AppError),
    Uncertain,
}

pub(super) async fn prepare_upload(
    state: &AppState,
    auth: &AuthUser,
    scope: &TransferScope,
    reviewed: &Preview,
) -> AppResult<PreparedUpload> {
    require_actor(auth)?;
    validate_scope(scope)?;
    let source =
        BoundConnection::resolve(state, auth, Leg::Zoho, &scope.source_connection_id).await?;
    let destination =
        BoundConnection::resolve(state, auth, Leg::Lark, &scope.destination_connection_id).await?;
    if source.binding != reviewed.source_binding {
        return Err(Leg::Zoho.denied());
    }
    if destination.binding != reviewed.destination_binding {
        return Err(Leg::Lark.denied());
    }
    let (filename, size) = attachment_metadata(state, auth, &source, scope).await?;
    if filename != reviewed.filename || size != reviewed.size {
        return Err(AppError::Conflict(
            "The selected attachment changed. Review it again.".into(),
        ));
    }
    // Cover both in-process copies and the signed node frame's base64 copies.
    // Even an empty file needs room for the multipart envelope.
    let reservation = tokio::time::timeout(
        Duration::from_millis(100),
        byte_budget::reserve(size * 3 + 4096),
    )
    .await
    .map_err(|_| AppError::ServiceConcurrencyLimited)??;
    let response = source
        .request(
            state,
            auth,
            Method::GET,
            &format!(
                "{}/attachments/{}",
                message_path(scope),
                scope.attachment_id
            ),
            None,
            None,
            Body::empty(),
        )
        .await;
    let payload = download_bytes(response, size).await?;
    let (body, content_type) = multipart(scope, reviewed, &payload)?;
    if body.len() > state.config.proxy_max_body_size {
        return Err(AppError::RequestBodyTooLarge {
            max_bytes: state.config.proxy_max_body_size,
            context: "Lark Drive transfer".into(),
        });
    }
    Ok(PreparedUpload {
        scope: scope.clone(),
        reviewed: reviewed.clone(),
        body,
        content_type,
        _reservation: reservation,
    })
}

async fn download_bytes(response: AppResult<Response>, size: usize) -> AppResult<Bytes> {
    let response = response.map_err(|error| Leg::Zoho.refusal(error))?;
    if matches!(
        response.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ) {
        return Err(Leg::Zoho.denied());
    }
    let disposition = response
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("attachment"));
    let octet_stream = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| {
            value
                .trim()
                .eq_ignore_ascii_case("application/octet-stream")
        });
    let identity = response
        .headers()
        .get(header::CONTENT_ENCODING)
        .is_none_or(|value| value.as_bytes().eq_ignore_ascii_case(b"identity"));
    if !(disposition || octet_stream) || !identity {
        return Err(Leg::Zoho.unavailable());
    }
    let payload = metadata_body(Leg::Zoho, Ok(response), size).await?;
    if payload.len() != size {
        return Err(Leg::Zoho.unavailable());
    }
    Ok(payload)
}

fn multipart(
    scope: &TransferScope,
    reviewed: &Preview,
    payload: &[u8],
) -> AppResult<(Bytes, String)> {
    crate::services::lark_attachment_tool::multipart::encode_drive(
        &reviewed.filename,
        &scope.destination_folder_token,
        payload,
    )
}

impl PreparedUpload {
    pub(super) async fn send(
        self,
        state: &AppState,
        auth: &AuthUser,
        attempt: &Transfer,
        evidence: &SendEvidence,
    ) -> UploadOutcome {
        let checked = async {
            require_actor(auth)?;
            let source =
                BoundConnection::resolve(state, auth, Leg::Zoho, &self.scope.source_connection_id)
                    .await?;
            let mut destination = BoundConnection::resolve(
                state,
                auth,
                Leg::Lark,
                &self.scope.destination_connection_id,
            )
            .await?;
            if source.binding != self.reviewed.source_binding {
                return Err(Leg::Zoho.denied());
            }
            if destination.binding != self.reviewed.destination_binding {
                return Err(Leg::Lark.denied());
            }
            let (filename, size) = attachment_metadata(state, auth, &source, &self.scope).await?;
            if filename != self.reviewed.filename || size != self.reviewed.size {
                return Err(AppError::Conflict(
                    "The selected attachment changed. Review it again.".into(),
                ));
            }
            verify_upload_permission(state, auth, &destination, &self.scope, &self.reviewed)
                .await?;
            let source =
                BoundConnection::resolve(state, auth, Leg::Zoho, &self.scope.source_connection_id)
                    .await?;
            if source.binding != self.reviewed.source_binding {
                return Err(Leg::Zoho.denied());
            }
            destination.source_fence = Some((
                source.connection,
                source.binding,
                format!(
                    "{}/attachments/{}",
                    message_path(&self.scope),
                    self.scope.attachment_id
                ),
            ));
            destination.dispatch = Some(DispatchAttempt {
                owner: attempt.user_id.clone(),
                id: attempt.id.clone(),
                attempt: attempt.attempt.clone().ok_or_else(|| {
                    AppError::Conflict("Transfer dispatch is no longer active".into())
                })?,
                evidence: evidence.clone(),
            });
            Ok(destination)
        }
        .await;
        let destination = match checked {
            Ok(destination) => destination,
            Err(error) => return UploadOutcome::Rejected(error),
        };

        let response = destination
            .request(
                state,
                auth,
                Method::POST,
                LARK_UPLOAD,
                None,
                Some(&self.content_type),
                Body::from(self.body),
            )
            .await;
        finish_upload(response, evidence).await
    }
}

async fn finish_upload(response: AppResult<Response>, evidence: &SendEvidence) -> UploadOutcome {
    if !evidence.possible_send() {
        // Local responses as well as errors can precede the transport. The
        // exact request cannot write without crossing its durable wire guard.
        return UploadOutcome::Rejected(response.err().unwrap_or_else(|| Leg::Lark.unavailable()));
    }
    interpret_upload(response).await
}

async fn interpret_upload(response: AppResult<Response>) -> UploadOutcome {
    let Ok(response) = response else {
        return UploadOutcome::Uncertain;
    };
    let status = response.status();
    let Ok(bytes) = to_bytes(response.into_body(), MAX_RECEIPT_BYTES).await else {
        return UploadOutcome::Uncertain;
    };
    let Ok(result) = serde_json::from_slice::<LarkResult>(&bytes) else {
        return UploadOutcome::Uncertain;
    };
    if lark_permission_denied(status, result.code)
        && result
            .data
            .as_ref()
            .is_none_or(|data| data.is_object() && data.get("file_token").is_none())
    {
        return UploadOutcome::Rejected(Leg::Lark.denied());
    }
    if status == StatusCode::OK
        && result.code == 0
        && let Ok(receipt) = result.permitted::<LarkReceipt>()
        && valid_token(&receipt.file_token)
    {
        return UploadOutcome::Succeeded {
            file_token: receipt.file_token,
        };
    }
    // Upload All exposes the new file identity only in its successful response.
    // A missing identity cannot be recovered from a filename or a folder listing.
    UploadOutcome::Uncertain
}

#[cfg(test)]
#[path = "provider_tests.rs"]
pub(crate) mod tests;
