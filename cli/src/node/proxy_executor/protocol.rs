use super::super::credential_store::ServiceCredential;
use super::{
    NodeMetrics, NodeWsMessage, extract_response_headers, proxy_error_response, send_ws_message,
    with_sensitive_header,
};
use base64::Engine;
use nyxid_cloud_auth::aws_sigv4::{self, AwsCredentials};
use nyxid_service_adapters::ifttt;
use tokio::sync::mpsc;

pub(super) struct Clients<'a>(pub(super) &'a ifttt::Client);

impl Clients<'static> {
    pub(super) fn configured() -> Result<Self, &'static String> {
        static IFTTT: std::sync::LazyLock<
            std::result::Result<nyxid_service_adapters::ifttt::Client, String>,
        > = std::sync::LazyLock::new(|| {
            let builder = crate::tls::client_builder().map_err(|e| e.to_string())?;
            nyxid_service_adapters::ifttt::Client::new(builder).map_err(|e| e.to_string())
        });
        IFTTT.as_ref().map(Self)
    }

    pub(super) fn upload() -> Self {
        Self(ifttt::client())
    }
}

// Only the local credential can select a structured protocol.
pub(super) enum Protocol<'a> {
    Http,
    Signed(&'a str),
    Webhook(&'a str),
}

impl<'a> Protocol<'a> {
    pub(super) fn select(cred: &'a ServiceCredential) -> Self {
        if let Some(key) = cred.ifttt_key() {
            Self::Webhook(key)
        } else if let Some(json) = cred.aws_sigv4_credential() {
            Self::Signed(json)
        } else {
            Self::Http
        }
    }

    pub(super) fn requires_buffer(&self) -> bool {
        !matches!(self, Self::Http)
    }

    pub(super) fn forward_headers(
        &self,
        mut req_builder: reqwest::RequestBuilder,
        request: &serde_json::Value,
    ) -> (reqwest::RequestBuilder, ForwardedHeaders) {
        // RequestBuilder appends headers, so exclude signer-owned fields before signing.
        let is_aws_sigv4 = matches!(self, Self::Signed(_));
        let mut forwarded_headers = zeroize::Zeroizing::new(Vec::new());
        if let Some(headers) = request["headers"].as_object() {
            for (name, value) in headers {
                if name.eq_ignore_ascii_case("host") {
                    continue;
                }
                if let Some(v) = value.as_str() {
                    if is_aws_sigv4 {
                        let lower = name.to_ascii_lowercase();
                        if matches!(
                            lower.as_str(),
                            "authorization"
                                | "x-amz-date"
                                | "x-amz-content-sha256"
                                | "x-amz-security-token"
                        ) {
                            continue;
                        }
                    }
                    req_builder = with_sensitive_header(req_builder, name, v);
                    if is_aws_sigv4 {
                        forwarded_headers.push((name.clone(), v.to_string()));
                    }
                }
            }
        }
        (req_builder, forwarded_headers)
    }

    pub(super) fn sign(
        &self,
        mut req_builder: reqwest::RequestBuilder,
        method: &reqwest::Method,
        url: &str,
        forwarded_headers: &[(String, String)],
        body: &[u8],
    ) -> Result<reqwest::RequestBuilder, String> {
        if let Self::Signed(json) = self {
            let creds = AwsCredentials::from_json(json)
                .map_err(|e| format!("aws_sigv4 credential is malformed: {e}"))?;
            let signed =
                aws_sigv4::sign_request(method.as_str(), url, forwarded_headers, body, &creds)
                    .map_err(|e| format!("aws_sigv4 signing failed: {e}"))?;
            for header in signed {
                req_builder =
                    with_sensitive_header(req_builder, &header.name, header.value.as_str());
            }
        }
        Ok(req_builder)
    }
}

type ForwardedHeaders = zeroize::Zeroizing<Vec<(String, String)>>;

pub(super) async fn send_webhook(
    Clients(ifttt_client): Clients<'_>,
    key: &str,
    request: &serde_json::Value,
    effective_base_url: &str,
    metrics: &NodeMetrics,
    tx: &mpsc::Sender<NodeWsMessage>,
) {
    let request_id = request["request_id"].as_str().unwrap_or("");
    let method_str = request["method"].as_str().unwrap_or("GET");
    let path = request["path"].as_str().unwrap_or("/");
    let query = request["query"].as_str();
    let method = match reqwest::Method::from_bytes(method_str.as_bytes()) {
        Ok(method) => method,
        Err(_) => {
            metrics.record_error();
            let _ = send_ws_message(
                tx,
                proxy_error_response(request_id, "Invalid HTTP method", 400, false),
            )
            .await;
            return;
        }
    };
    let body = match request.get("body").and_then(serde_json::Value::as_str) {
        Some(encoded) => match base64::engine::general_purpose::STANDARD.decode(encoded) {
            Ok(bytes) => Some(bytes),
            Err(_) => {
                metrics.record_error();
                let _ = send_ws_message(
                    tx,
                    proxy_error_response(request_id, "Invalid base64 request body", 400, false),
                )
                .await;
                return;
            }
        },
        None => None,
    };
    let ifttt_headers = zeroize::Zeroizing::new(
        request["headers"]
            .as_object()
            .map(|headers| {
                headers
                    .iter()
                    .filter_map(|(name, value)| {
                        value
                            .as_str()
                            .map(|value| (name.clone(), value.to_string()))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
    );
    match ifttt_client
        .forward(
            effective_base_url,
            &method,
            path,
            query,
            key,
            body.as_deref(),
            &ifttt_headers,
        )
        .await
    {
        Ok(response) => {
            let status = response.status().as_u16();
            // The adapter returns a locally constructed, credential-free receipt.
            let headers = extract_response_headers(&response);
            let bytes = response.bytes().await.expect("buffered IFTTT receipt");
            metrics.record_success();
            let _ = send_ws_message(
                tx,
                serde_json::json!({
                    "type": "proxy_response", "request_id": request_id,
                    "status": status, "headers": headers,
                    "body": base64::engine::general_purpose::STANDARD.encode(bytes),
                })
                .to_string(),
            )
            .await;
        }
        Err(error) => {
            metrics.record_error();
            let status = if matches!(error, nyxid_service_adapters::ifttt::Error::Transport(_)) {
                502
            } else {
                400
            };
            let _ = send_ws_message(
                tx,
                proxy_error_response(request_id, &error.to_string(), status, false),
            )
            .await;
        }
    }
}
