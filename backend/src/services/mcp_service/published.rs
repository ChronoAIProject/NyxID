//! Closed set of published operations. A candidate may restrict discovery,
//! but only a stored projection can enable an IM transformation.
use super::*;

#[derive(Default)]
pub(super) struct Prepared {
    pub(super) git_branch_read: bool,
    pub(super) git_ref: Option<Box<github::RefUpdate>>,
    pub(super) review_environments: Option<Box<str>>,
    pub(super) job_log: Option<Box<github::job_log::Options>>,
    pub(super) lark_message: Option<crate::services::lark_im_tool::MessageMode>,
    pub(super) managed_base: Option<crate::services::lark_base_writes::Prepared>,
    pub(super) base_attachment_read: Option<crate::services::lark_base_attachment_read::Arguments>,
    pub(super) image_publication: Option<crate::services::image_publication::Prepared>,
    pub(super) attachment_binding: Option<crate::services::lark_attachment_tool::Binding>,
}

pub(crate) fn available_without_chat(endpoint: &McpToolEndpoint) -> bool {
    !crate::services::lark_attachment_tool::is_attachment_operation(endpoint)
        && !crate::services::lark_base_attachment_read::candidate(endpoint)
        && !crate::services::image_publication::candidate(endpoint)
        && !crate::services::lark_im_tool::image_candidate(endpoint)
}

pub(super) fn require_ordinary(endpoint: &McpToolEndpoint) -> AppResult<()> {
    if github::job_log::candidate(endpoint) && !github::job_log::enabled(endpoint) {
        return Err(github::job_log::refused());
    }
    if crate::services::lark_base_attachment_read::candidate(endpoint) {
        return Err(crate::services::lark_base_attachment_read::forbidden());
    }
    if crate::services::image_publication::candidate(endpoint) {
        return Err(crate::services::image_publication::refused(
            "live_chat_required",
        ));
    }
    if crate::services::lark_attachment_tool::is_attachment_operation(endpoint)
        || matches!(
            endpoint.attachment_input,
            Some(crate::services::lark_attachment_tool::Projection::ImRefused)
        )
    {
        return Err(
            if crate::services::lark_attachment_tool::is_attachment_operation(endpoint) {
                crate::services::lark_attachment_tool::eligibility::Reason::LiveExecutionRequired
                    .error()
            } else {
                crate::services::lark_attachment_tool::refused()
            },
        );
    }
    Ok(())
}

pub(super) fn schema(
    endpoint: &McpToolEndpoint,
    generic: impl FnOnce(&McpToolEndpoint) -> serde_json::Value,
) -> serde_json::Value {
    if crate::services::lark_attachment_tool::is_upload(endpoint) {
        return crate::services::lark_attachment_tool::input_schema(endpoint);
    }
    let mut schema = generic(endpoint);
    if github::job_log::enabled(endpoint) {
        github::job_log::schema(&mut schema);
    }
    if crate::services::image_publication::candidate(endpoint) {
        schema["properties"]["author"] = serde_json::json!({"type": "string", "description": "Personal profile or organization author identifier for this connection."});
        schema["properties"]["company"]["description"] =
            serde_json::json!("Legacy alias for author.");
    }
    if crate::services::lark_im_tool::kind(endpoint).is_some()
        && let Some(body) = &endpoint.request_body_schema
    {
        schema["oneOf"] = body["oneOf"].clone();
        schema["additionalProperties"] = serde_json::json!(false);
    }
    schema
}

pub(super) fn prepare(
    endpoint: &McpToolEndpoint,
    body: &mut Option<bytes::Bytes>,
) -> AppResult<Prepared> {
    let mut lark_message = None;
    if let Some(kind) = crate::services::lark_im_tool::kind(endpoint) {
        let mut value: serde_json::Value =
            serde_json::from_slice(body.as_deref().unwrap_or_default())
                .map_err(|_| crate::services::lark_im_tool::invalid())?;
        match kind {
            crate::services::lark_im_tool::Kind::Message => {
                lark_message = Some(crate::services::lark_im_tool::normalize_message(
                    &mut value,
                )?);
                *body = Some(value.to_string().into());
            }
            crate::services::lark_im_tool::Kind::Image => {
                crate::services::lark_im_tool::image::validate(&value)?
            }
        }
    }
    Ok(Prepared {
        lark_message,
        ..Default::default()
    })
}

/// Only live chat dispatch can materialize attachment references. Ordinary,
/// exact, descriptor and background preparation continues to refuse candidates.
pub fn prepare_chat_proxy_tool_call<'a>(
    db: &'a mongodb::Database,
    keys: &'a EncryptionKeys,
    chat: Option<&'a crate::services::assistant_acknowledgement_service::ChatAuthority>,
    scopes: &'a crate::models::agent_operation_scope::OperationScopes,
    service: &'a McpToolService,
    endpoint: &'a McpToolEndpoint,
    args: &'a serde_json::Value,
) -> futures::future::BoxFuture<'a, AppResult<PreparedProxyCall>> {
    Box::pin(async move {
        if crate::services::lark_base_attachment_read::candidate(endpoint) {
            let read = crate::services::lark_base_attachment_read::Arguments::parse(
                args.clone(),
                chat,
                scopes,
                service,
                endpoint,
            )?;
            let mut prepared = prepare_proxy_tool_call_inner(service, endpoint, args)?;
            prepared.authorize_agent_operations(scopes, service, endpoint)?;
            prepared.operation.base_attachment_read = Some(read);
            return Ok(prepared);
        }
        if crate::services::image_publication::candidate(endpoint) {
            // Normalize the chat alias to the original published wire contract.
            // Existing draft, approval, and operation-generation fences stay valid.
            let mut args = args.clone();
            if let Some(obj) = args.as_object_mut()
                && let Some(author) = obj.remove("author")
            {
                if !author.is_string()
                    || obj.get("company").is_some_and(|company| company != &author)
                {
                    return Err(crate::services::image_publication::refused("author"));
                }
                obj.insert("company".into(), author);
            }
            let mut prepared = prepare_proxy_tool_call_inner(service, endpoint, &args)?;
            prepared.authorize_agent_operations(scopes, service, endpoint)?;
            let input = serde_json::from_slice(prepared.body.as_deref().unwrap_or_default())
                .map_err(|_| crate::services::image_publication::refused("arguments"))?;
            prepared.operation.image_publication = Some(
                crate::services::image_publication::prepare(
                    db, keys, chat, service, endpoint, &input,
                )
                .await?,
            );
            return Ok(prepared);
        }
        if let Some(validated) =
            crate::services::raw_attachment_tool::uses_handle(db, chat, service, endpoint, args)
                .await?
        {
            let materialized =
                crate::services::raw_attachment_tool::materialize(db, keys, validated).await?;
            if materialized.body.is_empty() {
                return Err(AppError::BadRequest(
                    "Resolved attachment content is empty; no file was uploaded".into(),
                ));
            }
            let mut route = endpoint.clone();
            route.request_content_type = None;
            route.request_body_schema = None;
            route.request_body_required = false;
            let mut route_args = args.clone();
            route_args
                .as_object_mut()
                .ok_or_else(crate::services::lark_attachment_tool::refused)?
                .remove("attachment_id");
            let mut prepared = prepare_proxy_tool_call_inner(service, &route, &route_args)?;
            // The MIME bound on the card is the final outbound MIME, including
            // when catalog or connection defaults declare another header.
            prepared
                .server_owned_headers
                .push(("content-type".into(), materialized.content_type.clone()));
            prepared.body = Some(materialized.body);
            prepared.body_content_type = Some(materialized.content_type);
            prepared.operation.attachment_binding = Some(materialized.binding);
            return Ok(prepared);
        }
        if !crate::services::lark_attachment_tool::is_attachment_operation(endpoint) {
            return prepare_proxy_tool_call(service, endpoint, args);
        }
        if endpoint.async_operation.is_some() {
            return Err(
                crate::services::lark_attachment_tool::eligibility::Reason::AsyncUnsupported
                    .error(),
            );
        }
        if matches!(
            endpoint.attachment_input,
            Some(crate::services::lark_attachment_tool::Projection::Managed(
                _
            ))
        ) {
            let mut prepared = prepare_proxy_tool_call_inner(service, endpoint, args)?;
            let chat = chat.ok_or_else(|| {
                crate::services::lark_attachment_tool::eligibility::Reason::NotLive.error()
            })?;
            let key = db
                .collection::<crate::models::api_key::ApiKey>("api_keys")
                .find_one(doc! {"_id":&chat.api_key_id,"is_active":true})
                .await?
                .ok_or_else(|| {
                    crate::services::lark_attachment_tool::eligibility::Reason::KeyIneligible
                        .error()
                })?;
            let body: serde_json::Value =
                serde_json::from_slice(prepared.body.as_deref().unwrap_or_default())
                    .map_err(|_| crate::services::lark_attachment_tool::refused())?;
            prepared.body = Some(
                serde_json::to_vec(&canonical_json(body.clone()))
                    .map_err(|_| crate::services::lark_attachment_tool::refused())?
                    .into(),
            );
            prepared.authorize_agent_operations(
                &key.assistant_operation_scopes,
                service,
                endpoint,
            )?;
            prepared.operation.managed_base = Some(
                Box::pin(crate::services::lark_base_writes::prepare(
                    db,
                    keys,
                    Some(chat),
                    service,
                    endpoint,
                    args,
                    &body,
                ))
                .await?,
            );
            return Ok(prepared);
        }
        let chat =
            crate::services::lark_attachment_tool::require_upload_chat(db, chat, service, endpoint)
                .await?;
        // Reuse route/policy preparation with no caller body. This private copy
        // changes only body construction; consent and identity keep the real endpoint.
        let mut route = endpoint.clone();
        route.request_content_type = None;
        route.request_body_schema = None;
        route.request_body_required = false;
        let mut prepared = prepare_proxy_tool_call_inner(service, &route, &serde_json::json!({}))?;
        use crate::services::agent_operation_scope_service::InputBody;
        let body_limited = prepared.authorize_operation_inputs(
            scopes,
            service,
            endpoint,
            InputBody::BeforeUpload,
        )?;
        let upload =
            crate::services::lark_attachment_tool::UploadArguments::new(args, body_limited)?;
        if let Some(body) = upload.scope_json() {
            prepared.authorize_operation_inputs(
                scopes,
                service,
                endpoint,
                InputBody::Request(body, Some("application/json")),
            )?;
        }
        let materialized = Box::pin(crate::services::lark_attachment_tool::materialize(
            db, keys, chat, endpoint, upload,
        ))
        .await?;
        if body_limited {
            prepared
                .server_owned_headers
                .push(("content-type".into(), materialized.content_type.clone()));
        }
        prepared.body = Some(materialized.body);
        prepared.body_content_type = Some(materialized.content_type);
        prepared.operation.attachment_binding = Some(materialized.binding);
        Ok(prepared)
    })
}

pub(super) async fn prepare_send(
    db: &mongodb::Database,
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
    body: &mut Option<bytes::Bytes>,
    body_content_type: &mut Option<String>,
) -> AppResult<()> {
    if let Some(kind) = crate::services::lark_im_tool::kind(endpoint) {
        crate::services::lark_attachment_tool::validate_contract(db, service, endpoint).await?;
        if kind == crate::services::lark_im_tool::Kind::Image {
            let materialized = crate::services::lark_im_tool::image::materialize(
                body.as_deref().unwrap_or_default(),
            )
            .await?;
            *body = Some(materialized.0);
            *body_content_type = Some(materialized.1);
            // Fetch/decode may await: keep the stored contract live, then
            // normal admission.http_egress rechecks authority at send time.
            crate::services::lark_attachment_tool::validate_contract(db, service, endpoint).await?;
        }
    }
    Ok(())
}

pub(super) fn bind_fields(
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
    catalog_service_slug: Option<&str>,
    is_generic_proxy_endpoint: bool,
) -> bool {
    let lark_fields = endpoint.name == crate::services::lark_attachment_tool::FIELDS_OPERATION
        && matches!(
            catalog_service_slug,
            Some("api-lark" | "api-feishu" | "api-lark-bot" | "api-feishu-bot")
        )
        && !is_generic_proxy_endpoint
        && service
            .durable_endpoint_metadata
            .get(&endpoint.endpoint_id)
            .is_some_and(|metadata| metadata.catalog_contract && metadata.operation_generation > 0);
    if lark_fields {
        crate::services::lark_attachment_tool::diagnostics::bind(&service.service_id);
        crate::services::lark_attachment_tool::diagnostics::enable();
    }
    lark_fields
}

pub(super) struct ResponseProjection {
    kind: Option<crate::services::lark_im_tool::Kind>,
    message_mode: Option<crate::services::lark_im_tool::MessageMode>,
}

impl Prepared {
    pub(super) fn response_projection(&self, endpoint: &McpToolEndpoint) -> ResponseProjection {
        ResponseProjection {
            kind: crate::services::lark_im_tool::kind(endpoint),
            message_mode: self.lark_message.clone(),
        }
    }
}

impl ResponseProjection {
    pub(super) fn apply(self, outcome: &mut McpToolExecutionOutcome) -> AppResult<()> {
        if let (Some(kind), McpToolExecutionOutcome::Response(response)) = (self.kind, outcome)
            && matches!(response.origin, ToolResponseOrigin::Downstream)
        {
            response.text = crate::services::lark_im_tool::response(
                kind,
                self.message_mode.as_ref(),
                response.status,
                &response.text,
            )?;
        }
        Ok(())
    }
}
