use base64::Engine;
use futures::StreamExt;
use nyxid_cloud_auth::aws_sigv4::{self, AwsCredentials};
use reqwest::Client;
use tokio::sync::mpsc;

use super::credential_store::CredentialStore;
use super::error::Result;
use super::metrics::NodeMetrics;
use super::signing::{self, ReplayGuard};
use super::ws_client::NodeWsMessage;

/// Header names do not classify credentials: defaults may carry arbitrary
/// secret names. Redact every transported value in request Debug output.
pub(crate) fn sensitive_header_value(
    value: &str,
) -> std::result::Result<reqwest::header::HeaderValue, reqwest::header::InvalidHeaderValue> {
    let mut value = reqwest::header::HeaderValue::from_str(value)?;
    value.set_sensitive(true);
    Ok(value)
}
fn with_sensitive_header(
    builder: reqwest::RequestBuilder,
    name: &str,
    value: &str,
) -> reqwest::RequestBuilder {
    match sensitive_header_value(value) {
        Ok(value) => builder.header(name, value),
        // Keep reqwest's deferred invalid-header failure; it never installs
        // the invalid value in the transport's header map.
        Err(_) => builder.header(name, value),
    }
}
fn transport_error_category(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "Downstream request timed out"
    } else if error.is_connect() {
        "Downstream connection failed"
    } else {
        "Downstream request failed"
    }
}

/// Maximum chunk size for streaming responses (64 KB raw bytes).
const MAX_CHUNK_SIZE: usize = 64 * 1024;

/// Content types that should be streamed regardless of size.
const STREAMING_CONTENT_TYPES: &[&str] = &[
    "text/event-stream",
    "video/",
    "audio/",
    "application/octet-stream",
    "image/",
    "application/pdf",
];

/// Threshold above which responses are streamed rather than buffered (256 KB).
const STREAM_SIZE_THRESHOLD: u64 = 256 * 1024;

async fn verify_proxy_request(
    request: &serde_json::Value,
    signing_secret: Option<&str>,
    replay_guard: &tokio::sync::Mutex<ReplayGuard>,
) -> std::result::Result<(), &'static str> {
    let secret = signing_secret
        .filter(|key| key.len() == 64)
        .ok_or("Node HTTP proxy requires a configured signing secret")?;
    let (Some(timestamp), Some(nonce), Some(signature)) = (
        request["timestamp"].as_str(),
        request["nonce"].as_str().filter(|nonce| !nonce.is_empty()),
        request["signature"].as_str(),
    ) else {
        return Err("Node HTTP proxy requires a signed request");
    };
    if !signing::verify_request_signature(request, secret, signature) {
        return Err("HMAC signature verification failed");
    }
    if !replay_guard.lock().await.check(timestamp, nonce) {
        return Err("Request rejected: replay or expired timestamp");
    }
    Ok(())
}

/// Execute a proxy request and return the WS response message(s).
///
/// For non-streaming responses, returns a single `proxy_response` JSON string.
/// For streaming responses, sends `proxy_response_start`, one or more chunk
/// messages, and `proxy_response_end` through the provided channel. The chunk
/// encoding is negotiated during the node `auth_ok` handshake.
#[allow(clippy::too_many_arguments)]
pub async fn execute_proxy_request(
    request: &serde_json::Value,
    credentials: &CredentialStore,
    signing_secret: Option<&str>,
    replay_guard: &tokio::sync::Mutex<ReplayGuard>,
    metrics: &NodeMetrics,
    tx: &mpsc::Sender<NodeWsMessage>,
    use_binary_proxy_chunks: bool,
    http_client: &Client,
) {
    static IFTTT: std::sync::LazyLock<
        std::result::Result<nyxid_service_adapters::ifttt::Client, String>,
    > = std::sync::LazyLock::new(|| {
        let builder = crate::tls::client_builder().map_err(|e| e.to_string())?;
        nyxid_service_adapters::ifttt::Client::new(builder).map_err(|e| e.to_string())
    });
    let ifttt_client = match IFTTT.as_ref() {
        Ok(client) => client,
        Err(error) => {
            metrics.record_error();
            let request_id = request["request_id"].as_str().unwrap_or("");
            let _ = send_ws_message(
                tx,
                proxy_error_response(
                    request_id,
                    &format!("HTTP client configuration failed: {error}"),
                    502,
                    false,
                ),
            )
            .await;
            return;
        }
    };
    execute_proxy_request_with_ifttt_client(
        request,
        credentials,
        signing_secret,
        replay_guard,
        metrics,
        tx,
        use_binary_proxy_chunks,
        http_client,
        ifttt_client,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_proxy_request_with_ifttt_client(
    request: &serde_json::Value,
    credentials: &CredentialStore,
    signing_secret: Option<&str>,
    replay_guard: &tokio::sync::Mutex<ReplayGuard>,
    metrics: &NodeMetrics,
    tx: &mpsc::Sender<NodeWsMessage>,
    use_binary_proxy_chunks: bool,
    http_client: &Client,
    ifttt_client: &nyxid_service_adapters::ifttt::Client,
) {
    execute_proxy_request_inner(
        request,
        credentials,
        signing_secret,
        replay_guard,
        metrics,
        tx,
        use_binary_proxy_chunks,
        http_client,
        ifttt_client,
        None,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_proxy_upload(
    request: &serde_json::Value,
    credentials: &CredentialStore,
    replay_guard: &tokio::sync::Mutex<ReplayGuard>,
    metrics: &NodeMetrics,
    tx: &mpsc::Sender<NodeWsMessage>,
    http_client: &Client,
    upload: super::proxy_upload::VerifiedUpload,
) {
    execute_proxy_request_inner(
        request,
        credentials,
        None,
        replay_guard,
        metrics,
        tx,
        true,
        http_client,
        nyxid_service_adapters::ifttt::client(),
        Some(upload),
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn execute_proxy_request_inner(
    request: &serde_json::Value,
    credentials: &CredentialStore,
    signing_secret: Option<&str>,
    replay_guard: &tokio::sync::Mutex<ReplayGuard>,
    metrics: &NodeMetrics,
    tx: &mpsc::Sender<NodeWsMessage>,
    use_binary_proxy_chunks: bool,
    http_client: &Client,
    ifttt_client: &nyxid_service_adapters::ifttt::Client,
    upload: Option<super::proxy_upload::VerifiedUpload>,
) {
    let request_id = request["request_id"].as_str().unwrap_or("");
    let service_slug = request["service_slug"].as_str().unwrap_or("");

    let target_selected = request.get("target_id").is_some_and(|id| !id.is_null());
    let base_url = request["base_url"].as_str().unwrap_or("");
    if target_selected && base_url.is_empty() {
        metrics.record_error();
        let _ = send_ws_message(
            tx,
            proxy_error_response_with_reason(
                request_id,
                "Target-selected request is missing its authorized base URL",
                502,
                false,
                Some("target_base_url_missing"),
            ),
        )
        .await;
        return;
    }
    if upload.is_none()
        && (target_selected || request.get("signature_version").is_some())
        && (!(if target_selected {
            request["signature_version"].as_u64() == Some(2)
        } else {
            request["signature_version"].as_u64() == Some(3)
        }) || signing_secret.is_none()
            || request["signature"].as_str().is_none())
    {
        metrics.record_error();
        let _ = send_ws_message(
            tx,
            proxy_error_response(
                request_id,
                if target_selected {
                    "Target-selected requests require HTTP signature v2"
                } else {
                    "Ordinary versioned requests require HTTP signature v3"
                },
                403,
                false,
            ),
        )
        .await;
        return;
    }
    // Streaming uploads arrive with a separately verified opening and body.
    if upload.is_none()
        && let Err(message) = verify_proxy_request(request, signing_secret, replay_guard).await
    {
        metrics.record_error();
        let _ = send_ws_message(tx, proxy_error_response(request_id, message, 403, false)).await;
        return;
    }

    if !credentials.permits_destination(
        service_slug,
        base_url,
        request["path"].as_str().unwrap_or("/"),
        false,
    ) {
        metrics.record_error();
        let _ = send_ws_message(tx, destination_refusal(request_id)).await;
        return;
    }
    // 2. Look up credentials for this service
    let cred = match credentials.get(service_slug) {
        Some(c) => c,
        None => {
            metrics.record_error();
            let _ = send_ws_message(
                tx,
                proxy_error_response_with_reason(
                    request_id,
                    &format!("No credentials configured for service '{service_slug}'"),
                    502,
                    true,
                    Some("credential_missing"),
                ),
            )
            .await;
            return;
        }
    };

    if upload.is_some() && (cred.aws_sigv4_credential().is_some() || cred.ifttt_key().is_some()) {
        let _ = send_ws_message(
            tx,
            proxy_error_response(
                request_id,
                "This credential requires a bounded structured request",
                400,
                false,
            ),
        )
        .await;
        return;
    }
    let fixed_transfer = request["target_id"].as_str() == Some("nyxid:zoho-lark-transfer");
    let zoho_transfer = fixed_transfer && is_zoho_transfer_read(request, base_url);
    if fixed_transfer && !zoho_transfer && !is_lark_transfer_request(request, base_url) {
        metrics.record_error();
        let _ = send_ws_message(tx, destination_refusal(request_id)).await;
        return;
    }
    if target_selected
        && !cred.header().is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("Authorization")
                && if zoho_transfer {
                    value.starts_with("Zoho-oauthtoken ")
                } else {
                    value.starts_with("Bearer ")
                }
        })
    {
        metrics.record_error();
        let _ = send_ws_message(
            tx,
            proxy_error_response(
                request_id,
                "Target-selected requests require a bearer credential",
                403,
                false,
            ),
        )
        .await;
        return;
    }
    // 3. Build the downstream HTTP request
    let method_str = request["method"].as_str().unwrap_or("GET");
    let path = request["path"].as_str().unwrap_or("/");
    let query = request["query"].as_str();

    // Legacy requests with an empty base_url resolve from local credential config.
    let effective_base_url = if base_url.is_empty() {
        match cred.target_url() {
            Some(url) => url,
            None => {
                metrics.record_error();
                let _ = send_ws_message(
                    tx,
                    proxy_error_response(
                        request_id,
                        &format!(
                            "No target URL configured for service '{service_slug}'. \
                             Run on the node-agent machine: nyxid node credentials set-url --service {service_slug} --url <URL> (owner login required; existing local secret is preserved) \
                             (`nyxid node credentials` is node-side only, not available on the user-side CLI)."
                        ),
                        502,
                        false,
                    ),
                )
                .await;
                return;
            }
        }
    } else {
        base_url
    };

    let normalized_path = if path.starts_with('/') {
        nyxid_service_adapters::SecretText::from(path)
    } else {
        nyxid_service_adapters::SecretText::concat(&["/", path])
    };

    if let Some(key) = cred.ifttt_key() {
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
                let status = if matches!(error, nyxid_service_adapters::ifttt::Error::Transport(_))
                {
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
        return;
    }

    let url = credential_url(
        effective_base_url.trim_end_matches('/'),
        &normalized_path,
        query,
        cred,
    );

    if !credentials.permits_wire_url(service_slug, &url, false) {
        metrics.record_error();
        let _ = send_ws_message(tx, destination_refusal(request_id)).await;
        return;
    }
    let method = reqwest::Method::from_bytes(method_str.as_bytes()).unwrap_or(reqwest::Method::GET);
    let destination_client;
    let http_client = if target_selected || upload.as_ref().is_some_and(|upload| upload.git()) {
        destination_client = match target_http_client(
            fixed_transfer
                && method_str == "POST"
                && path == "/open-apis/drive/v1/files/upload_all",
        ) {
            Ok(client) => client,
            Err(error) => {
                let _ = send_ws_message(
                    tx,
                    proxy_error_response(
                        request_id,
                        &format!("TLS client configuration failed: {error}"),
                        502,
                        false,
                    ),
                )
                .await;
                return;
            }
        };
        &destination_client
    } else {
        http_client
    };
    let mut req_builder = http_client.request(method.clone(), url.as_str());

    // 4. Collect forwarded headers. We accumulate them in `forwarded_headers`
    //    as well as applying them to the builder so SigV4 can sign over the
    //    exact set that will be sent.
    //
    //    For aws_sigv4 we strip caller-supplied managed headers
    //    (Authorization, X-Amz-Date, X-Amz-Content-Sha256, X-Amz-Security-Token)
    //    before attaching — the signer step below adds canonical values
    //    and reqwest's `.header()` appends rather than replaces, so
    //    keeping caller values would produce duplicate headers on the
    //    wire (Codex review BLOCKER 8).
    let is_aws_sigv4 = cred.aws_sigv4_credential().is_some();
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

    // 5. Inject header credentials (legacy header/bearer path).
    if upload.as_ref().is_some_and(|upload| upload.git()) {
        let Some((_, token)) = cred.header().filter(|(name, value)| {
            name.eq_ignore_ascii_case("Authorization") && value.starts_with("Bearer ")
        }) else {
            let _ = send_ws_message(
                tx,
                proxy_error_response(
                    request_id,
                    "GitHub git requires a token credential",
                    400,
                    false,
                ),
            )
            .await;
            return;
        };
        req_builder =
            req_builder.basic_auth("x-access-token", Some(token.trim_start_matches("Bearer ")));
    } else if let Some((hdr_name, hdr_value)) = cred.header() {
        req_builder = with_sensitive_header(req_builder, hdr_name, hdr_value);
    }

    // 6. Decode the body up front so the SigV4 path can hash it before
    //    it's attached. Skipping decode errors keeps behavior identical
    //    to the pre-#716 code for non-SigV4 paths.
    let body_bytes: Option<Vec<u8>> = request["body"]
        .as_str()
        .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok());

    // 6a. AWS SigV4: compute the signature over the final URL + forwarded
    //     headers + body, then append the SigV4 headers (Authorization,
    //     X-Amz-Date, X-Amz-Content-Sha256, optional X-Amz-Security-Token).
    if let Some(creds_json) = cred.aws_sigv4_credential() {
        let creds = match AwsCredentials::from_json(creds_json) {
            Ok(c) => c,
            Err(e) => {
                metrics.record_error();
                let _ = send_ws_message(
                    tx,
                    proxy_error_response(
                        request_id,
                        &format!("aws_sigv4 credential is malformed: {e}"),
                        500,
                        false,
                    ),
                )
                .await;
                return;
            }
        };
        let body_for_sig: &[u8] = body_bytes.as_deref().unwrap_or(&[]);
        let signed = match aws_sigv4::sign_request(
            method.as_str(),
            &url,
            &forwarded_headers,
            body_for_sig,
            &creds,
        ) {
            Ok(s) => s,
            Err(e) => {
                metrics.record_error();
                let _ = send_ws_message(
                    tx,
                    proxy_error_response(
                        request_id,
                        &format!("aws_sigv4 signing failed: {e}"),
                        500,
                        false,
                    ),
                )
                .await;
                return;
            }
        };
        for header in signed {
            req_builder = with_sensitive_header(req_builder, &header.name, header.value.as_str());
        }
    }

    let streamed_request = upload.is_some();
    // 6b. Attach the body now that any signing pass that needed to read
    //     it has run.
    if let Some(upload) = upload {
        req_builder = req_builder.body(upload.into_body());
    } else if let Some(bytes) = body_bytes {
        req_builder = req_builder.body(bytes);
    }

    // 7. Execute request
    let binding = credentials.destination_binding(service_slug).cloned();
    match REDIRECT_BINDING.scope(binding, req_builder.send()).await {
        Ok(mut response) => {
            if nyxid_service_adapters::response_location::HEADERS
                .iter()
                .any(|name| response.headers().contains_key(*name))
            {
                let initial = reqwest::Url::parse(&url).ok();
                let url_credential = cred
                    .path_prefix()
                    .or_else(|| cred.query_param())
                    .map(|(_, v)| v);
                for name in nyxid_service_adapters::response_location::HEADERS {
                    let safe = response.headers().get_all(name).iter().all(|value| {
                        let Ok(reference) = value.to_str() else {
                            return false;
                        };
                        // reqwest may have followed a redirect. Forward the reference only
                        // if it has the same meaning at both ends of that redirect chain.
                        initial.as_ref().is_some_and(|initial| {
                            initial.join(reference).ok().is_some_and(|destination| {
                                let external_download = name == "location"
                                    && response.status().is_redirection()
                                    && destination.origin() != initial.origin()
                                    && destination.origin() != response.url().origin();
                                let same_service = !base_url.is_empty()
                                    && initial.origin() == response.url().origin();
                                (external_download || same_service)
                                    && response.url().join(reference).ok().as_ref()
                                        == Some(&destination)
                            })
                        }) && !url_credential.is_some_and(|credential| {
                            nyxid_service_adapters::response_location::carries_credential(
                                reference, credential,
                            )
                        })
                    });
                    if !safe {
                        response.headers_mut().remove(name);
                    }
                }
            }
            let status = response.status().as_u16();
            let is_streaming =
                fixed_transfer || streamed_request || should_stream_response(&response, status);

            if is_streaming {
                stream_proxy_response(
                    request_id,
                    status,
                    response,
                    tx,
                    use_binary_proxy_chunks,
                    metrics,
                )
                .await;
            } else {
                let headers = extract_response_headers(&response);
                match response.bytes().await {
                    Ok(body) => {
                        let body_b64 = base64::engine::general_purpose::STANDARD.encode(&body);
                        metrics.record_success();
                        let _ = send_ws_message(
                            tx,
                            serde_json::json!({
                                "type": "proxy_response",
                                "request_id": request_id,
                                "status": status,
                                "headers": headers,
                                "body": body_b64,
                            })
                            .to_string(),
                        )
                        .await;
                    }
                    Err(_) => {
                        metrics.record_error();
                        let _ = send_ws_message(
                            tx,
                            proxy_error_response(
                                request_id,
                                "Downstream response body failed",
                                502,
                                false,
                            ),
                        )
                        .await;
                    }
                }
            }
        }
        Err(error) => {
            metrics.record_error();
            let _ = send_ws_message(
                tx,
                proxy_error_response(request_id, transport_error_category(&error), 502, false),
            )
            .await;
        }
    }
}

fn is_zoho_transfer_read(request: &serde_json::Value, origin: &str) -> bool {
    if !matches!(
        origin,
        "https://mail.zoho.com"
            | "https://mail.zoho.eu"
            | "https://mail.zoho.in"
            | "https://mail.zoho.com.au"
            | "https://mail.zoho.jp"
            | "https://mail.zohocloud.ca"
            | "https://mail.zoho.sa"
            | "https://mail.zoho.com.cn"
    ) || request["method"].as_str() != Some("GET")
        || !request["query"].is_null()
    {
        return false;
    }
    let Some(path) = request["path"].as_str() else {
        return false;
    };
    let segments: Vec<&str> = path.split('/').collect();
    let id = |segment: &str| {
        segment
            .parse::<u64>()
            .is_ok_and(|value| value > 0 && value.to_string() == segment)
    };
    match segments.as_slice() {
        [
            "",
            "api",
            "accounts",
            account,
            "folders",
            folder,
            "messages",
            message,
            "attachmentinfo",
        ] => [account, folder, message]
            .into_iter()
            .all(|segment| id(segment)),
        [
            "",
            "api",
            "accounts",
            account,
            "folders",
            folder,
            "messages",
            message,
            "attachments",
            attachment,
        ] => [account, folder, message, attachment]
            .into_iter()
            .all(|segment| id(segment)),
        _ => false,
    }
}

fn is_lark_transfer_request(request: &serde_json::Value, origin: &str) -> bool {
    origin == "https://open.larksuite.com"
        && match (request["method"].as_str(), request["path"].as_str()) {
            (Some("GET"), Some("/open-apis/drive/v1/files")) => true,
            (
                Some("POST"),
                Some(
                    "/open-apis/drive/v1/files/upload_prepare"
                    | "/open-apis/drive/v1/files/upload_all",
                ),
            ) => request["query"].is_null(),
            _ => false,
        }
}

#[cfg(any(test, feature = "node-proxy-test"))]
tokio::task_local! { pub static TARGET_HTTP_CLIENT_BUILDER: std::sync::Arc<dyn Fn() -> reqwest::ClientBuilder + Send + Sync>; }

fn target_http_client(fixed_upload: bool) -> std::result::Result<Client, String> {
    #[cfg(any(test, feature = "node-proxy-test"))]
    if let Ok(builder) = TARGET_HTTP_CLIENT_BUILDER.try_with(|build| build()) {
        return build_target_http_client(builder, fixed_upload).map_err(|e| e.to_string());
    }
    if fixed_upload {
        return crate::tls::client_builder()
            .map_err(|e| e.to_string())
            .and_then(|builder| {
                build_target_http_client(builder, true).map_err(|e| e.to_string())
            });
    }
    static CLIENT: std::sync::LazyLock<std::result::Result<Client, String>> =
        std::sync::LazyLock::new(|| {
            crate::tls::client_builder()
                .map_err(|e| e.to_string())
                .and_then(|builder| {
                    build_target_http_client(builder, false).map_err(|e| e.to_string())
                })
        });
    CLIENT.clone()
}

fn build_target_http_client(
    builder: reqwest::ClientBuilder,
    fixed_upload: bool,
) -> std::result::Result<Client, reqwest::Error> {
    let builder = if fixed_upload {
        builder
            .retry(reqwest::retry::never())
            .pool_max_idle_per_host(0)
    } else {
        builder
    };
    builder
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(10))
        .pool_idle_timeout(std::time::Duration::from_secs(90))
        .build()
}

// reqwest evaluates its client-wide redirect policy while polling the individual request.
tokio::task_local! { static REDIRECT_BINDING: Option<super::destination::DestinationBinding>; }

fn node_redirect(attempt: reqwest::redirect::Attempt<'_>) -> reqwest::redirect::Action {
    let next = attempt.url();
    let same_origin = attempt
        .previous()
        .first()
        .is_some_and(|initial| initial.origin() == next.origin());
    let approved = REDIRECT_BINDING
        .try_with(|binding| {
            binding
                .as_ref()
                .is_none_or(|binding| binding.permits_url(next.clone(), false))
        })
        .unwrap_or(false);
    if !same_origin || !approved || !next.username().is_empty() || next.password().is_some() {
        attempt.stop()
    } else if attempt.previous().len() > 10 {
        attempt.error("Too many redirects")
    } else {
        attempt.follow()
    }
}

pub fn build_http_client() -> Result<Client> {
    Ok(crate::tls::client_builder()?
        .redirect(reqwest::redirect::Policy::custom(node_redirect))
        .connect_timeout(std::time::Duration::from_secs(10))
        .pool_idle_timeout(std::time::Duration::from_secs(90))
        .build()?)
}

/// Stream a proxy response back through the WebSocket channel.
///
/// Control messages (start, end, error) are sent as JSON text frames.
/// When the server advertises `proxy_binary_chunks=true`, data chunks are sent
/// as binary frames with the format:
///   `[36 bytes: request_id as ASCII UUID][remaining: raw data]`
/// Otherwise the agent falls back to legacy JSON `proxy_response_chunk`
/// messages with base64-encoded payloads.
async fn stream_proxy_response(
    request_id: &str,
    status: u16,
    response: reqwest::Response,
    tx: &mpsc::Sender<NodeWsMessage>,
    use_binary_proxy_chunks: bool,
    metrics: &NodeMetrics,
) {
    let headers = extract_response_headers(&response);

    // Send start (text frame -- JSON control message)
    let start_msg = serde_json::json!({
        "type": "proxy_response_start",
        "request_id": request_id,
        "status": status,
        "headers": headers,
    });
    if !send_ws_message(tx, start_msg.to_string()).await {
        metrics.record_error();
        return;
    }

    // Pre-compute the request_id prefix for binary frames (36 bytes ASCII UUID)
    let id_bytes = request_id.as_bytes();

    // Stream chunks using the negotiated encoding.
    let mut stream = response.bytes_stream();
    let mut had_error = false;

    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(bytes) => {
                for sub_chunk in bytes.chunks(MAX_CHUNK_SIZE) {
                    if use_binary_proxy_chunks {
                        // Binary frame: [36-byte request_id][raw data]
                        let mut frame = Vec::with_capacity(id_bytes.len() + sub_chunk.len());
                        frame.extend_from_slice(id_bytes);
                        frame.extend_from_slice(sub_chunk);
                        if tx.send(NodeWsMessage::Binary(frame)).await.is_err() {
                            had_error = true;
                            break;
                        }
                    } else {
                        let chunk_msg = serde_json::json!({
                            "type": "proxy_response_chunk",
                            "request_id": request_id,
                            "data": base64::engine::general_purpose::STANDARD.encode(sub_chunk),
                        });
                        if !send_ws_message(tx, chunk_msg.to_string()).await {
                            had_error = true;
                            break;
                        }
                    }
                }
                if had_error {
                    break;
                }
            }
            Err(_) => {
                let err_msg = serde_json::json!({
                    "type": "proxy_error",
                    "request_id": request_id,
                    "error": "Downstream response stream failed",
                    "status": 502,
                });
                let _ = send_ws_message(tx, err_msg.to_string()).await;
                metrics.record_error();
                return;
            }
        }
    }

    if had_error {
        metrics.record_error();
        return;
    }

    // Send end (text frame -- JSON control message)
    let end_msg = serde_json::json!({
        "type": "proxy_response_end",
        "request_id": request_id,
    });
    let _ = send_ws_message(tx, end_msg.to_string()).await;
    metrics.record_success();
}

async fn send_ws_message(tx: &mpsc::Sender<NodeWsMessage>, message: String) -> bool {
    tx.send(NodeWsMessage::Text(message)).await.is_ok()
}

/// Decide whether a downstream response should be streamed rather than buffered.
fn should_stream_response(response: &reqwest::Response, status: u16) -> bool {
    if status == reqwest::StatusCode::PARTIAL_CONTENT.as_u16() {
        return true;
    }

    let ct = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let ct_lower = ct.to_lowercase();
    if STREAMING_CONTENT_TYPES
        .iter()
        .any(|prefix| ct_lower.starts_with(prefix))
    {
        return true;
    }

    // Stream when content-length is absent (unknown size) or exceeds the threshold
    match response.content_length() {
        None => true,
        Some(len) => len > STREAM_SIZE_THRESHOLD,
    }
}

/// Extract response headers as a JSON object.
fn extract_response_headers(response: &reqwest::Response) -> serde_json::Value {
    let mut headers = serde_json::Map::new();
    for (name, value) in response.headers() {
        if let Ok(v) = value.to_str() {
            headers.insert(
                name.as_str().to_string(),
                serde_json::Value::String(v.to_string()),
            );
        }
    }
    serde_json::Value::Object(headers)
}

fn proxy_error_response(request_id: &str, error: &str, status: u16, retryable: bool) -> String {
    proxy_error_response_with_reason(request_id, error, status, retryable, None)
}

/// Like `proxy_error_response` but also emits a machine-readable
/// `reason` tag so the backend can distinguish specific classes of
/// failure (e.g. a locally-missing credential) from generic node/proxy
/// errors without string-matching. Older backends that don't know
/// about the tag simply ignore the extra field.
pub(super) fn destination_refusal(request_id: &str) -> String {
    proxy_error_response_with_reason(
        request_id,
        "Destination refused by node credential binding",
        403,
        false,
        Some("node_credential_destination_mismatch"),
    )
}

fn proxy_error_response_with_reason(
    request_id: &str,
    error: &str,
    status: u16,
    retryable: bool,
    reason: Option<&str>,
) -> String {
    let mut payload = serde_json::json!({
        "type": "proxy_error",
        "request_id": request_id,
        "error": error,
        "status": status,
        "retryable": retryable,
    });
    if let Some(reason) = reason
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert(
            "reason".to_string(),
            serde_json::Value::String(reason.to_string()),
        );
    }
    payload.to_string()
}

pub(super) fn credential_url(
    base: &str,
    normalized_path: &str,
    query: Option<&str>,
    credential: &super::credential_store::ServiceCredential,
) -> nyxid_service_adapters::SecretText {
    let (separator, prefix, secret) = credential
        .path_prefix()
        .map_or(("", "", ""), |(prefix, value)| ("/", prefix, value));
    let query = query.filter(|q| !q.is_empty());
    let url = nyxid_service_adapters::SecretText::concat(&[
        base,
        separator,
        prefix,
        secret,
        normalized_path,
        if query.is_some() { "?" } else { "" },
        query.unwrap_or_default(),
    ]);
    match credential.query_param() {
        Some((name, value)) => append_query_param(&url, name, value),
        None => url,
    }
}

pub fn append_query_param(
    url: &str,
    param_name: &str,
    param_value: &str,
) -> nyxid_service_adapters::SecretText {
    nyxid_service_adapters::SecretText::with_query_param(url, param_name, param_value)
}

#[cfg(test)]
pub(super) const TEST_SIGNING_SECRET: &str =
    "3737373737373737373737373737373737373737373737373737373737373737";

#[cfg(test)]
pub(super) fn signed_test_request(request: &serde_json::Value) -> serde_json::Value {
    signed_test_request_at(request, chrono::Utc::now())
}

#[cfg(test)]
fn signed_test_request_at(
    request: &serde_json::Value,
    timestamp: chrono::DateTime<chrono::Utc>,
) -> serde_json::Value {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let mut request = request.clone();
    request["timestamp"] = timestamp.to_rfc3339().into();
    request["nonce"] = uuid::Uuid::new_v4().to_string().into();
    let message = ["timestamp", "nonce", "method", "path", "query", "body"]
        .map(|name| request[name].as_str().unwrap_or_default())
        .join("\n");
    let mut mac = Hmac::<Sha256>::new_from_slice(&[0x37; 32]).unwrap();
    mac.update(message.as_bytes());
    request["signature"] = hex::encode(mac.finalize().into_bytes()).into();
    request
}

#[cfg(test)]
mod tests {
    use super::append_query_param;

    #[test]
    fn http_and_ws_requests_redact_custom_defaults_and_sigv4_material() {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let client = reqwest::Client::new();
        let credentials = super::AwsCredentials {
            access_key_id: "distinctive-aws-key-id".to_owned().into(),
            secret_access_key: "distinctive-aws-signing-secret".to_owned().into(),
            session_token: Some("distinctive-aws-session-token".to_owned().into()),
            region: "us-east-1".to_owned(),
            service: "execute-api".to_owned(),
        };
        let mut builder = super::with_sensitive_header(
            client.get("https://example.test/"),
            "x-unfamiliar-capability",
            "distinctive-default-secret",
        );
        builder =
            super::with_sensitive_header(builder, "x-custom-auth", "distinctive-credential-secret");
        for header in
            super::aws_sigv4::sign_request("GET", "https://example.test/", &[], &[], &credentials)
                .unwrap()
        {
            builder = super::with_sensitive_header(builder, &header.name, header.value.as_str());
        }
        let request = builder.build().unwrap();
        assert!(request.headers().values().all(|value| value.is_sensitive()));
        let debug = format!("{request:?}");
        let mut ws = "wss://example.test/".into_client_request().unwrap();
        ws.headers_mut().insert(
            "x-unfamiliar-capability",
            super::sensitive_header_value("distinctive-default-secret").unwrap(),
        );
        ws.headers_mut().insert(
            "authorization",
            super::sensitive_header_value("Bearer distinctive-credential-secret").unwrap(),
        );
        let ws_debug = format!("{ws:?}");
        for secret in [
            "distinctive-default-secret",
            "distinctive-credential-secret",
            "distinctive-aws-key-id",
            "distinctive-aws-session-token",
        ] {
            assert!(!debug.contains(secret));
            assert!(!ws_debug.contains(secret));
        }
    }

    #[tokio::test]
    async fn release_contract_proxy_requires_authentication_before_credential_lookup() {
        use super::super::{config::NodeConfig, secret_backend::SecretBackend};
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let backend = SecretBackend::new("file", "node", dir.path()).unwrap();
        let config: NodeConfig = serde_json::from_value(serde_json::json!({
            "server":{"url":"ws://localhost"}, "node":{"id":"node","auth_token_encrypted":""}
        }))
        .unwrap();
        let credentials = CredentialStore::from_config_with_backend(&config, &backend).unwrap();
        let request = serde_json::json!({"request_id":"test","service_slug":"unconfigured"});
        let (tx, mut rx) = mpsc::channel(1);
        let signed = signed_test_request(&request);
        let mut tampered = signed.clone();
        tampered["path"] = "/different".into();
        let mut empty_nonce = signed.clone();
        empty_nonce["nonce"] = "".into();
        let expired =
            signed_test_request_at(&request, chrono::Utc::now() - chrono::Duration::hours(1));
        let replay = tokio::sync::Mutex::new(ReplayGuard::new());
        let key = Some(TEST_SIGNING_SECRET);
        let no_key = "Node HTTP proxy requires a configured signing secret";
        let unsigned = "Node HTTP proxy requires a signed request";
        let bad_mac = "HMAC signature verification failed";
        let stale = "Request rejected: replay or expired timestamp";
        for (frame, local_secret, status, message) in [
            (&request, key, 403, unsigned),
            (&request, None, 403, no_key),
            (&signed, None, 403, no_key),
            (&signed, Some("short"), 403, no_key),
            (&empty_nonce, key, 403, unsigned),
            (&tampered, key, 403, bad_mac),
            (&expired, key, 403, stale),
            (
                &signed,
                key,
                502,
                "No credentials configured for service 'unconfigured'",
            ),
            (&signed, key, 403, stale),
        ] {
            execute_proxy_request(
                frame,
                &credentials,
                local_secret,
                &replay,
                &NodeMetrics::new(),
                &tx,
                false,
                &build_http_client().unwrap(),
            )
            .await;
            let NodeWsMessage::Text(frame) = rx.recv().await.unwrap() else {
                panic!("expected response");
            };
            let frame: serde_json::Value = serde_json::from_str(&frame).unwrap();
            assert_eq!(frame["type"], "proxy_error");
            assert_eq!(frame["request_id"], "test");
            assert_eq!(frame["status"], status);
            assert_eq!(frame["error"], message);
            assert_eq!(frame["retryable"], status == 502);
        }
    }

    #[tokio::test]
    async fn node_endpoint_2126_server_target_wins_over_stale_local_target() {
        use super::super::{config::NodeConfig, secret_backend::SecretBackend};
        use super::*;
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let old = MockServer::start().await;
        let new = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/health"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&old)
            .await;
        Mock::given(method("GET"))
            .and(path("/health"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&new)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let backend = SecretBackend::new("file", "node", dir.path()).unwrap();
        let mut config: NodeConfig = serde_json::from_value(serde_json::json!({
            "server":{"url":"ws://localhost"},"node":{"id":"node","auth_token_encrypted":""}
        }))
        .unwrap();
        config
            .set_no_auth_via("monitor", Some(&old.uri()), &backend)
            .unwrap();
        let credentials = CredentialStore::from_config_with_backend(&config, &backend).unwrap();
        let request = serde_json::json!({"request_id":uuid::Uuid::new_v4().to_string(), "service_slug":"monitor", "base_url":new.uri(), "method":"GET", "path":"/health", "headers":{}});
        let (tx, mut rx) = mpsc::channel(8);
        execute_proxy_request(
            &signed_test_request(&request),
            &credentials,
            Some(TEST_SIGNING_SECRET),
            &tokio::sync::Mutex::new(ReplayGuard::new()),
            &NodeMetrics::new(),
            &tx,
            false,
            &build_http_client().unwrap(),
        )
        .await;
        let NodeWsMessage::Text(frame) = rx.recv().await.unwrap() else {
            panic!("expected proxy response")
        };
        let frame: serde_json::Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(frame["status"], 200);
    }

    #[tokio::test]
    async fn destination_binding_checks_legacy_frames_and_stops_redirects() {
        use super::super::{config::NodeConfig, secret_backend::SecretBackend};
        use super::*;
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{header, method, path},
        };

        let allowed = MockServer::start().await;
        let other = MockServer::start().await;
        let value = uuid::Uuid::new_v4().to_string();
        let base = format!("{}/api", allowed.uri());
        Mock::given(method("GET"))
            .and(path("/api/ping"))
            .and(header("X-Local", value.as_str()))
            .respond_with(ResponseTemplate::new(204))
            .expect(2)
            .mount(&allowed)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/redirect"))
            .respond_with(ResponseTemplate::new(302).insert_header("Location", other.uri()))
            .expect(1)
            .mount(&allowed)
            .await;
        for (path_name, location) in [("inside", "/api/ping"), ("outside-prefix", "/outside")] {
            Mock::given(method("GET"))
                .and(path(format!("/api/{path_name}")))
                .respond_with(ResponseTemplate::new(302).insert_header("Location", location))
                .expect(1)
                .mount(&allowed)
                .await;
        }
        Mock::given(path("/outside"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&allowed)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let vault = SecretBackend::new("file", "node", dir.path()).unwrap();
        let mut config = NodeConfig::new("ws://localhost".into(), "node".into(), "file".into());
        config
            .add_header_credential_via("monitor", "X-Local", &value, Some(&base), &vault)
            .unwrap();
        let store = CredentialStore::from_config_with_backend(&config, &vault).unwrap();
        let client = build_http_client().unwrap();
        let replay = tokio::sync::Mutex::new(ReplayGuard::new());
        let metrics = NodeMetrics::new();
        let check = async |store: &CredentialStore, base: &str, path: &str| {
            let (tx, mut rx) = mpsc::channel(8);
            let request = signed_test_request(&serde_json::json!({
                "request_id": "local", "service_slug":"monitor", "base_url": base,
                "method":"GET", "path":path, "headers":{}
            }));
            execute_proxy_request(
                &request,
                store,
                Some(TEST_SIGNING_SECRET),
                &replay,
                &metrics,
                &tx,
                false,
                &client,
            )
            .await;
            let NodeWsMessage::Text(msg) = rx.recv().await.unwrap() else {
                panic!("expected text")
            };
            serde_json::from_str::<serde_json::Value>(&msg).unwrap()
        };
        assert_eq!(check(&store, "", "/ping").await["status"], 204);
        assert_eq!(check(&store, &base, "/redirect").await["status"], 302);
        assert_eq!(check(&store, &base, "/inside").await["status"], 204);
        assert_eq!(check(&store, &base, "/outside-prefix").await["status"], 302);
        // Withhold the secret from this snapshot. A denial must precede missing-credential handling.
        config
            .credential_generation_fences
            .0
            .entry("monitor".into())
            .or_default()
            .insert("slot".into(), 1);
        let fenced = CredentialStore::from_config_with_backend(&config, &vault).unwrap();
        assert!(fenced.get("monitor").is_none());
        for (base, path) in [
            (other.uri(), "/ping"),
            (allowed.uri(), "/outside"),
            (allowed.uri().replacen("http:", "https:", 1), "/api/ping"),
        ] {
            let frame = check(&fenced, &base, path).await;
            assert_eq!(frame["reason"], "node_credential_destination_mismatch");
            assert_eq!(frame["retryable"], false);
        }
        assert!(other.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn selected_request_without_base_url_never_uses_local_credential_target() {
        use super::super::config::{CredentialConfig, NodeConfig};
        use super::super::encryption::LocalEncryption;
        use hmac::{Hmac, Mac};
        use sha2::Sha256;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let configured_url = format!("http://{}", listener.local_addr().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let encryption = LocalEncryption::load_or_generate(dir.path()).unwrap();
        let mut config: NodeConfig = toml::from_str(
            r#"
                [server]
                url = "https://nyxid.test"
                [node]
                id = "test-node"
                auth_token_encrypted = ""
            "#,
        )
        .unwrap();
        config.credentials.insert(
            "workspace".into(),
            CredentialConfig::new_header(
                "Authorization".into(),
                Some(encryption.encrypt("Bearer fixture-token").unwrap()),
                Some(configured_url),
            ),
        );
        let credentials = super::CredentialStore::from_config(&config, &encryption).unwrap();
        let secret = "ab".repeat(32);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let replay = tokio::sync::Mutex::new(super::ReplayGuard::new());
        let metrics = super::NodeMetrics::new();
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(1))
            .build()
            .unwrap();
        for missing in [false, true] {
            let mut request = serde_json::json!({
                "request_id": "missing-target-origin", "service_id": "workspace-id",
                "service_slug": "workspace", "target_id": "docs", "signature_version": 2,
                "base_url": "", "method": "POST", "path": "/v1/documents/doc:batchUpdate",
                "query": "", "body": "", "timestamp": chrono::Utc::now().to_rfc3339(),
                "nonce": uuid::Uuid::new_v4().to_string(),
            });
            let message = serde_json::json!([
                "nyxid-node-http.v2",
                request["timestamp"],
                request["nonce"],
                request["service_id"],
                request["service_slug"],
                request["target_id"],
                "",
                request["method"],
                request["path"],
                "",
                "",
            ])
            .to_string();
            let mut mac = Hmac::<Sha256>::new_from_slice(&hex::decode(&secret).unwrap()).unwrap();
            mac.update(message.as_bytes());
            request["signature"] = hex::encode(mac.finalize().into_bytes()).into();
            if missing {
                request.as_object_mut().unwrap().remove("base_url");
            }
            // The verifier independently rejects the origin even with a matching HMAC.
            assert!(!super::signing::verify_request_signature(
                &request,
                &secret,
                request["signature"].as_str().unwrap(),
            ));
            super::execute_proxy_request(
                &request,
                &credentials,
                Some(&secret),
                &replay,
                &metrics,
                &tx,
                false,
                &client,
            )
            .await;
            let Some(super::NodeWsMessage::Text(frame)) = rx.recv().await else {
                panic!("expected a node error frame");
            };
            let response: serde_json::Value = serde_json::from_str(&frame).unwrap();
            assert_eq!(response["type"], "proxy_error");
            assert_eq!(response["status"], 502);
            assert_eq!(response["reason"], "target_base_url_missing");
            assert_eq!(response["retryable"], false);
        }
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), listener.accept(),)
                .await
                .is_err(),
            "the configured local target must receive no connection"
        );
    }

    #[tokio::test]
    async fn ifttt_node_uses_local_encrypted_key_and_rejects_unsafe_calls() {
        use super::super::config::NodeConfig;
        use super::super::secret_backend::SecretBackend;
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let backend = SecretBackend::new("file", "node", dir.path()).unwrap();
        let mut config: NodeConfig = serde_json::from_value(serde_json::json!({
            "server":{"url":"ws://localhost"}, "node":{"id":"node","auth_token_encrypted":""}
        }))
        .unwrap();
        let key = "ifttt_node_test_key-NOT_REAL";
        config
            .add_ifttt_credential_via("api-ifttt", key, None, &backend)
            .unwrap();
        assert_eq!(
            config.credentials["api-ifttt"].injection_method,
            "ifttt_webhook"
        );
        assert!(!toml::to_string(&config).unwrap().contains(key));
        let credentials = CredentialStore::from_config_with_backend(&config, &backend).unwrap();
        assert!(credentials.get("api-ifttt").unwrap().header().is_none());
        assert!(
            credentials
                .get("api-ifttt")
                .unwrap()
                .raw_credential()
                .is_none()
        );
        let mut fixture = nyxid_service_adapters::test_support::fixture(
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
        let body = br#"{"event":"inside","body":{"nested":true},"authorization":"payload"}"#;
        let mut request = serde_json::json!({
            "request_id":"request", "service_slug":"api-ifttt", "base_url":"",
            "method":"POST", "path":"trigger/event/json", "body":base64::engine::general_purpose::STANDARD.encode(body),
            "headers":{"User-Agent":"node-custom/1"}
        });
        let (tx, mut rx) = mpsc::channel(4);
        let guard = tokio::sync::Mutex::new(ReplayGuard::new());
        let metrics = NodeMetrics::new();
        let http_client = build_http_client().unwrap();
        execute_proxy_request_with_ifttt_client(
            &signed_test_request(&request),
            &credentials,
            Some(TEST_SIGNING_SECRET),
            &guard,
            &metrics,
            &tx,
            false,
            &http_client,
            &fixture.client,
        )
        .await;
        let NodeWsMessage::Text(receipt) = rx.recv().await.unwrap() else {
            panic!("expected text receipt")
        };
        assert!(!receipt.contains(key));
        let received = fixture.requests.recv().await.unwrap();
        assert!(
            String::from_utf8_lossy(&received)
                .starts_with(&format!("POST /trigger/event/json/with/key/{key} HTTP/1.1"))
        );
        assert!(String::from_utf8_lossy(&received).contains("user-agent: node-custom/1"));
        assert!(received.ends_with(body));
        // Backend node frames encode absent HTTP bodies as empty base64 strings.
        request["path"] = "trigger/event_only".into();
        request["body"] = "".into();
        execute_proxy_request_with_ifttt_client(
            &signed_test_request(&request),
            &credentials,
            Some(TEST_SIGNING_SECRET),
            &guard,
            &metrics,
            &tx,
            false,
            &http_client,
            &fixture.client,
        )
        .await;
        let NodeWsMessage::Text(receipt) = rx.recv().await.unwrap() else {
            panic!("expected receipt")
        };
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&receipt).unwrap()["status"],
            200
        );
        let received = fixture.requests.recv().await.unwrap();
        assert!(received.ends_with(b"\r\n\r\n{}"));
        for (method, path) in [
            ("GET", "trigger/event"),
            ("POST", "trigger/e/with/key/injected"),
            ("POST", "trigger/%252f/json"),
        ] {
            request["method"] = method.into();
            request["path"] = path.into();
            execute_proxy_request_with_ifttt_client(
                &signed_test_request(&request),
                &credentials,
                Some(TEST_SIGNING_SECRET),
                &guard,
                &metrics,
                &tx,
                false,
                &http_client,
                &fixture.client,
            )
            .await;
            let NodeWsMessage::Text(error) = rx.recv().await.unwrap() else {
                panic!("expected error")
            };
            let error: serde_json::Value = serde_json::from_str(&error).unwrap();
            assert_eq!(error["type"], "proxy_error");
            assert_eq!(error["retryable"], false);
            assert_eq!(error["status"], 400);
            assert!(fixture.requests.try_recv().is_err());
        }
        // Unknown modes fail closed at store load; they never fall back to Header.
        config
            .credentials
            .get_mut("api-ifttt")
            .unwrap()
            .injection_method = "future_adapter".into();
        assert!(CredentialStore::from_config_with_backend(&config, &backend).is_err());
    }

    #[test]
    fn append_query_param_url_encodes_name_and_value() {
        let url = append_query_param("https://example.com/api", "api key", "a=b&c d#fragment");

        assert_eq!(
            url.as_str(),
            "https://example.com/api?api%20key=a%3Db%26c%20d%23fragment"
        );
    }

    #[test]
    fn append_query_param_preserves_existing_query_string() {
        let url = append_query_param("https://example.com/api?x=1", "token", "abc");
        assert_eq!(url.as_str(), "https://example.com/api?x=1&token=abc");
    }

    #[test]
    fn proxy_error_response_includes_all_fields() {
        let json_str = super::proxy_error_response("req-1", "test error", 502, false);
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["type"], "proxy_error");
        assert_eq!(parsed["request_id"], "req-1");
        assert_eq!(parsed["error"], "test error");
        assert_eq!(parsed["status"], 502);
        assert_eq!(parsed["retryable"], false);
    }

    #[test]
    fn proxy_error_response_with_reason_includes_reason() {
        let json_str = super::proxy_error_response_with_reason(
            "req-2",
            "missing cred",
            502,
            true,
            Some("credential_missing"),
        );
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["reason"], "credential_missing");
        assert_eq!(parsed["retryable"], true);
    }

    #[test]
    fn proxy_error_response_with_reason_none_omits_reason() {
        let json_str = super::proxy_error_response_with_reason("req-3", "err", 500, false, None);
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert!(parsed.get("reason").is_none());
    }

    #[test]
    fn streaming_content_types_are_correct() {
        assert!(super::STREAMING_CONTENT_TYPES.contains(&"text/event-stream"));
        assert!(super::STREAMING_CONTENT_TYPES.contains(&"video/"));
        assert!(super::STREAMING_CONTENT_TYPES.contains(&"audio/"));
        assert!(super::STREAMING_CONTENT_TYPES.contains(&"application/octet-stream"));
    }

    #[test]
    fn max_chunk_size_is_64kb() {
        assert_eq!(super::MAX_CHUNK_SIZE, 64 * 1024);
    }

    #[test]
    fn stream_size_threshold_is_256kb() {
        assert_eq!(super::STREAM_SIZE_THRESHOLD, 256 * 1024);
    }

    #[test]
    fn append_query_param_handles_empty_url() {
        let url = append_query_param("", "k", "v");
        assert_eq!(url.as_str(), "?k=v");
    }

    #[tokio::test]
    async fn node_proxy_executor_forwards_colons_and_percent_encoded_utf8_without_double_encoding()
    {
        use super::super::{config::NodeConfig, secret_backend::SecretBackend};
        use super::*;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (req_tx, mut req_rx) = mpsc::channel::<String>(16);
        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let req_tx = req_tx.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let raw = String::from_utf8_lossy(&buf[..n]);
                    if let Some(first_line) = raw.lines().next() {
                        let _ = req_tx.send(first_line.to_string()).await;
                    }
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                        .await;
                });
            }
        });

        let base_url = format!("http://{addr}");
        let dir = tempfile::tempdir().unwrap();
        let backend = SecretBackend::new("file", "node", dir.path()).unwrap();
        let mut config = NodeConfig::new("ws://localhost".into(), "node".into(), "file".into());
        config
            .add_header_credential_via(
                "api-google-drive",
                "Authorization",
                "Bearer tok",
                Some(&base_url),
                &backend,
            )
            .unwrap();
        let credentials = CredentialStore::from_config_with_backend(&config, &backend).unwrap();
        let replay = tokio::sync::Mutex::new(ReplayGuard::new());
        let metrics = NodeMetrics::new();
        let (tx, mut rx) = mpsc::channel(16);
        let http_client = reqwest::Client::new();

        for (method, path, query, expected_line) in [
            (
                "GET",
                "/v4/spreadsheets/book/values/A1:E2",
                None,
                "GET /v4/spreadsheets/book/values/A1:E2 HTTP/1.1",
            ),
            (
                "GET",
                "/v4/spreadsheets/book/values/A1%3AE2",
                None,
                "GET /v4/spreadsheets/book/values/A1%3AE2 HTTP/1.1",
            ),
            (
                "GET",
                "/v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8%21A1%3AQ3",
                None,
                "GET /v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8%21A1%3AQ3 HTTP/1.1",
            ),
            (
                "GET",
                "/v4/spreadsheets/book/values/%27Sheet%27%21A1%3AE2",
                None,
                "GET /v4/spreadsheets/book/values/%27Sheet%27%21A1%3AE2 HTTP/1.1",
            ),
            (
                "POST",
                "/v4/spreadsheets/book/values/Sheet1%21A1:append",
                Some("valueInputOption=RAW"),
                "POST /v4/spreadsheets/book/values/Sheet1%21A1:append?valueInputOption=RAW HTTP/1.1",
            ),
        ] {
            let mut frame = serde_json::json!({
                "request_id": uuid::Uuid::new_v4().to_string(),
                "service_slug": "api-google-drive",
                "base_url": base_url,
                "method": method,
                "path": path,
                "headers": {},
            });
            if let Some(q) = query {
                frame["query"] = q.into();
            }
            execute_proxy_request(
                &signed_test_request(&frame),
                &credentials,
                Some(TEST_SIGNING_SECRET),
                &replay,
                &metrics,
                &tx,
                false,
                &http_client,
            )
            .await;
            let NodeWsMessage::Text(resp) = rx.recv().await.unwrap() else {
                panic!("expected text response");
            };
            let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap();
            assert_eq!(parsed["status"], 200, "{resp}");
            let received = req_rx.recv().await.unwrap();
            assert_eq!(received, expected_line, "path={path}");
        }
        server.abort();
    }
}
