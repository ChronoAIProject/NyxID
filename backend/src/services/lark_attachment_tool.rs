//! Trusted, stored-catalog attachment operations. Instance specs never grant
//! access to conversation bytes, even when they mount an exact hosted overlay.
use super::{catalog_spec_registry, catalog_spec_sync, mcp_service::McpToolEndpoint};
use crate::{
    errors::{AppError, AppResult},
    models::downstream_service::DownstreamService,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const UPLOAD_OPERATION: &str = "bitable_media_upload";
pub const APPROVAL_UPLOAD: &str = "approval_attachment_upload";
const APPROVAL_PATH: &str = "/open-apis/approval/v4/files/upload";
pub const UPLOAD_PATH: &str = "/drive/v1/medias/upload_all";
pub const COMPOSITE_OPERATION: &str = "bitable_record_create_with_attachments";
pub const COMPOSITE_PATH: &str =
    "/nyxid/managed/bitable/apps/{app_token}/tables/{table_id}/records";
pub const FIELDS_OPERATION: &str = "bitable_fields_list";
pub const CREATE_OPERATION: &str = "bitable_record_create";
const MARK: &str = "x-nyxid-attachment-input";
pub(crate) mod diagnostics;
pub(crate) mod eligibility;
pub(crate) mod routing;
use eligibility::Reason;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentInput {
    pub field: String,
    pub size_field: String,
    pub filename_field: String,
    pub version: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "provenance", content = "contract", rename_all = "snake_case")]
pub enum Projection {
    ImagePublication,
    GithubJobLog,
    BaseAttachmentRead,
    Stored(AttachmentInput),
    ApprovalUpload,
    Managed(ManagedOperation),
    Refused,
    Im(super::lark_im_tool::Kind),
    ImRefused,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedOperation {
    pub kind: String,
    pub version: u32,
    pub fields_operation: String,
    pub upload_operation: String,
    pub create_operation: String,
    #[serde(default)]
    pub contract_digests: std::collections::BTreeMap<String, String>,
}

pub fn refused() -> AppError {
    Reason::UntrustedContract.error()
}

/// The managed route is an internal invocation identity, never a provider path.
pub(crate) fn refuse_reserved_path(path: &str) -> AppResult<()> {
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = path.strip_prefix("open-apis/").unwrap_or(path);
    if path.starts_with("nyxid/managed/bitable/") {
        return Err(Reason::LiveExecutionRequired.error());
    }
    Ok(())
}

pub fn is_attachment_operation(endpoint: &McpToolEndpoint) -> bool {
    matches!(
        endpoint.attachment_input,
        Some(
            Projection::Stored(_)
                | Projection::ApprovalUpload
                | Projection::Managed(_)
                | Projection::Refused
        )
    ) || endpoint.name == UPLOAD_OPERATION
        || endpoint.name == APPROVAL_UPLOAD
        || endpoint.path == APPROVAL_PATH
        || endpoint.path == UPLOAD_PATH
        || endpoint.path == format!("/open-apis{UPLOAD_PATH}")
        || endpoint.name == COMPOSITE_OPERATION
        || endpoint.path == COMPOSITE_PATH
        || endpoint.path == format!("/open-apis{COMPOSITE_PATH}")
}

/// Name/route matching only identifies operations that must refuse ordinary
/// dispatch. It never grants a materializer or attachment access.
pub fn untrusted(endpoint: &McpToolEndpoint) -> Option<Projection> {
    if super::lark_im_tool::image_candidate(endpoint) {
        Some(Projection::ImRefused)
    } else if super::lark_base_attachment_read::candidate(endpoint) {
        Some(Projection::Refused)
    } else {
        is_attachment_operation(endpoint).then_some(Projection::Refused)
    }
}

pub(super) fn same_inputs(a: &McpToolEndpoint, b: &McpToolEndpoint) -> bool {
    let content_type = |ep: &McpToolEndpoint| {
        ep.request_content_type
            .as_deref()
            .map(super::content_type::normalize_content_type)
    };
    // Absent optional JSON fields and explicit null have the same wire value.
    a.method.eq_ignore_ascii_case(&b.method)
        && a.path == b.path
        && a.target_id == b.target_id
        && a.parameters.as_ref().unwrap_or(&Value::Null)
            == b.parameters.as_ref().unwrap_or(&Value::Null)
        && content_type(a) == content_type(b)
        && a.request_body_schema.as_ref().unwrap_or(&Value::Null)
            == b.request_body_schema.as_ref().unwrap_or(&Value::Null)
        && a.request_body_required == b.request_body_required
        && a.async_operation == b.async_operation
}

fn validate_mark(mark: &Value, schema: &Value) -> Option<AttachmentInput> {
    // Projection is a probe, not an execution refusal. In particular the
    // composite is probed before its dependency set installs Managed below.
    let contract: AttachmentInput = serde_json::from_value(mark.clone()).ok()?;
    if contract.version != 1
        || contract.field != "file"
        || contract.size_field != "size"
        || contract.filename_field != "file_name"
        || schema["type"] != "object"
        || schema["additionalProperties"] != false
        || schema["properties"][&contract.field]["type"] != "string"
        || schema["properties"][&contract.size_field]["type"] != "integer"
        || schema["properties"][&contract.filename_field]["type"] != "string"
        || schema["required"]
            != json!([
                "file_name",
                "parent_type",
                "parent_node",
                "size",
                "extra",
                "file"
            ])
    {
        return None;
    }
    Some(contract)
}

/// One overlay per projection batch. Destination mapping depends on the
/// current service, and each stored row must still match its own contract.
pub(super) struct StoredOverlay<'a> {
    pub(super) catalog: &'a DownstreamService,
    pub(super) spec: std::sync::Arc<Value>,
    endpoints: Vec<McpToolEndpoint>,
}

impl<'a> StoredOverlay<'a> {
    pub(super) fn load(catalog: Option<&'a DownstreamService>) -> Option<Self> {
        let catalog = catalog.filter(|catalog| {
            catalog.created_by == "system"
                && !catalog.tools_manager_created
                && matches!(
                    catalog_spec_registry::spec_key_for_slug(&catalog.slug),
                    Some("lark" | "lark-bot")
                )
        })?;
        let spec = catalog_spec_registry::spec_for_slug(&catalog.slug)?;
        let endpoints = catalog_spec_sync::destination_endpoint_inputs(catalog, &spec)
            .ok()?
            .into_iter()
            .map(|input| McpToolEndpoint {
                name: input.name,
                method: input.method,
                path: input.path,
                target_id: input.target_id,
                parameters: input.parameters,
                request_body_schema: input.request_body_schema,
                request_content_type: input.request_content_type,
                request_body_required: input.request_body_required,
                response: input.response,
                async_operation: input.async_operation,
                ..Default::default()
            })
            .collect();
        Some(Self {
            catalog,
            spec,
            endpoints,
        })
    }

    pub(super) fn endpoint(&self, name: &str) -> Option<&McpToolEndpoint> {
        self.endpoints.iter().find(|endpoint| endpoint.name == name)
    }
}

pub fn stored_projection(
    catalog: Option<&DownstreamService>,
    endpoint: &McpToolEndpoint,
) -> Option<Projection> {
    project(catalog, StoredOverlay::load(catalog).as_ref(), endpoint)
}

fn project(
    catalog: Option<&DownstreamService>,
    overlay: Option<&StoredOverlay<'_>>,
    endpoint: &McpToolEndpoint,
) -> Option<Projection> {
    if catalog.is_some_and(|catalog| super::mcp_service::github::job_log::stored(catalog, endpoint))
    {
        return Some(Projection::GithubJobLog);
    }
    if super::lark_base_attachment_read::candidate(endpoint) {
        return Some(
            if super::lark_base_attachment_read::matches_overlay(overlay, endpoint) {
                Projection::BaseAttachmentRead
            } else {
                Projection::Refused
            },
        );
    }
    if let Some(kind) = super::lark_im_tool::stored(overlay, endpoint) {
        return Some(Projection::Im(kind));
    }
    let candidate = untrusted(endpoint)?;
    let trusted = (|| {
        let overlay = overlay?;
        let expected = overlay.endpoint(&endpoint.name)?;
        if !same_inputs(endpoint, expected) {
            return None;
        }
        let mark =
            &overlay.spec["paths"][&expected.path][expected.method.to_ascii_lowercase()][MARK];
        if expected.name == APPROVAL_UPLOAD
            && expected.path == APPROVAL_PATH
            && mark == &json!({"kind":"approval_attachment","version":1})
        {
            return Some(Projection::ApprovalUpload);
        }
        let contract = validate_mark(mark, expected.request_body_schema.as_ref()?)?;
        Some(Projection::Stored(contract))
    })();
    Some(trusted.unwrap_or(candidate))
}

/// Composite authority requires the complete stored dependency set. A caller
/// loading just the reserved endpoint retains the refusal projection.
pub fn stored_projections(catalog: Option<&DownstreamService>, endpoints: &mut [McpToolEndpoint]) {
    let overlay = StoredOverlay::load(catalog);
    for endpoint in endpoints.iter_mut() {
        endpoint.attachment_input = project(catalog, overlay.as_ref(), endpoint);
    }
    let managed = (|| {
        let overlay = overlay.as_ref()?;
        let spec = &overlay.spec;
        let mut mark: ManagedOperation = serde_json::from_value(
            spec["paths"][COMPOSITE_PATH]["post"]["x-nyxid-managed-operation"].clone(),
        )
        .ok()?;
        if mark.kind != "lark_bitable_record_with_attachments"
            || mark.version != 1
            || mark.fields_operation != FIELDS_OPERATION
            || mark.upload_operation != UPLOAD_OPERATION
            || mark.create_operation != CREATE_OPERATION
            || !mark.contract_digests.is_empty()
        {
            return None;
        }
        for name in [
            COMPOSITE_OPERATION,
            FIELDS_OPERATION,
            UPLOAD_OPERATION,
            CREATE_OPERATION,
        ] {
            let mut matches = endpoints.iter().filter(|endpoint| endpoint.name == name);
            let actual = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            let expected = overlay.endpoint(name)?;
            if !same_inputs(actual, expected) {
                return None;
            }
            if name != COMPOSITE_OPERATION {
                mark.contract_digests.insert(
                    name.into(),
                    super::mcp_service::endpoint_contract_digest(actual),
                );
            }
        }
        Some(mark)
    })();
    if let Some(managed) = managed {
        for endpoint in endpoints {
            if endpoint.name == COMPOSITE_OPERATION {
                endpoint.attachment_input = Some(Projection::Managed(managed.clone()));
            }
        }
    }
}

pub(crate) mod multipart;
use super::assistant_acknowledgement_service::ChatAuthority;
use super::assistant_upload_service::{self as uploads, byte_budget};
use super::mcp_service::{McpToolService, McpToolSource};
use mongodb::{Database, bson::doc};

pub struct Binding {
    chat: ChatAuthority,
    attachment_id: String,
    _reservation: byte_budget::ByteReservation,
    raw: Option<(String, Value)>,
    scope_json: Option<Vec<u8>>,
}
impl Binding {
    pub(crate) fn raw(
        chat: ChatAuthority,
        attachment_id: String,
        reservation: byte_budget::ByteReservation,
        snapshot: String,
        display: Value,
    ) -> Self {
        Self {
            chat,
            attachment_id,
            _reservation: reservation,
            raw: Some((snapshot, display)),
            scope_json: None,
        }
    }
    pub(super) fn scope_json(&self) -> Option<&[u8]> {
        self.scope_json.as_deref()
    }
    pub(crate) fn is_raw(&self) -> bool {
        self.raw.is_some()
    }
    pub(crate) fn display(&self) -> Option<&Value> {
        self.raw.as_ref().map(|(_, display)| display)
    }
}
pub struct Materialized {
    pub body: bytes::Bytes,
    pub content_type: String,
    pub binding: Binding,
}

pub async fn writes_enabled(db: &Database, chat: Option<&ChatAuthority>) -> AppResult<bool> {
    let Some(chat) = chat.filter(|chat| !chat.guest) else {
        return Ok(false);
    };
    super::feature_flag_service::personal_flag_enabled(
        db,
        &chat.user_id,
        super::feature_flag_service::ASSISTANT_ATTACHMENT_WRITES_FLAG_KEY,
    )
    .await
}

/// Discovery and execution share the same projection; an invalid candidate is
/// omitted rather than being advertised as an ordinary HTTP upload operation.
pub async fn filter_discovery(
    db: &Database,
    chat: Option<&ChatAuthority>,
    services: &mut [McpToolService],
) -> AppResult<()> {
    for service in services.iter_mut() {
        service.endpoints.retain(|endpoint| {
            !matches!(endpoint.attachment_input, Some(Projection::ImRefused))
                && (!super::lark_base_attachment_read::candidate(endpoint)
                    || matches!(
                        endpoint.attachment_input,
                        Some(Projection::BaseAttachmentRead)
                    ))
        });
    }
    if !services
        .iter()
        .flat_map(|service| &service.endpoints)
        .any(is_attachment_operation)
    {
        return Ok(());
    }
    let enabled = match eligibility::require_chat(db, chat).await {
        Ok(()) => true,
        Err(error) if eligibility::is_refusal(&error) => false,
        Err(error) => return Err(error),
    };
    for service in services {
        let mut retained = Vec::new();
        for endpoint in std::mem::take(&mut service.endpoints) {
            if !is_attachment_operation(&endpoint) {
                retained.push(endpoint);
            } else if enabled {
                match eligibility::require_operation(db, service, &endpoint).await {
                    Ok(_) => retained.push(endpoint),
                    Err(error) if eligibility::is_refusal(&error) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        service.endpoints = retained;
    }
    Ok(())
}

pub(super) use multipart::UploadArguments;

pub(super) async fn require_upload_chat<'a>(
    db: &Database,
    chat: Option<&'a ChatAuthority>,
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
) -> AppResult<&'a ChatAuthority> {
    eligibility::require_eligible(db, chat, service, endpoint).await?;
    if !is_upload(endpoint) {
        return Err(Reason::UntrustedContract.error());
    }
    chat.ok_or_else(|| Reason::NotLive.error())
}

async fn resolve_upload(
    db: &Database,
    chat: &ChatAuthority,
    endpoint: &McpToolEndpoint,
    id: &str,
) -> AppResult<uploads::EgressAttachment> {
    match endpoint.attachment_input {
        Some(Projection::Stored(_)) => uploads::for_base_egress(db, chat, id).await,
        Some(Projection::ApprovalUpload) => uploads::for_egress(db, chat, id).await,
        _ => return Err(refused()),
    }
    .map_err(|e| diagnostics::Reason::AttachmentUnreadable.error(e))
}

pub(super) async fn materialize(
    db: &Database,
    keys: &crate::crypto::aes::EncryptionKeys,
    chat: &ChatAuthority,
    endpoint: &McpToolEndpoint,
    upload: UploadArguments<'_>,
) -> AppResult<Materialized> {
    let id = upload.args["attachment_id"].as_str().ok_or_else(|| {
        AppError::BadRequest(
            "attachment_write_attachment_id_required: Supply an attachment_id from this owner chat"
                .into(),
        )
    })?;
    let attachment = resolve_upload(db, chat, endpoint, id).await?;
    if matches!(&attachment, uploads::EgressAttachment::Tool(..))
        && attachment.content_type() == "application/pdf"
        && upload.args["parent_type"] != "bitable_file"
    {
        return Err(
            diagnostics::Reason::InvalidArguments.error(AppError::BadRequest(
                "Use parent_type bitable_file for a PDF attachment".into(),
            )),
        );
    }
    let size = usize::try_from(attachment.size())
        .ok()
        .filter(|n| *n > 0 && *n <= super::attachment_extraction::MAX_BYTES)
        .ok_or_else(|| diagnostics::Reason::AttachmentSize.error(AppError::BadRequest("attachment_write_invalid_attachment_size: Choose a nonempty attachment within upload limits".into())))?;
    let label = attachment.filename();
    let reservation = byte_budget::reserve(size).await?;
    let bytes = match endpoint.attachment_input {
        Some(Projection::Stored(_)) => {
            uploads::base_egress_bytes(db, keys, chat, &attachment).await
        }
        Some(Projection::ApprovalUpload) => {
            uploads::egress_bytes(db, keys, chat, &attachment).await
        }
        _ => return Err(refused()),
    }
    .map_err(|e| diagnostics::Reason::AttachmentUnreadable.error(e))?;
    let (body, content_type) = match endpoint.attachment_input {
        Some(Projection::ApprovalUpload) => {
            multipart::encode_approval(upload.args, &label, attachment.content_type(), &bytes)?
        }
        Some(Projection::Stored(_)) => multipart::encode(
            &upload.fields(&label, size)?,
            attachment.content_type(),
            &bytes,
        )?,
        _ => return Err(refused()),
    };
    Ok(Materialized {
        body,
        content_type,
        binding: Binding {
            chat: chat.clone(),
            attachment_id: id.into(),
            _reservation: reservation,
            raw: None,
            scope_json: upload.scope_json,
        },
    })
}

pub fn binding_matches(binding: &Binding, user: &str, key: Option<&str>) -> bool {
    binding.chat.user_id == user && key == Some(binding.chat.api_key_id.as_str())
}

pub async fn validate_binding(
    db: &Database,
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
    binding: &Binding,
) -> AppResult<()> {
    if let Some((snapshot, _)) = &binding.raw {
        super::raw_attachment_tool::validate_contract(db, service, endpoint).await?;
        if *snapshot
            != super::raw_attachment_tool::metadata_identity(db, &binding.attachment_id).await?
        {
            return Err(refused());
        }
        uploads::for_file_egress(db, &binding.chat, &binding.attachment_id).await?;
    } else {
        eligibility::require_eligible(db, Some(&binding.chat), service, endpoint).await?;
        resolve_upload(db, &binding.chat, endpoint, &binding.attachment_id).await?;
    }
    Ok(())
}

pub(super) async fn validate_contract(
    db: &Database,
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
) -> AppResult<()> {
    use crate::models::{downstream_service, service_endpoint, user_endpoint, user_service};
    let catalog_id = match &service.source {
        McpToolSource::UserManaged {
            catalog_service_id: Some(id),
            ..
        } => id,
        McpToolSource::Platform {
            downstream_service_id,
        } => downstream_service_id,
        _ => return Err(Reason::ConnectionRequired.error()),
    };
    let catalog = db
        .collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .find_one(doc! {"_id":catalog_id,"is_active":true})
        .await?
        .ok_or_else(|| Reason::CatalogUnavailable.error())?;
    if let McpToolSource::UserManaged {
        user_service_id, ..
    } = &service.source
    {
        let instance = super::service_history::collection::<user_service::UserService>(
            db,
            user_service::COLLECTION_NAME,
        )
        .find_one(doc! {"_id":user_service_id,"is_active":true,"catalog_service_id":catalog_id})
        .await?
        .ok_or_else(|| Reason::ConnectionUnavailable.error())?;
        let mounted = super::service_history::collection::<user_endpoint::UserEndpoint>(
            db,
            user_endpoint::COLLECTION_NAME,
        )
        .find_one(doc! {"_id":&instance.endpoint_id})
        .await?
        .ok_or_else(|| Reason::ConnectionUnavailable.error())?;
        if mounted.openapi_spec_url.is_some() {
            return Err(Reason::SpecOverride.error());
        }
    }
    let row = db
        .collection::<service_endpoint::ServiceEndpoint>(service_endpoint::COLLECTION_NAME)
        .find_one(doc! {"_id":&endpoint.endpoint_id,"service_id":catalog_id})
        .await?
        .ok_or_else(|| Reason::MissingOperation.error())?;
    if !row.is_active || row.publication != service_endpoint::PublicationState::Published {
        return Err(Reason::NotPublished.error());
    }
    if row.operation_generation <= 0 {
        return Err(Reason::InvalidGeneration.error());
    }
    if service
        .durable_endpoint_metadata
        .get(&row.id)
        .is_some_and(|metadata| metadata.operation_generation != row.operation_generation)
    {
        return Err(Reason::GenerationChanged.error());
    }
    let mut loaded = super::mcp_service::service_endpoints_to_mcp(&[&row])
        .pop()
        .ok_or_else(|| Reason::UntrustedContract.error())?;
    loaded.attachment_input = stored_projection(Some(&catalog), &loaded);
    if !matches!(
        loaded.attachment_input,
        Some(
            Projection::Stored(_)
                | Projection::ApprovalUpload
                | Projection::Im(_)
                | Projection::GithubJobLog
        )
    ) {
        return Err(Reason::UntrustedContract.error());
    }
    if super::mcp_service::endpoint_contract_digest(&loaded)
        != super::mcp_service::endpoint_contract_digest(endpoint)
    {
        return Err(Reason::ContractChanged.error());
    }
    Ok(())
}

pub(super) fn is_upload(endpoint: &McpToolEndpoint) -> bool {
    matches!(
        endpoint.attachment_input,
        Some(Projection::Stored(_) | Projection::ApprovalUpload)
    )
}

pub fn input_schema(endpoint: &McpToolEndpoint) -> Value {
    if matches!(endpoint.attachment_input, Some(Projection::ApprovalUpload)) {
        return json!({"type":"object","additionalProperties":false,"required":["attachment_id"],
            "properties":{"attachment_id":{"type":"string","description":"Attachment ID from this live owner conversation."},"file_name":{"type":"string","description":"Optional nonempty filename. Defaults to the attachment name."}}});
    }
    let mut schema = endpoint
        .request_body_schema
        .clone()
        .unwrap_or_else(|| json!({}));
    let properties = schema["properties"]
        .as_object_mut()
        .expect("trusted object schema");
    properties.remove("file");
    properties.insert("attachment_id".into(),json!({"type":"string","description":"Attachment ID from this live owner conversation; never a URL or file path."}));
    schema["required"] = json!(["attachment_id", "parent_type", "parent_node"]);
    schema
}

/// Typed fields-list only; generic proxy response semantics remain unchanged.
pub(crate) fn validate_field_response(status: u16, text: &str) -> AppResult<()> {
    use diagnostics::{self as diagnostic, Reason as Failure};
    let body = serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
    let code = body["code"].as_i64();
    if !(200..300).contains(&status) || code.is_some_and(|code| code != 0) {
        diagnostic::provider_failure(Failure::FieldReadProviderError, status, code);
        return Err(AppError::BadRequest(format!(
            "Base field read failed (Lark code {}); verify connection scopes and Base access",
            code.map(|code| code.to_string())
                .unwrap_or_else(|| "unknown".into())
        )));
    }
    if code != Some(0) || !body["data"]["items"].is_array() {
        diagnostic::provider_failure(Failure::FieldReadInvalidResponse, status, code);
        return Err(AppError::BadRequest(
            "Base field schema returned an invalid response".into(),
        ));
    }
    diagnostic::success(Some(status));
    Ok(())
}

/// Only a complete, uncontradicted refusal proves that an upload failed.
/// Match the Drive Upload All permission responses and the missing-scope
/// response. Unknown codes and mismatched statuses remain ambiguous.
pub(super) fn upload_refused(status: u16, body: &Value) -> bool {
    let status_matches = match body["code"].as_i64() {
        Some(99991672) => matches!(status, 200 | 400 | 403),
        Some(1061002 | 1061041 | 1061044) => matches!(status, 200 | 400),
        Some(1061003) => matches!(status, 200 | 404),
        Some(1061004 | 1061073 | 1061500) => matches!(status, 200 | 403),
        _ => false,
    };
    status_matches && no_upload_receipt(body)
}

pub(super) fn no_upload_receipt(body: &Value) -> bool {
    let data = &body["data"];
    data.is_null()
        || (data.is_object() && data.get("file_token").is_none() && data.get("code").is_none())
}

pub fn validate_response(endpoint: &McpToolEndpoint, status: u16, text: &str) -> AppResult<()> {
    use diagnostics::{self as diagnostic, Reason as Failure};
    let body: Value = serde_json::from_str(text).map_err(|_| {
        diagnostic::failure(Failure::UploadInvalidResponse, Some(status), None);
        AppError::BadRequest("Attachment upload returned an invalid response".into())
    })?;
    if (200..300).contains(&status) && body["code"].as_i64().is_none() {
        diagnostic::failure(Failure::UploadInvalidResponse, Some(status), None);
        return Err(AppError::BadRequest(
            "Attachment upload returned an invalid response".into(),
        ));
    }
    let (field, access) = if matches!(endpoint.attachment_input, Some(Projection::ApprovalUpload)) {
        ("code", "approval")
    } else {
        ("file_token", "Base")
    };
    if !(200..300).contains(&status) || body["code"].as_i64() != Some(0) {
        diagnostic::provider_failure(Failure::UploadProviderError, status, body["code"].as_i64());
        return Err(AppError::BadRequest(format!(
            "Attachment upload failed (Lark code {}); no usable {field} was returned; verify the connection scopes and {access} access",
            body["code"]
                .as_i64()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "unknown".into())
        )));
    }
    if body["data"][field]
        .as_str()
        .is_none_or(|value| value.trim().is_empty())
    {
        diagnostic::failure(Failure::UploadInvalidResponse, Some(status), Some(0));
        return Err(AppError::BadRequest(format!(
            "Attachment upload failed; no usable {field} was returned"
        )));
    }
    diagnostic::success(Some(status));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::mcp_service::{endpoint_contract_digest, prepare_proxy_tool_call};

    fn service() -> super::super::mcp_service::McpToolService {
        super::super::mcp_service::McpToolService {
            checks_app_access: false,
            workspace_destinations_pending: false,
            service_id: "catalog".into(),
            service_name: "Lark".into(),
            service_slug: "api-lark".into(),
            description: None,
            service_category: "connection".into(),
            endpoints: Vec::new(),
            durable_endpoint_metadata: Default::default(),
            source: super::super::mcp_service::McpToolSource::Platform {
                downstream_service_id: "catalog".into(),
            },
            executable: true,
            is_generic_proxy: false,
            invalid_openapi_contract: false,
            recommended_skills: Vec::new(),
            recommended_skill_refs: None,
            skills_revision: None,
            proxy_operation_policy: None,
        }
    }

    fn compiled(slug: &str) -> (DownstreamService, McpToolEndpoint) {
        let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
        catalog.slug = slug.into();
        catalog.created_by = "system".into();
        let spec = catalog_spec_registry::spec_for_slug(slug).unwrap();
        let input = catalog_spec_sync::destination_endpoint_inputs(&catalog, &spec)
            .unwrap()
            .into_iter()
            .find(|input| input.name == UPLOAD_OPERATION)
            .unwrap();
        let endpoint = McpToolEndpoint {
            endpoint_id: "upload".into(),
            name: input.name,
            method: input.method,
            path: input.path,
            target_id: input.target_id,
            parameters: input.parameters,
            request_body_schema: input.request_body_schema,
            request_content_type: input.request_content_type,
            request_body_required: input.request_body_required,
            response: input.response,
            ..Default::default()
        };
        (catalog, endpoint)
    }

    fn composite_endpoints(slug: &str) -> (DownstreamService, Vec<McpToolEndpoint>) {
        let (catalog, _) = compiled(slug);
        let endpoints = catalog_spec_sync::destination_endpoint_inputs(
            &catalog,
            &catalog_spec_registry::spec_for_slug(slug).unwrap(),
        )
        .unwrap()
        .into_iter()
        .map(|input| McpToolEndpoint {
            endpoint_id: input.name.clone(),
            name: input.name,
            method: input.method,
            path: input.path,
            target_id: input.target_id,
            parameters: input.parameters,
            request_body_schema: input.request_body_schema,
            request_content_type: input.request_content_type,
            request_body_required: input.request_body_required,
            response: input.response,
            async_operation: input.async_operation,
            ..Default::default()
        })
        .collect();
        (catalog, endpoints)
    }

    #[test]
    fn input_comparison_preserves_wire_normalization() {
        let a = McpToolEndpoint {
            method: "POST".into(),
            request_content_type: Some("application/json".into()),
            ..Default::default()
        };
        let mut b = a.clone();
        b.method = "post".into();
        b.request_content_type = Some("application/json; charset=utf-8".into());
        b.parameters = Some(Value::Null);
        b.request_body_schema = Some(Value::Null);
        assert!(same_inputs(&a, &b));
        b.parameters = Some(json!([]));
        assert!(!same_inputs(&a, &b));
        b.parameters = None;
        b.request_body_schema = Some(json!({}));
        assert!(!same_inputs(&a, &b));
    }

    #[test]
    fn stored_projection_batch_compiles_once_and_rechecks_live_inputs() {
        let (mut catalog, mut rows) = composite_endpoints("api-lark");
        let expected: Vec<_> = rows
            .iter()
            .map(|row| stored_projection(Some(&catalog), row))
            .collect();
        let before = catalog_spec_sync::HOSTED_COMPILATIONS.get();
        stored_projections(Some(&catalog), &mut rows);
        assert_eq!(catalog_spec_sync::HOSTED_COMPILATIONS.get() - before, 1);
        for (row, projection) in rows.iter().zip(expected) {
            if row.name != COMPOSITE_OPERATION {
                assert_eq!(row.attachment_input, projection, "{}", row.name);
            }
        }
        let upload = rows
            .iter()
            .position(|row| row.name == UPLOAD_OPERATION)
            .unwrap();
        assert!(matches!(
            rows[upload].attachment_input,
            Some(Projection::Stored(_))
        ));
        rows[upload].request_body_required = !rows[upload].request_body_required;
        stored_projections(Some(&catalog), &mut rows);
        assert_eq!(rows[upload].attachment_input, Some(Projection::Refused));
        rows[upload].request_body_required = !rows[upload].request_body_required;
        catalog.created_by = "user".into();
        stored_projections(Some(&catalog), &mut rows);
        assert_eq!(rows[upload].attachment_input, Some(Projection::Refused));
    }

    #[test]
    fn lark_base_write_projection_binds_every_dependency_and_rejects_missing_or_edited_inputs() {
        for slug in ["api-lark", "api-lark-bot", "api-feishu", "api-feishu-bot"] {
            let (catalog, raw) = composite_endpoints(slug);
            let mut endpoints = raw.clone();
            stored_projections(Some(&catalog), &mut endpoints);
            let composite = endpoints
                .iter()
                .find(|ep| ep.name == COMPOSITE_OPERATION)
                .unwrap();
            let Some(Projection::Managed(mark)) = &composite.attachment_input else {
                panic!("missing trusted composite")
            };
            assert_eq!(mark.contract_digests.len(), 3);
            assert!(prepare_proxy_tool_call(&service(), composite, &json!({})).is_err());
            for name in [
                COMPOSITE_OPERATION,
                FIELDS_OPERATION,
                UPLOAD_OPERATION,
                CREATE_OPERATION,
            ] {
                let mut edited = raw.clone();
                edited
                    .iter_mut()
                    .find(|ep| ep.name == name)
                    .unwrap()
                    .request_body_required ^= true;
                stored_projections(Some(&catalog), &mut edited);
                assert_eq!(
                    edited
                        .iter()
                        .find(|ep| ep.name == COMPOSITE_OPERATION)
                        .unwrap()
                        .attachment_input,
                    Some(Projection::Refused)
                );
                if name != COMPOSITE_OPERATION {
                    let mut missing = raw.clone();
                    missing.retain(|ep| ep.name != name);
                    stored_projections(Some(&catalog), &mut missing);
                    assert_eq!(
                        missing
                            .iter()
                            .find(|ep| ep.name == COMPOSITE_OPERATION)
                            .unwrap()
                            .attachment_input,
                        Some(Projection::Refused)
                    );
                }
            }
            let mut untrusted = raw;
            stored_projections(None, &mut untrusted);
            assert_eq!(
                untrusted
                    .iter()
                    .find(|ep| ep.name == COMPOSITE_OPERATION)
                    .unwrap()
                    .attachment_input,
                Some(Projection::Refused)
            );
        }
    }

    #[test]
    fn lark_attachment_projection_requires_system_identity_and_all_execution_inputs() {
        for slug in ["api-lark", "api-lark-bot", "api-feishu", "api-feishu-bot"] {
            let (catalog, endpoint) = compiled(slug);
            assert!(matches!(
                stored_projection(Some(&catalog), &endpoint),
                Some(Projection::Stored(_))
            ));
            let mut custom = catalog.clone();
            custom.created_by = "user".into();
            assert_eq!(
                stored_projection(Some(&custom), &endpoint),
                Some(Projection::Refused)
            );
            custom.created_by = "system".into();
            custom.slug = "custom-lark".into();
            assert_eq!(
                stored_projection(Some(&custom), &endpoint),
                Some(Projection::Refused)
            );
            assert_eq!(
                stored_projection(None, &endpoint),
                Some(Projection::Refused)
            );
            let mut variants = Vec::new();
            let mut edited = endpoint.clone();
            edited.path = "/other".into();
            variants.push(edited);
            let mut edited = endpoint.clone();
            edited.method = "PUT".into();
            variants.push(edited);
            let mut edited = endpoint.clone();
            edited.parameters = Some(
                json!([{"name":"evil","in":"query","required":true,"schema":{"type":"string"}}]),
            );
            variants.push(edited);
            let mut edited = endpoint.clone();
            edited.request_body_schema.as_mut().unwrap()["properties"]["size"]["type"] =
                json!("string");
            variants.push(edited);
            let mut edited = endpoint.clone();
            edited.request_content_type = Some("application/json".into());
            variants.push(edited);
            let mut edited = endpoint.clone();
            edited.request_body_required = false;
            variants.push(edited);
            let mut edited = endpoint.clone();
            edited.target_id = Some("foreign-origin".into());
            variants.push(edited);
            let mut edited = endpoint.clone();
            edited.name = "other".into();
            variants.push(edited);
            for mut edited in variants {
                edited.attachment_input = stored_projection(Some(&catalog), &edited);
                assert_eq!(edited.attachment_input, Some(Projection::Refused));
                assert!(prepare_proxy_tool_call(&service(), &edited, &json!({})).is_err());
            }
        }
    }

    #[test]
    fn lark_attachment_projection_is_versioned_and_absent_contract_digest_is_unchanged() {
        let (catalog, mut endpoint) = compiled("api-lark");
        let old = endpoint_contract_digest(&endpoint);
        let legacy = json!({"contract_version":"nyxid-exact-endpoint.v1","endpoint_id":endpoint.endpoint_id,
            "method":endpoint.method,"path":endpoint.path,"parameters":endpoint.parameters,
            "request_body_schema":endpoint.request_body_schema,"request_content_type":endpoint.request_content_type,
            "request_body_required":endpoint.request_body_required,"response":endpoint.response});
        assert_eq!(old, super::super::mcp_service::canonical_sha256(legacy));
        endpoint.attachment_input = stored_projection(Some(&catalog), &endpoint);
        assert_ne!(old, endpoint_contract_digest(&endpoint));
        let before = endpoint_contract_digest(&endpoint);
        if let Some(Projection::Stored(contract)) = &mut endpoint.attachment_input {
            contract.version += 1;
        }
        assert_ne!(before, endpoint_contract_digest(&endpoint));
        let schema = endpoint.request_body_schema.as_ref().unwrap();
        assert!(validate_mark(&json!({"field":"size","size_field":"size","filename_field":"file_name","version":1}),schema).is_none());
        assert!(validate_mark(&json!({"field":"file","size_field":"size","filename_field":"file_name","version":2}),schema).is_none());
        assert!(schema.get(MARK).is_none());
    }
}
