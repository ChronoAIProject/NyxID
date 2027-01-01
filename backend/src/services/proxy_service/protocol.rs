use super::{
    AppError, AppResult, DelegatedCredential, ForwardRequestError, ProxyBody, ProxyTarget,
    SecretHeaders, sensitive_header_value,
};
use crate::services::{
    assistant_service_execution::HttpEgressGuard, proxy_destination::http::Clients,
    telnyx_platform_service,
};
use nyxid_cloud_auth::aws_sigv4::{self, AwsCredentials};
use nyxid_service_adapters::{ifttt, ifttt_mcp};

#[derive(Clone, Copy)]
pub(super) enum Adapter {
    Webhook,
    OAuth,
}

impl Adapter {
    pub(super) fn select(target: &ProxyTarget) -> Option<Self> {
        match target.auth_method.as_str() {
            ifttt::AUTH_METHOD => Some(Self::Webhook),
            ifttt_mcp::AUTH_METHOD => Some(Self::OAuth),
            _ => None,
        }
    }

    pub(super) fn validate_configuration(self, target: &ProxyTarget) -> AppResult<()> {
        if target.service.identity_propagation_mode != "none"
            || target.service.forward_access_token
            || target.service.inject_delegation_token
            || !target.ws_frame_injections.is_empty()
        {
            return Err(AppError::BadRequest(
                "IFTTT does not support identity, access-token, delegation-token, or WebSocket frame injection".into(),
            ));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn forward(
        self,
        clients: &Clients,
        target: &ProxyTarget,
        method: &reqwest::Method,
        path: &str,
        query: Option<&str>,
        body: ProxyBody,
        outbound_headers: &SecretHeaders,
        egress_guard: Option<&HttpEgressGuard<'_>>,
    ) -> Result<reqwest::Response, ForwardRequestError> {
        let body = body.buffered().map_err(ForwardRequestError::Preparation)?;
        if let Some(guard) = egress_guard {
            Box::pin(guard.revalidate())
                .await
                .map_err(ForwardRequestError::PreDispatchRejected)?;
        }
        match self {
            Self::Webhook => clients
                .ifttt()
                .map_err(ForwardRequestError::Preparation)?
                .forward(
                    &target.base_url,
                    method,
                    path,
                    query,
                    &target.credential,
                    body.as_deref(),
                    outbound_headers,
                )
                .await
                .map_err(|error| match error {
                    ifttt::Error::Transport(error) => ForwardRequestError::from(error),
                    ifttt::Error::Destination
                    | ifttt::Error::Credential
                    | ifttt::Error::Method
                    | ifttt::Error::Path
                    | ifttt::Error::Query
                    | ifttt::Error::Json
                    | ifttt::Error::Values => {
                        ForwardRequestError::Preparation(AppError::BadRequest(error.to_string()))
                    }
                }),
            Self::OAuth => {
                let validate =
                    || -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + '_>> {
                        Box::pin(async {
                            match egress_guard {
                                Some(guard) => guard.revalidate().await.is_ok(),
                                None => true,
                            }
                        })
                    };
                clients
                    .ifttt_mcp()
                    .map_err(ForwardRequestError::Preparation)?
                    .forward_with_guard(
                        &target.base_url,
                        method,
                        path,
                        query,
                        &target.credential,
                        body.as_deref(),
                        egress_guard.map(|_| &validate as &ifttt_mcp::DispatchGuard<'_>),
                    )
                    .await
                    .map_err(|error| match error {
                        ifttt_mcp::Error::PreDispatchRejected => {
                            ForwardRequestError::PreDispatchRejected(AppError::Conflict(
                                "Assistant authority changed before operation dispatch".into(),
                            ))
                        }
                        ifttt_mcp::Error::Transport(error) => ForwardRequestError::from(error),
                        ifttt_mcp::Error::OutcomeUnknown => ForwardRequestError::OutcomeUnknown,
                        ifttt_mcp::Error::Request | ifttt_mcp::Error::Destination => {
                            ForwardRequestError::Preparation(AppError::BadRequest(
                                error.to_string(),
                            ))
                        }
                        _ => {
                            ForwardRequestError::Application(AppError::Internal(error.to_string()))
                        }
                    })
            }
        }
    }
}

/// Enforce the IFTTT contract before either direct or node dispatch. A node may
/// resolve an empty destination from its local credential configuration.
pub(crate) fn validate_protocol_request(
    target: &ProxyTarget,
    method: &reqwest::Method,
    path: &str,
    query: Option<&str>,
    body: Option<&[u8]>,
    node_routed: bool,
) -> AppResult<()> {
    let Some(adapter) = Adapter::select(target) else {
        return Ok(());
    };
    adapter.validate_configuration(target)?;
    match adapter {
        Adapter::OAuth => {
            if node_routed {
                return Err(AppError::BadRequest(
                    "IFTTT OAuth connections use server routing".into(),
                ));
            }
            ifttt_mcp::validate_request(&target.base_url, method, path, query, body)
                .map_err(|error| AppError::BadRequest(error.to_string()))?;
        }
        Adapter::Webhook => {
            let base_url = if node_routed && target.base_url.is_empty() {
                ifttt::BASE_URL
            } else {
                &target.base_url
            };
            ifttt::validate_request(base_url, method, path, query, body)
                .map_err(|error| AppError::BadRequest(error.to_string()))?;
        }
    }
    Ok(())
}

pub(crate) fn validate_protocol_delegation(
    target: &ProxyTarget,
    delegated: &[DelegatedCredential],
) -> AppResult<()> {
    if Adapter::select(target).is_some() && !delegated.is_empty() {
        return Err(AppError::BadRequest(
            "IFTTT does not support delegated provider credentials".into(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_upgrade(target: &ProxyTarget) -> AppResult<()> {
    match Adapter::select(target) {
        Some(Adapter::OAuth) => Err(AppError::BadRequest(
            "IFTTT OAuth does not support WebSocket upgrades".into(),
        )),
        Some(Adapter::Webhook) => Err(AppError::BadRequest(ifttt::Error::Method.to_string())),
        None => Ok(()),
    }
}

pub(super) fn sign_request(
    mut request: reqwest::RequestBuilder,
    target: &ProxyTarget,
    method: &reqwest::Method,
    url: &reqwest::Url,
    signed_input: &SecretHeaders,
    body: &ProxyBody,
) -> AppResult<reqwest::RequestBuilder> {
    let body_bytes: &[u8] = match body {
        ProxyBody::Buffered(Some(b)) => b.as_ref(),
        ProxyBody::Buffered(None) => &[][..],
        ProxyBody::Streaming(_) => {
            return Err(AppError::BadRequest(
                "Signed body authentication requires a bounded structured body".into(),
            ));
        }
    };
    let creds = AwsCredentials::from_json(&target.credential).map_err(|e| {
        tracing::error!(error = %e, "aws_sigv4 credential malformed");
        AppError::BadRequest(
            "The aws_sigv4 credential is malformed. Expected JSON with fields: access_key_id, secret_access_key, region, service.".to_string()
        )
    })?;
    let signed_headers =
        aws_sigv4::sign_request(method.as_str(), url.as_str(), signed_input, body_bytes, &creds)
            .map_err(|e| {
                tracing::error!(error = %e, "aws_sigv4 request signing failed");
                AppError::BadRequest(
                    "Failed to sign the request for aws_sigv4. Verify the credential's region and service are correct.".to_string()
                )
            })?;
    for header in signed_headers {
        request = request.header(&header.name, sensitive_header_value(&header.value)?);
    }
    Ok(request)
}

type ManagedExecutor = for<'a> fn(
    &'a mongodb::Database,
    std::sync::Arc<crate::services::billing::BillingService>,
    crate::services::billing::BillingRouteContext,
    ProxyTarget,
    &'a str,
    &'a str,
    Option<&'a str>,
    &'a [u8],
    Option<crate::services::service_concurrency_service::Lease>,
    crate::services::assistant_service_execution::OwnedHttpEgressGuard,
) -> futures::future::BoxFuture<
    'a,
    Result<
        telnyx_platform_service::ManagedResponse,
        telnyx_platform_service::ManagedExecutionError,
    >,
>;

/// Selection does not admit a request. The executor still checks the funded
/// direct route and the server-held credential before starting its worker.
pub(crate) fn managed_executor(target: &ProxyTarget) -> Option<ManagedExecutor> {
    telnyx_platform_service::contract(&target.service)
        .map(|_| telnyx_platform_service::execute as ManagedExecutor)
}
