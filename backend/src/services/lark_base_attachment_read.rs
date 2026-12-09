//! Ephemeral document reads through a selected Lark/Feishu user OAuth connection.
use std::time::Duration;

use mongodb::{Database, bson::doc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    crypto::aes::EncryptionKeys,
    errors::{AppError, AppResult},
    models::{
        agent_operation_scope::OperationScopes,
        api_key::ApiKey,
        downstream_service::DownstreamService,
        service_endpoint::{ExecutionKind, PublicationState, ServiceEndpoint},
        user_api_key::UserApiKey,
        user_endpoint::UserEndpoint,
    },
};

use super::{
    agent_operation_scope_service as scopes,
    assistant_acknowledgement_service::ChatAuthority,
    assistant_service_execution::{Admission, HttpEgressGuard},
    attachment_extraction::{self, MAX_BYTES},
    lark_attachment_tool::{self, Projection},
    mcp_service::{self, McpToolEndpoint, McpToolService, McpToolSource},
    proxy_authorization::CanonicalPath,
    proxy_service as proxy,
};

pub(crate) const OPERATION: &str = "bitable_attachment_read";
pub(crate) const PATH: &str = "/nyxid/managed/bitable/apps/{app_token}/tables/{table_id}/records/{record_id}/fields/{field_id}/attachment";
pub(crate) const DEADLINE: Duration = Duration::from_secs(30);
const METADATA_LIMIT: usize = 2 * 1024 * 1024;
const EXTRA_LIMIT: usize = 8 * 1024;

pub(crate) fn candidate(endpoint: &McpToolEndpoint) -> bool {
    endpoint.name == OPERATION
        || endpoint
            .path
            .trim_start_matches('/')
            .trim_start_matches("open-apis/")
            == PATH.trim_start_matches('/')
}

pub(crate) fn is_reader_path(path: &str) -> bool {
    matches!(
        path.trim_start_matches('/')
            .split('/')
            .collect::<Vec<_>>()
            .as_slice(),
        [
            "nyxid",
            "managed",
            "bitable",
            "apps",
            _,
            "tables",
            _,
            "records",
            _,
            "fields",
            _,
            "attachment"
        ]
    )
}

fn origin(slug: &str) -> Option<&'static str> {
    match slug {
        "api-lark" => Some("https://open.larksuite.com"),
        "api-feishu" => Some("https://open.feishu.cn"),
        _ => None,
    }
}

fn official_base(slug: &str, base: &str) -> bool {
    let Some(expected) = origin(slug) else {
        return false;
    };
    let base = base.trim_end_matches('/');
    let official = base == format!("{expected}/open-apis");
    #[cfg(test)]
    let official = official
        || reqwest::Url::parse(base).is_ok_and(|url| {
            url.scheme() == "http"
                && url.host_str() == Some("127.0.0.1")
                && url.port().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path() == "/open-apis"
        });
    official
}

pub(crate) fn trusted(catalog: Option<&DownstreamService>, endpoint: &McpToolEndpoint) -> bool {
    let Some(catalog) = catalog.filter(|catalog| {
        catalog.created_by == "system"
            && !catalog.tools_manager_created
            && official_base(&catalog.slug, &catalog.base_url)
    }) else {
        return false;
    };
    let Some(spec) = super::catalog_spec_registry::spec_for_slug(&catalog.slug) else {
        return false;
    };
    if spec["paths"][PATH]["get"]["x-nyxid-managed-operation"]
        != json!({"kind":"lark_bitable_attachment_read","version":1})
        || endpoint.name != OPERATION
        || endpoint.method != "GET"
        || endpoint.path != PATH
    {
        return false;
    }
    super::catalog_spec_sync::destination_endpoint_inputs(catalog, &spec)
        .ok()
        .and_then(|inputs| inputs.into_iter().find(|input| input.name == OPERATION))
        .is_some_and(|expected| {
            expected.response == endpoint.response
                && lark_attachment_tool::inputs(endpoint)
                    == lark_attachment_tool::inputs(&McpToolEndpoint {
                        method: expected.method,
                        path: expected.path,
                        parameters: expected.parameters,
                        target_id: expected.target_id,
                        request_content_type: expected.request_content_type,
                        request_body_schema: expected.request_body_schema,
                        request_body_required: expected.request_body_required,
                        async_operation: expected.async_operation,
                        ..Default::default()
                    })
        })
}

/// A normal catalog add persists its default hosted spec URL. Only that
/// exact compiled member can rebind the reader; other mounted specs retain
/// their ordinary discovery behavior and cannot author this capability.
pub(crate) fn catalog_spec_binding(catalog: &DownstreamService, mounted: Option<&str>) -> bool {
    let Some(mounted) = mounted else {
        return true;
    };
    if catalog.openapi_spec_url.as_deref() != Some(mounted) {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(mounted) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && super::catalog_spec_registry::spec_path_for_slug(&catalog.slug).as_deref()
            == Some(url.path())
}

pub(crate) fn append_catalog_operation<'a>(
    published: &mut Vec<McpToolEndpoint>,
    rows: &[&'a ServiceEndpoint],
    catalog: Option<&DownstreamService>,
    mounted: Option<&str>,
) -> Option<&'a ServiceEndpoint> {
    let catalog = catalog.filter(|catalog| {
        catalog.is_active
            && catalog.created_by == "system"
            && !catalog.tools_manager_created
            && official_base(&catalog.slug, &catalog.base_url)
            && catalog_spec_binding(catalog, mounted)
    })?;
    // Parsed descriptors never supply the managed endpoint identity. Replace
    // only this reader with its genuine published row and durable generation.
    published.retain(|endpoint| !candidate(endpoint));
    let mut matching = rows.iter().copied().filter(|row| row.name == OPERATION);
    let row = matching.next()?;
    if matching.next().is_some()
        || !row.is_active
        || row.service_id != catalog.id
        || row.publication != PublicationState::Published
        || row.operation_generation <= 0
        || row.execution != ExecutionKind::HttpOperation
    {
        return None;
    }
    let mut endpoint = mcp_service::service_endpoints_to_mcp(&[row]).pop()?;
    if !trusted(Some(catalog), &endpoint) {
        return None;
    }
    endpoint.attachment_input = Some(Projection::BaseAttachmentRead);
    published.push(endpoint);
    Some(row)
}

fn eligible_chat(chat: Option<&ChatAuthority>) -> Option<&ChatAuthority> {
    chat.filter(|chat| {
        chat.turn_live
            && !chat.turn_stopped
            && !chat.guest
            && !chat.collaboration_thread
            && chat.turn_id.is_some()
    })
}

fn selected(
    scopes: &OperationScopes,
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
) -> bool {
    scopes.get(&service.service_id).is_some_and(|scope| {
        scope
            .operations
            .iter()
            .any(|operation| operation.endpoint_id.as_deref() == Some(&endpoint.endpoint_id))
    }) && scopes::endpoint_visible(scopes, service, endpoint)
}

pub(crate) async fn filter_discovery(
    db: &Database,
    chat: Option<&ChatAuthority>,
    granted: &OperationScopes,
    services: &mut [McpToolService],
) -> AppResult<()> {
    for service in services {
        let keep = if eligible_chat(chat).is_some() {
            match service.endpoints.iter().find(|endpoint| {
                matches!(
                    endpoint.attachment_input,
                    Some(Projection::BaseAttachmentRead)
                ) && selected(granted, service, endpoint)
            }) {
                Some(endpoint) => match live_contract(db, service, endpoint).await {
                    Ok(_) => true,
                    Err(AppError::Forbidden(_)) => false,
                    Err(error) => return Err(error),
                },
                None => false,
            }
        } else {
            false
        };
        if !keep {
            service.endpoints.retain(|endpoint| !candidate(endpoint));
        }
    }
    Ok(())
}

pub(crate) fn forbidden() -> AppError {
    AppError::Forbidden("LARK_ATTACHMENT_GRANT_REQUIRED: Select this read operation on an active Lark or Feishu user OAuth connection for a live owner turn.".into())
}

pub(crate) fn timeout() -> AppError {
    invalid("TIMEOUT", "The Lark attachment read exceeded 30 seconds.")
}

fn invalid(code: &str, message: &str) -> AppError {
    AppError::BadRequest(format!("{code}: {message}"))
}

fn provider_invalid() -> AppError {
    invalid(
        "LARK_INVALID_RESPONSE",
        "Lark returned an unusable response.",
    )
}

fn file_too_large() -> AppError {
    invalid("FILE_TOO_LARGE", "The attachment exceeds 20 MiB.")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Arguments {
    app_token: String,
    table_id: String,
    record_id: String,
    field_id: String,
    file_token: Option<String>,
    #[serde(default = "first")]
    page: usize,
    #[serde(default = "first")]
    chunk: usize,
    #[serde(skip)]
    pub(crate) principal: Option<Principal>,
}

fn first() -> usize {
    1
}

fn token(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

impl Arguments {
    pub(crate) fn parse(
        value: Value,
        chat: Option<&ChatAuthority>,
        granted: &OperationScopes,
        service: &McpToolService,
        endpoint: &McpToolEndpoint,
    ) -> AppResult<Self> {
        if eligible_chat(chat).is_none()
            || !matches!(
                endpoint.attachment_input,
                Some(Projection::BaseAttachmentRead)
            )
            || !selected(granted, service, endpoint)
        {
            return Err(forbidden());
        }
        let args: Self = serde_json::from_value(value).map_err(|_| Self::invalid())?;
        if [
            &args.app_token,
            &args.table_id,
            &args.record_id,
            &args.field_id,
        ]
        .into_iter()
        .any(|value| !token(value))
            || args
                .file_token
                .as_deref()
                .is_some_and(|value| !token(value))
            || args.page == 0
            || args.chunk == 0
        {
            return Err(Self::invalid());
        }
        Ok(args)
    }

    fn invalid() -> AppError {
        invalid(
            "INVALID_ARGUMENTS",
            "Use Base, table, record and field IDs, an optional file token, and one-based page and chunk numbers.",
        )
    }
}

#[derive(PartialEq, Eq)]
pub(crate) struct Principal {
    pub id: String,
    pub epoch: i64,
}

struct Connection {
    principal: Principal,
    base: String,
}

async fn live_contract(
    db: &Database,
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
) -> AppResult<Connection> {
    let McpToolSource::UserManaged {
        user_service_id,
        catalog_service_id: Some(catalog_id),
        effective_owner_id,
        node_id: None,
        has_server_credential: true,
    } = &service.source
    else {
        return Err(forbidden());
    };
    let generation =
        mcp_service::producer_operation_generation(service, endpoint).ok_or_else(forbidden)?;
    let catalog = db
        .collection::<DownstreamService>("downstream_services")
        .find_one(doc! {"_id":catalog_id,"is_active":true})
        .await?
        .ok_or_else(forbidden)?;
    let provider = catalog
        .provider_config_id
        .as_deref()
        .ok_or_else(forbidden)?;
    let connection = super::user_service_service::find_user_service_by_id(db, user_service_id)
        .await?
        .filter(|row| {
            row.is_active
                && row.user_id == *effective_owner_id
                && row.catalog_service_id.as_deref() == Some(catalog_id)
                && row.node_id.is_none()
                && super::platform_key_service::binding(row) == "user"
                && row.auth_method == "bearer"
                && row.auth_key_name.eq_ignore_ascii_case("Authorization")
                && !row.forward_access_token
                && !row.inject_delegation_token
        })
        .ok_or_else(forbidden)?;
    let mounted = super::service_history::collection::<UserEndpoint>(db, "user_endpoints")
        .find_one(doc! {"_id":&connection.endpoint_id,"user_id":effective_owner_id})
        .await?
        .filter(|row| {
            catalog_spec_binding(&catalog, row.openapi_spec_url.as_deref())
                && row.url.trim_end_matches('/') == catalog.base_url.trim_end_matches('/')
        })
        .ok_or_else(forbidden)?;
    let row = db.collection::<crate::models::service_endpoint::ServiceEndpoint>("service_endpoints")
        .find_one(doc! {"_id":&endpoint.endpoint_id,"service_id":catalog_id,"is_active":true,"operation_generation":generation})
        .await?
        .filter(|row| row.publication == PublicationState::Published)
        .ok_or_else(forbidden)?;
    let mut loaded = mcp_service::service_endpoints_to_mcp(&[&row])
        .pop()
        .ok_or_else(forbidden)?;
    loaded.attachment_input = lark_attachment_tool::stored_projection(Some(&catalog), &loaded);
    if !matches!(
        loaded.attachment_input,
        Some(Projection::BaseAttachmentRead)
    ) || mcp_service::endpoint_contract_digest(&loaded)
        != mcp_service::endpoint_contract_digest(endpoint)
    {
        return Err(forbidden());
    }
    let credential_id = connection.api_key_id.ok_or_else(forbidden)?;
    let credential = super::service_history::collection::<UserApiKey>(db, "user_api_keys")
        .find_one(
            doc! {"_id":&credential_id,"user_id":effective_owner_id,"status":"active",
            "credential_type":"oauth2","provider_config_id":provider},
        )
        .await?
        .ok_or_else(forbidden)?;
    Ok(Connection {
        principal: Principal {
            id: credential_id,
            epoch: credential.credential_epoch,
        },
        base: mounted.url,
    })
}

pub(crate) struct Guard<'a> {
    pub db: &'a Database,
    pub keys: &'a EncryptionKeys,
    pub admission: &'a Admission,
    pub target: &'a proxy::ProxyTarget,
    pub chat: &'a ChatAuthority,
    pub service: &'a McpToolService,
    pub endpoint: &'a McpToolEndpoint,
    pub path: &'a str,
    pub query: Option<&'a str>,
}

impl Guard<'_> {
    async fn check(&self) -> AppResult<Connection> {
        if eligible_chat(Some(self.chat)).is_none()
            || self.target.auth_method != "bearer"
            || !self
                .target
                .auth_key_name
                .eq_ignore_ascii_case("Authorization")
            || self.target.target_id.is_some()
            || self.target.service.forward_access_token
            || self.target.service.inject_delegation_token
        {
            return Err(forbidden());
        }
        let current = live_contract(self.db, self.service, self.endpoint).await?;
        if current.base.trim_end_matches('/') != self.target.base_url.trim_end_matches('/')
            || !self
                .target
                .catalog_slug
                .as_deref()
                .is_some_and(|slug| official_base(slug, &self.target.base_url))
        {
            return Err(forbidden());
        }
        let key = self
            .db
            .collection::<ApiKey>("api_keys")
            .find_one(doc! {"_id":&self.chat.api_key_id,"is_active":true})
            .await?
            .ok_or_else(forbidden)?;
        let granted = &key.assistant_operation_scopes;
        if !selected(granted, self.service, self.endpoint)
            || proxy::read_agent_credential_override_identity(
                self.db,
                &self.chat.user_id,
                &self.chat.api_key_id,
                &self.service.service_id,
                self.target,
            )
            .await?
            .is_some()
        {
            return Err(forbidden());
        }
        let path = CanonicalPath::from_mcp_built(self.path)?;
        let catalog = scopes::mcp_catalog_id(self.service);
        scopes::authorize(
            granted,
            &self.service.service_id,
            catalog,
            Some(&self.endpoint.endpoint_id),
            "GET",
            &path,
            false,
            false,
        )?;
        scopes::check_inputs(
            granted,
            &self.service.service_id,
            catalog,
            Some(&self.endpoint.endpoint_id),
            "GET",
            &path,
            self.query,
            &[],
            None,
        )?;
        self.admission
            .http_egress(self.db, self.keys, self.target, "GET", self.path)
            .routed(None)
            .revalidate()
            .await?;
        super::assistant_resource_service::require_live(self.db, self.chat).await?;
        Ok(current)
    }
}

pub(crate) struct Effect<'a> {
    guard: &'a Guard<'a>,
    principal: &'a Principal,
}

impl Effect<'_> {
    pub(crate) async fn revalidate(&self) -> AppResult<()> {
        let actual = self.guard.check().await?;
        if actual.principal != *self.principal {
            return Err(forbidden());
        }
        Ok(())
    }
}

pub(crate) struct Transport<'a> {
    pub tokens: &'a super::provider_token_exchange_service::TokenExchangeCache,
    pub cache: &'a super::cloud_response_cache::CloudResponseCache,
    pub permit: super::billing::route_inventory::BillingEgressPermit,
}

impl Transport<'_> {
    async fn get(
        &self,
        effect: &Effect<'_>,
        path: &str,
        query: Option<&str>,
    ) -> AppResult<reqwest::Response> {
        let guard = HttpEgressGuard::for_lark_read(effect);
        proxy::forward_request_with_resource_proof(
            proxy::Redirects::Return,
            effect.guard.target,
            reqwest::Method::GET,
            path,
            query,
            reqwest::header::HeaderMap::new(),
            proxy::ProxyBody::Buffered(None),
            Vec::new().into(),
            Vec::new(),
            None,
            self.tokens,
            self.cache,
            Vec::new().into(),
            self.permit,
            Some(&guard),
            None,
            None,
            None,
            None,
        )
        .await
        .map_err(|error| match error {
            proxy::ForwardRequestError::PreDispatchRejected(AppError::AssistantTurnRequired) => {
                AppError::AssistantTurnRequired
            }
            proxy::ForwardRequestError::PreDispatchRejected(_) => forbidden(),
            _ => invalid(
                "LARK_UNAVAILABLE",
                "Lark did not return a completed response.",
            ),
        })
    }

    async fn metadata(
        &self,
        effect: &Effect<'_>,
        path: &str,
        query: Option<&str>,
        missing: &str,
    ) -> AppResult<Value> {
        let response = self.get(effect, path, query).await?;
        let status = response.status().as_u16();
        if matches!(status, 401 | 403 | 429) {
            provider_error(status, None, missing)?;
            return Err(provider_invalid());
        }
        let bytes = read_body(response, METADATA_LIMIT, provider_invalid).await?;
        let json: Value = match serde_json::from_slice(&bytes) {
            Ok(json) => json,
            Err(_) if status == 404 => {
                provider_error(status, None, missing)?;
                return Err(provider_invalid());
            }
            Err(_) => return Err(provider_invalid()),
        };
        provider_error(status, json["code"].as_i64(), missing)?;
        json.as_object()
            .and_then(|object| object.get("data"))
            .filter(|data| data.is_object())
            .cloned()
            .ok_or_else(provider_invalid)
    }
}

fn provider_error(status: u16, code: Option<i64>, missing: &str) -> AppResult<()> {
    if status == 200 && code == Some(0) {
        return Ok(());
    }
    let (code, message) = match (status, code) {
        (401 | 403, _) | (_, Some(91403 | 1254027 | 1254302 | 1254303)) => (
            "LARK_FORBIDDEN",
            "Lark denied the selected user connection access.",
        ),
        (_, Some(1254003 | 1254040)) => ("BASE_NOT_FOUND", "Lark could not find the Base."),
        (_, Some(1254004 | 1254041)) => ("TABLE_NOT_FOUND", "Lark could not find the table."),
        (_, Some(1254006 | 1254043)) => ("RECORD_NOT_FOUND", "Lark could not find the record."),
        (_, Some(1254009 | 1254044 | 1254045)) => {
            ("FIELD_NOT_FOUND", "Lark could not find the field.")
        }
        (404, _) => (missing, "The requested Lark resource is unavailable."),
        (429, _) | (_, Some(1254290)) => (
            "LARK_RATE_LIMITED",
            "Lark rate limited the selected connection.",
        ),
        _ => (
            "LARK_INVALID_RESPONSE",
            "Lark returned an unusable response.",
        ),
    };
    Err(invalid(code, message))
}

async fn read_body(
    mut response: reqwest::Response,
    limit: usize,
    too_large: fn() -> AppError,
) -> AppResult<zeroize::Zeroizing<Vec<u8>>> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(too_large());
    }
    let capacity = response
        .content_length()
        .map_or(0, |length| length.min(limit as u64) as usize);
    let mut bytes = zeroize::Zeroizing::new(Vec::with_capacity(capacity));
    while let Some(chunk) = response.chunk().await.map_err(|_| {
        invalid(
            "LARK_UNAVAILABLE",
            "Lark did not return a completed response.",
        )
    })? {
        if chunk.len() > limit - bytes.len() {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn field_name<'a>(page: &'a Value, field_id: &str) -> AppResult<Option<&'a str>> {
    let items = page["items"].as_array().ok_or_else(provider_invalid)?;
    if items.len() > 100 {
        return Err(provider_invalid());
    }
    let mut matches = items
        .iter()
        .filter(|field| field["field_id"].as_str() == Some(field_id));
    let Some(field) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err(provider_invalid());
    }
    if field["type"].as_i64() != Some(17) {
        return Err(invalid(
            "FIELD_NOT_ATTACHMENT",
            "Select a Lark Base attachment field.",
        ));
    }
    field["field_name"]
        .as_str()
        .filter(|name| !name.is_empty())
        .map(Some)
        .ok_or_else(provider_invalid)
}

fn choose_file<'a>(record: &'a Value, args: &Arguments, name: &str) -> AppResult<&'a Value> {
    if record["record_id"].as_str() != Some(args.record_id.as_str()) {
        return Err(provider_invalid());
    }
    let missing = || {
        invalid(
            "ATTACHMENT_NOT_IN_FIELD",
            "The selected file does not belong to this record's attachment field.",
        )
    };
    let files = record["fields"][name].as_array().ok_or_else(missing)?;
    if let Some(wanted) = &args.file_token {
        let mut matching = files
            .iter()
            .filter(|file| file["file_token"].as_str() == Some(wanted.as_str()));
        let file = matching.next().ok_or_else(missing)?;
        if matching.next().is_some() {
            return Err(provider_invalid());
        }
        Ok(file)
    } else {
        match files.as_slice() {
            [file] => Ok(file),
            [] => Err(missing()),
            _ => Err(invalid(
                "FILE_TOKEN_REQUIRED",
                "This field has multiple attachments. Specify the file token from this record and field.",
            )),
        }
    }
}

fn query_pair(name: &str, value: &str) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair(name, value)
        .finish()
}

fn extra_query(
    base: &str,
    download_path: &str,
    file_url: Option<&str>,
    record_extra: Option<&Value>,
    args: &Arguments,
    file_token: &str,
) -> AppResult<Option<String>> {
    let url_context = url_permission(base, download_path, file_url)?;
    let record_context = match record_extra {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(decode_permission(value)?),
        Some(value @ Value::Object(_)) if value.to_string().len() <= EXTRA_LIMIT => {
            Some(permission(value)?)
        }
        _ => return Err(provider_invalid()),
    };
    for context in [&url_context, &record_context].into_iter().flatten() {
        if context["tableId"].as_str() != Some(args.table_id.as_str()) {
            return Err(provider_invalid());
        }
        if let Some(attachments) = context.get("attachments") {
            let files = attachments
                .get(args.field_id.as_str())
                .and_then(|field| field.get(args.record_id.as_str()))
                .and_then(Value::as_array)
                .ok_or_else(provider_invalid)?;
            if !files.iter().all(Value::is_string)
                || !files.iter().any(|value| value.as_str() == Some(file_token))
            {
                return Err(provider_invalid());
            }
        }
    }
    if let (Some(url), Some(record)) = (&url_context, &record_context)
        && url != record
    {
        return Err(provider_invalid());
    }
    Ok(url_context
        .or(record_context)
        .map(|context| query_pair("extra", &json!({"bitablePerm":context}).to_string())))
}

fn permission(value: &Value) -> AppResult<Value> {
    value
        .get("bitablePerm")
        .filter(|value| value.is_object())
        .cloned()
        .ok_or_else(provider_invalid)
}

fn decode_permission(extra: &str) -> AppResult<Value> {
    if extra.len() > EXTRA_LIMIT {
        return Err(provider_invalid());
    }
    let value = serde_json::from_str(extra).map_err(|_| provider_invalid())?;
    permission(&value)
}

fn url_permission(
    base: &str,
    download_path: &str,
    file_url: Option<&str>,
) -> AppResult<Option<Value>> {
    let Some(file_url) = file_url else {
        return Ok(None);
    };
    if file_url.len() > EXTRA_LIMIT * 3 {
        return Err(provider_invalid());
    }
    let expected = reqwest::Url::parse(&format!("{}{download_path}", base.trim_end_matches('/')))
        .map_err(|_| provider_invalid())?;
    let url = reqwest::Url::parse(file_url).map_err(|_| provider_invalid())?;
    if url.origin() != expected.origin()
        || url.path() != expected.path()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(provider_invalid());
    }
    let mut extras = url
        .query_pairs()
        .filter_map(|(key, value)| (key == "extra").then_some(value));
    let Some(extra) = extras.next() else {
        return Ok(None);
    };
    if extras.next().is_some() {
        return Err(provider_invalid());
    }
    decode_permission(&extra).map(Some)
}

#[derive(Clone, Copy)]
enum Format {
    Pdf,
    Docx,
    Text,
}

impl Format {
    fn select(value: &str, name: &str) -> AppResult<Self> {
        let mime = super::content_type::normalize_content_type(value);
        match mime.as_str() {
            "application/pdf" => Ok(Self::Pdf),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
                Ok(Self::Docx)
            }
            "text/plain" => Ok(Self::Text),
            "" | "application/octet-stream" => {
                match name
                    .rsplit_once('.')
                    .map(|(_, ext)| ext.to_ascii_lowercase())
                    .as_deref()
                {
                    Some("pdf") => Ok(Self::Pdf),
                    Some("docx") => Ok(Self::Docx),
                    Some("txt") => Ok(Self::Text),
                    _ => Err(Self::unsupported()),
                }
            }
            _ => Err(Self::unsupported()),
        }
    }

    fn unsupported() -> AppError {
        invalid(
            "UNSUPPORTED_MEDIA_TYPE",
            "Use a text-layer PDF, DOCX or UTF-8 TXT attachment.",
        )
    }

    fn mime(self) -> &'static str {
        match self {
            Self::Pdf => "application/pdf",
            Self::Docx => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            Self::Text => "text/plain",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Docx => "docx",
            Self::Text => "txt",
        }
    }
}

async fn resolve_field(
    transport: &Transport<'_>,
    effect: &Effect<'_>,
    table: &str,
    field_id: &str,
) -> AppResult<String> {
    let path = format!("{table}/fields");
    let mut query = String::from("page_size=100");
    for _ in 0..5 {
        let data = transport
            .metadata(effect, &path, Some(&query), "TABLE_NOT_FOUND")
            .await?;
        if let Some(name) = field_name(&data, field_id)? {
            return Ok(name.to_owned());
        }
        match data["has_more"].as_bool() {
            Some(false) => {
                return Err(invalid(
                    "FIELD_NOT_FOUND",
                    "Lark could not find the attachment field.",
                ));
            }
            Some(true) => {}
            None => return Err(provider_invalid()),
        }
        let cursor = data["page_token"]
            .as_str()
            .filter(|cursor| !cursor.is_empty() && cursor.len() <= 1024)
            .ok_or_else(provider_invalid)?;
        query = format!("page_size=100&{}", query_pair("page_token", cursor));
    }
    Err(invalid(
        "FIELD_LIST_LIMIT_EXCEEDED",
        "The attachment field was not found within the bounded field listing.",
    ))
}

pub(crate) async fn execute(
    args: &Arguments,
    guard: &Guard<'_>,
    transport: &Transport<'_>,
) -> AppResult<Value> {
    let _budget = super::assistant_upload_service::byte_budget::reserve(MAX_BYTES).await?;
    let connection = guard.check().await?;
    let principal = args.principal.as_ref().ok_or_else(forbidden)?;
    if connection.principal != *principal {
        return Err(forbidden());
    }
    let effect = Effect { guard, principal };
    let table = format!(
        "/bitable/v1/apps/{}/tables/{}",
        args.app_token, args.table_id
    );
    let name = resolve_field(transport, &effect, &table, &args.field_id).await?;
    let record_path = format!("{table}/records/{}", args.record_id);
    let record = transport
        .metadata(&effect, &record_path, None, "RECORD_NOT_FOUND")
        .await?;
    // Record fields are keyed by display name. Recheck the stable field ID
    // after the record read before trusting the name-to-cell association.
    if resolve_field(transport, &effect, &table, &args.field_id).await? != name {
        return Err(invalid(
            "FIELD_CHANGED",
            "The attachment field changed during this read. Retry with its current field ID.",
        ));
    }
    let file = choose_file(&record["record"], args, &name)?;
    let file_token = file["file_token"]
        .as_str()
        .filter(|value| token(value))
        .ok_or_else(provider_invalid)?;
    let file_name =
        super::attachment_filename::sanitize_name(file["name"].as_str().unwrap_or_default(), 128)
            .unwrap_or_else(|| "attachment".into());
    let format = Format::select(file["type"].as_str().unwrap_or_default(), &file_name)?;
    let size = file["size"].as_u64().ok_or_else(provider_invalid)?;
    if size > MAX_BYTES as u64 {
        return Err(file_too_large());
    }
    let download_path = format!("/drive/v1/medias/{file_token}/download");
    let query = extra_query(
        &connection.base,
        &download_path,
        file["url"].as_str(),
        file.get("extra"),
        args,
        file_token,
    )?;
    drop(record);
    let response = transport
        .get(&effect, &download_path, query.as_deref())
        .await?;
    let status = response.status().as_u16();
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(super::content_type::normalize_content_type)
        .unwrap_or_default();
    if status != 200 || mime == "application/json" {
        if matches!(status, 401 | 403 | 404 | 429) {
            provider_error(status, None, "FILE_NOT_FOUND")?;
        }
        let body = read_body(response, METADATA_LIMIT, provider_invalid).await?;
        let parsed: Value = serde_json::from_slice(&body).map_err(|_| provider_invalid())?;
        provider_error(status, parsed["code"].as_i64(), "FILE_NOT_FOUND")?;
        return Err(provider_invalid());
    }
    if !matches!(
        mime.as_str(),
        "" | "application/octet-stream" | "application/force-download"
    ) && mime != format.mime()
    {
        return Err(Format::unsupported());
    }
    let mut bytes = read_body(response, MAX_BYTES, file_too_large).await?;
    if bytes.len() as u64 != size {
        return Err(provider_invalid());
    }
    let extracted = attachment_extraction::extract_ephemeral(
        std::mem::take(&mut *bytes),
        format.extension().into(),
        args.page,
        args.chunk,
    )
    .await?;
    effect.revalidate().await?;
    Ok(json!({
        "file_name":file_name,"mime_type":format.mime(),"size":size,
        "text":extracted.text,"page":extracted.page,"total_pages":extracted.total_pages,
        "chunk":extracted.chunk,"total_chunks":extracted.total_chunks,
        "has_more":extracted.has_more,"ocr_used":false
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn response_buffers_follow_actual_lengths_and_keep_streamed_limits() {
        let response = reqwest::Response::from(
            http::Response::builder()
                .header("Content-Length", "5")
                .body(b"small".to_vec())
                .unwrap(),
        );
        let bytes = read_body(response, METADATA_LIMIT, provider_invalid)
            .await
            .unwrap();
        assert_eq!(bytes.as_slice(), b"small");
        assert!(
            bytes.capacity() < 64,
            "small metadata must not reserve the full limit"
        );

        let streamed = |chunks: Vec<Vec<u8>>| {
            reqwest::Response::from(http::Response::new(reqwest::Body::wrap_stream(
                futures::stream::iter(chunks.into_iter().map(Ok::<_, std::io::Error>)),
            )))
        };
        let response = streamed(vec![b"sm".to_vec(), b"all".to_vec()]);
        assert_eq!(response.content_length(), None);
        let bytes = read_body(response, MAX_BYTES, file_too_large)
            .await
            .unwrap();
        assert_eq!(bytes.as_slice(), b"small");
        assert!(
            bytes.capacity() < 64,
            "unknown length must start with a small buffer"
        );
        let response = streamed(vec![vec![]]);
        let bytes = read_body(response, MAX_BYTES, file_too_large)
            .await
            .unwrap();
        assert_eq!(bytes.capacity(), 0);
        for response in [
            reqwest::Response::from(
                http::Response::builder()
                    .header("Content-Length", "5")
                    .body(b"small".to_vec())
                    .unwrap(),
            ),
            streamed(vec![b"sm".to_vec(), b"all".to_vec()]),
        ] {
            assert!(matches!(read_body(response, 4, file_too_large).await,
                Err(AppError::BadRequest(reason)) if reason.starts_with("FILE_TOO_LARGE:")));
        }
        let bytes = read_body(
            streamed(vec![b"sm".to_vec(), b"al".to_vec()]),
            4,
            file_too_large,
        )
        .await
        .unwrap();
        assert_eq!(bytes.as_slice(), b"smal");
    }

    #[test]
    fn inherited_compiled_member_rebinds_only_the_genuine_published_reader() {
        for slug in ["api-lark", "api-feishu"] {
            let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
            catalog.slug = slug.into();
            catalog.created_by = "system".into();
            catalog.base_url = format!("{}/open-apis", origin(slug).unwrap());
            let url = format!(
                "https://nyxid.test{}",
                super::super::catalog_spec_registry::spec_path_for_slug(slug).unwrap()
            );
            catalog.openapi_spec_url = Some(url.clone());
            assert!(catalog_spec_binding(&catalog, None));
            assert!(catalog_spec_binding(&catalog, Some(&url)));
            for invalid in [
                url.replace("nyxid.test", "other.invalid"),
                url.replace("/lark/", "/lark-bot/"),
                format!("{url}?changed=1"),
            ] {
                if invalid != url {
                    assert!(!catalog_spec_binding(&catalog, Some(&invalid)));
                }
            }
            let spec = super::super::catalog_spec_registry::spec_for_slug(slug).unwrap();
            let input =
                super::super::catalog_spec_sync::destination_endpoint_inputs(&catalog, &spec)
                    .unwrap()
                    .into_iter()
                    .find(|row| row.name == OPERATION)
                    .unwrap();
            let row = super::super::service_endpoint_service::endpoint_from_input(
                &catalog.id,
                input,
                PublicationState::Published,
            );
            let mut forged = mcp_service::service_endpoints_to_mcp(&[&row])
                .pop()
                .unwrap();
            forged.endpoint_id = "fabricated-from-mounted-spec".into();
            forged.attachment_input = Some(Projection::Refused);
            let ordinary = McpToolEndpoint {
                name: "ordinary_mounted_read".into(),
                method: "GET".into(),
                path: "/ordinary".into(),
                ..Default::default()
            };
            let mut endpoints = vec![ordinary.clone(), forged.clone()];
            assert!(
                append_catalog_operation(&mut endpoints, &[&row], Some(&catalog), Some(&url))
                    .is_some()
            );
            assert_eq!(endpoints.len(), 2);
            assert_eq!(endpoints[0].name, ordinary.name);
            assert_eq!(endpoints[1].endpoint_id, row.id);
            assert_eq!(
                endpoints[1].attachment_input,
                Some(Projection::BaseAttachmentRead)
            );
            let mut withdrawn = vec![ordinary.clone(), forged.clone()];
            assert!(
                append_catalog_operation(&mut withdrawn, &[], Some(&catalog), Some(&url)).is_none()
            );
            assert_eq!(withdrawn.len(), 1);
            for invalid in [
                {
                    let mut row = row.clone();
                    row.operation_generation = 0;
                    row
                },
                {
                    let mut row = row.clone();
                    row.publication = PublicationState::Paused;
                    row
                },
                {
                    let mut row = row.clone();
                    row.method = "POST".into();
                    row
                },
            ] {
                let mut endpoints = vec![forged.clone()];
                assert!(
                    append_catalog_operation(
                        &mut endpoints,
                        &[&invalid],
                        Some(&catalog),
                        Some(&url)
                    )
                    .is_none()
                );
                assert!(endpoints.is_empty());
            }
            let other = "https://nyxid.test/api/v1/catalog-specs/lark-bot/openapi.json";
            catalog.openapi_spec_url = Some(other.into());
            assert!(!catalog_spec_binding(&catalog, Some(other)));
        }
    }

    fn permission_args() -> Arguments {
        serde_json::from_value(json!({
            "app_token":"appFixture","table_id":"fixture",
            "record_id":"recFixture","field_id":"fldFixture"
        }))
        .unwrap()
    }

    #[test]
    fn record_bound_permission_context_rejects_redirect_origins_and_other_tokens() {
        let base = "https://open.larksuite.com/open-apis";
        let path = "/drive/v1/medias/fileSelected/download";
        let args = permission_args();
        let extra = json!({"bitablePerm":{"tableId":"fixture","rev":2}});
        let query = query_pair("extra", &extra.to_string());
        let official = format!("{base}{path}?{query}");
        assert_eq!(
            extra_query(base, path, Some(&official), None, &args, "fileSelected").unwrap(),
            Some(query.clone())
        );
        assert_eq!(
            extra_query(base, path, None, None, &args, "fileSelected").unwrap(),
            None
        );
        for url in [
            official.replace("open.larksuite.com", "files.invalid"),
            official.replace("fileSelected", "fileOther"),
            official.replace("https://", "http://"),
            format!("{official}&{query}"),
            format!("{official}#private"),
            format!("{base}{path}?extra=%7B%22other%22%3Atrue%7D"),
        ] {
            let error =
                extra_query(base, path, Some(&url), None, &args, "fileSelected").unwrap_err();
            let text = error.to_string();
            assert!(text.contains("LARK_INVALID_RESPONSE"));
            assert!(!text.contains("fileSelected"));
            assert!(!text.contains("files.invalid"));
        }
    }

    #[test]
    fn provider_record_extra_supports_object_or_encoded_json_and_must_agree_with_url() {
        let base = "https://open.feishu.cn/open-apis";
        let path = "/drive/v1/medias/fileSelected/download";
        let args = permission_args();
        let record = json!({"bitablePerm":{"tableId":"fixture","rev":2}});
        let encoded_record = Value::String(record.to_string());
        let query = query_pair("extra", &record.to_string());
        let official = format!("{base}{path}?{query}");
        for extra in [&record, &encoded_record] {
            assert_eq!(
                extra_query(base, path, None, Some(extra), &args, "fileSelected").unwrap(),
                Some(query.clone())
            );
            assert_eq!(
                extra_query(
                    base,
                    path,
                    Some(&official),
                    Some(extra),
                    &args,
                    "fileSelected"
                )
                .unwrap(),
                Some(query.clone())
            );
        }
        for invalid in [
            json!({"bitablePerm":{"tableId":"different"}}),
            json!({"bitablePerm":true}),
            json!({"bitablePerm":{"oversized":"x".repeat(EXTRA_LIMIT)}}),
            json!("x".repeat(EXTRA_LIMIT + 1)),
        ] {
            assert!(
                extra_query(
                    base,
                    path,
                    Some(&official),
                    Some(&invalid),
                    &args,
                    "fileSelected"
                )
                .is_err()
            );
        }
    }

    #[test]
    fn permission_context_binds_the_selected_table_field_record_and_file() {
        let base = "https://open.larksuite.com/open-apis";
        let path = "/drive/v1/medias/fileSelected/download";
        let args = permission_args();
        let valid = json!({"bitablePerm":{"tableId":"fixture","attachments":{
            "fldFixture":{"recFixture":["fileSelected"]}
        }}});
        let expected = query_pair("extra", &valid.to_string());
        assert_eq!(
            extra_query(base, path, None, Some(&valid), &args, "fileSelected").unwrap(),
            Some(expected)
        );
        for context in [
            json!({"tableId":"otherTable"}),
            json!({"rev":2}),
            json!({"tableId":"fixture","attachments":null}),
            json!({"tableId":"fixture","attachments":{"otherField":{"recFixture":["fileSelected"]}}}),
            json!({"tableId":"fixture","attachments":{"fldFixture":{"otherRecord":["fileSelected"]}}}),
            json!({"tableId":"fixture","attachments":{"fldFixture":{"recFixture":["otherFile"]}}}),
            json!({"tableId":"fixture","attachments":{"fldFixture":{"recFixture":"fileSelected"}}}),
            json!({"tableId":"fixture","attachments":{"fldFixture":{"recFixture":["fileSelected",null]}}}),
        ] {
            let extra = json!({"bitablePerm":context});
            let url = format!("{base}{path}?{}", query_pair("extra", &extra.to_string()));
            for (url, record) in [
                (Some(url.as_str()), None),
                (None, Some(&extra)),
                (Some(url.as_str()), Some(&extra)),
            ] {
                let error =
                    extra_query(base, path, url, record, &args, "fileSelected").unwrap_err();
                assert!(error.to_string().contains("LARK_INVALID_RESPONSE"));
                assert!(!error.to_string().contains("otherFile"));
            }
        }
    }

    #[test]
    fn official_base_error_codes_keep_resource_and_rate_limit_classification() {
        for (code, expected) in [
            (1254003, "BASE_NOT_FOUND"),
            (1254040, "BASE_NOT_FOUND"),
            (1254004, "TABLE_NOT_FOUND"),
            (1254041, "TABLE_NOT_FOUND"),
            (1254006, "RECORD_NOT_FOUND"),
            (1254043, "RECORD_NOT_FOUND"),
            (1254009, "FIELD_NOT_FOUND"),
            (1254044, "FIELD_NOT_FOUND"),
            (1254045, "FIELD_NOT_FOUND"),
            (1254290, "LARK_RATE_LIMITED"),
        ] {
            let error = provider_error(200, Some(code), "RECORD_NOT_FOUND").unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
        assert!(
            provider_error(429, None, "RECORD_NOT_FOUND")
                .unwrap_err()
                .to_string()
                .contains("LARK_RATE_LIMITED")
        );
    }

    #[test]
    fn reader_projection_requires_the_compiled_user_oauth_endpoint() {
        for slug in ["api-lark", "api-feishu"] {
            let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
            catalog.slug = slug.into();
            catalog.base_url = format!("{}/open-apis", origin(slug).unwrap());
            catalog.created_by = "system".into();
            let spec = crate::services::catalog_spec_registry::spec_for_slug(slug).unwrap();
            let row =
                crate::services::catalog_spec_sync::destination_endpoint_inputs(&catalog, &spec)
                    .unwrap()
                    .into_iter()
                    .find(|input| input.name == OPERATION)
                    .unwrap();
            let row = crate::services::service_endpoint_service::endpoint_from_input(
                &catalog.id,
                row,
                PublicationState::Published,
            );
            let mut endpoint = mcp_service::service_endpoints_to_mcp(&[&row])
                .pop()
                .unwrap();
            assert!(trusted(Some(&catalog), &endpoint));
            assert_eq!(
                lark_attachment_tool::untrusted(&endpoint),
                Some(Projection::Refused)
            );
            endpoint.parameters = None;
            assert!(!trusted(Some(&catalog), &endpoint));
            endpoint.parameters = row.parameters;
            endpoint.response.binary_artifact = Some(true);
            assert!(!trusted(Some(&catalog), &endpoint));
            endpoint.response = row.response;
            assert!(trusted(Some(&catalog), &endpoint));
            catalog.slug.push_str("-bot");
            assert!(!trusted(Some(&catalog), &endpoint));
        }
    }
}
