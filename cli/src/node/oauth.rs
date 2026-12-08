//! Node-native OAuth flow: device code, authorization code, and token refresh.
//!
//! Fetches OAuth config from NyxID catalog or uses CLI-provided URLs.
//! Runs the flow, stores tokens locally, never sends them to NyxID.

use std::collections::HashMap;
use std::net::TcpListener;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

use super::config::{OAuthRequestEncoding, OAuthRequestOptions};
use super::error::{Error, Result};

mod endpoint;
use endpoint::ProviderEndpoint;

/// OAuth config fetched from NyxID catalog or provided via CLI.
#[allow(dead_code)]
pub struct OAuthConfig {
    pub authorization_url: Option<String>,
    pub token_url: String,
    pub device_code_url: Option<String>,
    pub device_verification_url: Option<String>,
    pub device_token_url: Option<String>,
    pub default_scopes: Vec<String>,
    pub supports_pkce: bool,
    pub device_code_format: String, // "rfc8628" | "openai"
    pub token_endpoint_auth_method: String,
    pub extra_auth_params: Option<HashMap<String, String>>,
    pub oauth_client_id: Option<String>,
    pub client_id_param_name: Option<String>,
    pub request_options: OAuthRequestOptions,
}

/// Resource identifiers are protocol metadata, never fetched as endpoints.
pub(crate) fn validate_oauth_resource(resource: &str) -> Result<()> {
    let url = ProviderEndpoint::parse_address(resource)?;
    if resource.is_empty() || resource.len() > 2048 || resource.trim() != resource {
        return Err(Error::Config("Invalid oauth_resource".into()));
    }
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let metadata_v4 = |ip: std::net::Ipv4Addr| {
        matches!(
            ip.octets(),
            [169, 254, 169, 254] | [169, 254, 170, 2] | [100, 100, 100, 200] | [168, 63, 129, 16]
        )
    };
    let encoded_metadata_ip = match url.host() {
        Some(url::Host::Ipv4(ip)) => metadata_v4(ip),
        Some(url::Host::Ipv6(ip)) => {
            let bytes = ip.octets();
            let embedded = match ip.segments() {
                [0x64, 0xff9b, 0, 0, 0, 0, ..] => Some(std::net::Ipv4Addr::new(
                    bytes[12], bytes[13], bytes[14], bytes[15],
                )),
                [0x64, 0xff9b, 1, ..] if bytes[8] == 0 && bytes[11..] == [0; 5] => Some(
                    std::net::Ipv4Addr::new(bytes[6], bytes[7], bytes[9], bytes[10]),
                ),
                _ => ip.to_ipv4(),
            };
            embedded.is_some_and(metadata_v4)
        }
        _ => false,
    };
    if matches!(
        host.as_str(),
        "metadata"
            | "metadata.google.internal"
            | "metadata.goog"
            | "instance-data"
            | "instance-data.ec2.internal"
            | "169.254.169.254"
            | "100.100.100.200"
            | "168.63.129.16"
            | "[fd00:ec2::254]"
    ) || encoded_metadata_ip
    {
        return Err(Error::Config(
            "oauth_resource must not identify a cloud metadata endpoint".into(),
        ));
    }
    Ok(())
}

impl OAuthRequestOptions {
    fn validate(&self) -> Result<()> {
        if let Some(resource) = &self.oauth_resource {
            validate_oauth_resource(resource)?;
        }
        for (name, value) in &self.oauth_request_headers {
            if !matches!(
                name.to_ascii_lowercase().as_str(),
                "notion-version" | "anthropic-version"
            ) || value.len() != 10
                || !chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
                    .is_ok_and(|date| date.format("%Y-%m-%d").to_string() == *value)
            {
                return Err(Error::Config(
                    "OAuth headers must be allowlisted version dates".into(),
                ));
            }
        }
        Ok(())
    }

    fn encode(
        &self,
        mut request: reqwest::RequestBuilder,
        params: &[(String, String)],
    ) -> Result<reqwest::RequestBuilder> {
        self.validate()?;
        request = request.header(reqwest::header::ACCEPT, "application/json");
        for (name, value) in &self.oauth_request_headers {
            request = request.header(name, value);
        }
        Ok(match self.token_request_encoding.unwrap_or_default() {
            OAuthRequestEncoding::Form => request.form(params),
            OAuthRequestEncoding::Json => request.json(
                &params
                    .iter()
                    .map(|(key, value)| (key, value))
                    .collect::<std::collections::BTreeMap<_, _>>(),
            ),
        })
    }
    fn encode_token_request(
        &self,
        request: reqwest::RequestBuilder,
        params: &[(String, String)],
    ) -> Result<reqwest::RequestBuilder> {
        let mut params = zeroize::Zeroizing::new(params.to_vec());
        if let Some(resource) = &self.oauth_resource {
            params.retain(|(name, _)| name != "resource");
            params.push(("resource".into(), resource.clone()));
        }
        self.encode(request, params.as_slice())
    }
}

/// Token response from OAuth token endpoint.
#[derive(Deserialize)]
#[allow(dead_code)]
pub struct TokenResponse {
    pub access_token: String,
    pub token_type: Option<String>,
    pub expires_in: Option<u64>,
    pub refresh_token: Option<String>,
    pub scope: Option<String>,
}

/// Device code response (RFC 8628).
#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: Option<String>,
    verification_url: Option<String>,
    expires_in: u64,
    #[serde(deserialize_with = "deserialize_interval")]
    interval: u64,
}

impl DeviceCodeResponse {
    fn verification_uri(&self) -> &str {
        self.verification_uri
            .as_deref()
            .or(self.verification_url.as_deref())
            .unwrap_or("(no verification URL provided)")
    }
}

fn deserialize_interval<'de, D>(deserializer: D) -> std::result::Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrNumber {
        Number(u64),
        Str(String),
    }

    match StringOrNumber::deserialize(deserializer)? {
        StringOrNumber::Number(n) => Ok(n),
        StringOrNumber::Str(s) => s
            .parse()
            .map_err(|_| serde::de::Error::custom("interval must be a number")),
    }
}

impl OAuthConfig {
    fn client_id_param_name(&self) -> &str {
        self.client_id_param_name.as_deref().unwrap_or("client_id")
    }
}

pub fn oauth_config_from_catalog_value(body: &serde_json::Value) -> Result<OAuthConfig> {
    let request_options: OAuthRequestOptions = serde_json::from_value(body.clone())
        .map_err(|_| Error::Config("Invalid catalog OAuth request options".into()))?;
    request_options.validate()?;
    let token_url = body["token_url"]
        .as_str()
        .ok_or_else(|| Error::Config("Catalog entry has no token_url".to_string()))?
        .to_string();
    ProviderEndpoint::parse_address(&token_url)?;
    for field in ["device_code_url", "device_token_url", "revocation_url"] {
        if let Some(address) = body[field].as_str() {
            ProviderEndpoint::parse_address(address)?;
        }
    }
    if let Some(address) = body["revocation"]["url"].as_str() {
        ProviderEndpoint::parse_address(address)?;
    }

    Ok(OAuthConfig {
        authorization_url: body["authorization_url"].as_str().map(String::from),
        token_url,
        device_code_url: body["device_code_url"].as_str().map(String::from),
        device_verification_url: body["device_verification_url"].as_str().map(String::from),
        device_token_url: body["device_token_url"].as_str().map(String::from),
        default_scopes: body["default_scopes"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        supports_pkce: body["supports_pkce"].as_bool().unwrap_or(false),
        device_code_format: body["device_code_format"]
            .as_str()
            .unwrap_or("rfc8628")
            .to_string(),
        token_endpoint_auth_method: body["token_endpoint_auth_method"]
            .as_str()
            .unwrap_or("client_secret_post")
            .to_string(),
        extra_auth_params: body["extra_auth_params"].as_object().map(|map| {
            map.iter()
                .filter_map(|(key, value)| {
                    value.as_str().map(|text| (key.clone(), text.to_string()))
                })
                .collect()
        }),
        oauth_client_id: body["oauth_client_id"].as_str().map(String::from),
        client_id_param_name: body["client_id_param_name"].as_str().map(String::from),
        request_options,
    })
}

/// Fetch OAuth config from NyxID catalog API.
pub async fn fetch_catalog_oauth_config(
    api_base_url: &str,
    access_token: Option<&str>,
    service_slug: &str,
) -> Result<OAuthConfig> {
    let client = crate::tls::client_builder()?.build()?;
    let url = format!("{api_base_url}/api/v1/catalog/{service_slug}");

    let mut req = client.get(&url);
    if let Some(token) = access_token {
        req = req.bearer_auth(token);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| Error::Config(format!("Failed to fetch catalog: {e}")))?;

    if !resp.status().is_success() {
        return Err(Error::Config(format!(
            "Catalog returned {}: {}",
            resp.status(),
            resp.text().await.unwrap_or_default()
        )));
    }

    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| Error::Config(format!("Failed to parse catalog response: {e}")))?;

    oauth_config_from_catalog_value(&body)
}

/// Run RFC 8628 device code flow.
pub async fn run_device_code_flow(
    config: &OAuthConfig,
    client_id: &str,
    client_secret: Option<&str>,
    scopes: &str,
) -> Result<TokenResponse> {
    let device_code_url = config
        .device_code_url
        .as_deref()
        .ok_or_else(|| Error::Config("No device_code_url available".to_string()))?;
    let device_endpoint = ProviderEndpoint::new(device_code_url)?;
    let poll_endpoint = ProviderEndpoint::new(
        config
            .device_token_url
            .as_deref()
            .unwrap_or(&config.token_url),
    )?;
    let client_id_param_name = config.client_id_param_name().to_string();

    // Step 1: Request device code
    let mut request_form = vec![(client_id_param_name.clone(), client_id.to_string())];
    if config.request_options.supports_oauth_scopes && !scopes.is_empty() {
        request_form.push(("scope".to_string(), scopes.to_string()));
    }
    if let Some(secret) = client_secret {
        request_form.push(("client_secret".to_string(), secret.to_string()));
    }

    let resp = config
        .request_options
        .encode(device_endpoint.post(), &request_form)?
        .send()
        .await
        .map_err(|e| Error::Config(format!("Device code request failed: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(Error::Config(format!(
            "Device code request failed {status}: {text}"
        )));
    }

    let device_resp: DeviceCodeResponse = resp
        .json()
        .await
        .map_err(|e| Error::Config(format!("Failed to parse device code response: {e}")))?;

    // Step 2: Display code to user
    println!();
    println!("  Your code: {}", device_resp.user_code);
    println!("  Visit: {}", device_resp.verification_uri());
    println!();
    println!("  Waiting for authorization...");

    // Step 3: Poll for token
    let mut interval = std::time::Duration::from_secs(device_resp.interval.max(1));
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs(device_resp.expires_in);

    loop {
        tokio::time::sleep(interval).await;

        if std::time::Instant::now() > deadline {
            return Err(Error::Config("Device code expired".to_string()));
        }

        let mut form = vec![
            (
                "grant_type".to_string(),
                "urn:ietf:params:oauth:grant-type:device_code".to_string(),
            ),
            ("device_code".to_string(), device_resp.device_code.clone()),
            (client_id_param_name.clone(), client_id.to_string()),
        ];
        if let Some(secret) = client_secret {
            form.push(("client_secret".to_string(), secret.to_string()));
        }

        let resp = config
            .request_options
            .encode(poll_endpoint.post(), &form)?
            .send()
            .await;

        match resp {
            Ok(r) if r.status().is_success() => {
                let token: TokenResponse = r
                    .json()
                    .await
                    .map_err(|e| Error::Config(format!("Failed to parse token: {e}")))?;
                println!("  Authorization successful.");
                return Ok(token);
            }
            Ok(r) if r.status().as_u16() == 428 || r.status().as_u16() == 400 => {
                // authorization_pending or slow_down
                let body: serde_json::Value = r.json().await.unwrap_or_default();
                let error = body["error"].as_str().unwrap_or("authorization_pending");
                match error {
                    "slow_down" => {
                        interval += std::time::Duration::from_secs(5);
                    }
                    "authorization_pending" => {}
                    "expired_token" => {
                        return Err(Error::Config("Device code expired".to_string()));
                    }
                    "access_denied" => {
                        return Err(Error::Config("Authorization denied".to_string()));
                    }
                    other => {
                        return Err(Error::Config(format!("OAuth error: {other}")));
                    }
                }
            }
            Ok(r) => {
                let status = r.status();
                let text = r.text().await.unwrap_or_default();
                return Err(Error::Config(format!("Token poll error {status}: {text}")));
            }
            Err(e) => {
                tracing::warn!(error = %e, "Token poll request failed, retrying");
            }
        }
    }
}

pub async fn run_authorization_code_flow(
    config: &OAuthConfig,
    client_id: &str,
    client_secret: Option<&str>,
    scopes: &str,
) -> Result<TokenResponse> {
    ProviderEndpoint::parse_address(&config.token_url)?;
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| Error::Config(format!("Failed to bind local callback server: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| Error::Config(format!("Failed to get callback address: {e}")))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let state = generate_state();
    let code_verifier = config.supports_pkce.then(generate_pkce_verifier);
    let code_challenge = code_verifier
        .as_deref()
        .map(pkce_code_challenge)
        .transpose()?;

    let authorization_url = build_authorization_url(
        config,
        client_id,
        &redirect_uri,
        &state,
        scopes,
        code_challenge.as_deref(),
    )?;

    println!("Opening browser for OAuth authorization...");
    println!();
    println!("If the browser does not open, visit:");
    println!("  {authorization_url}");
    println!();

    let _ = crate::browser::open_browser(&authorization_url);

    let code = wait_for_authorization_code(listener, &state).await?;
    exchange_authorization_code(
        config,
        client_id,
        client_secret,
        &code,
        &redirect_uri,
        code_verifier.as_deref(),
    )
    .await
}

fn build_authorization_url(
    config: &OAuthConfig,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    scopes: &str,
    code_challenge: Option<&str>,
) -> Result<String> {
    let authorization_url = config
        .authorization_url
        .as_deref()
        .ok_or_else(|| Error::Config("No authorization_url available".to_string()))?;
    let mut url = Url::parse(authorization_url)
        .map_err(|e| Error::Config(format!("Invalid authorization URL: {e}")))?;
    config.request_options.validate()?;
    if config.request_options.oauth_resource.is_some()
        && (url.fragment().is_some()
            || url.query_pairs().any(|(key, _)| key == "resource")
            || config
                .extra_auth_params
                .as_ref()
                .is_some_and(|params| params.contains_key("resource"))
            || config.client_id_param_name() == "resource")
    {
        return Err(Error::Config(
            "oauth_resource conflicts with authorization parameters".into(),
        ));
    }
    if !config.request_options.supports_oauth_scopes {
        let pairs: Vec<_> = url
            .query_pairs()
            .filter(|(name, _)| name != "scope")
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        url.query_pairs_mut().clear().extend_pairs(pairs);
    }
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair(config.client_id_param_name(), client_id);
        pairs.append_pair("redirect_uri", redirect_uri);
        pairs.append_pair("response_type", "code");
        pairs.append_pair("state", state);
        if let Some(resource) = &config.request_options.oauth_resource {
            pairs.append_pair("resource", resource);
        }
        if config.request_options.supports_oauth_scopes && !scopes.is_empty() {
            pairs.append_pair("scope", scopes);
        }
        if let Some(challenge) = code_challenge {
            pairs.append_pair("code_challenge", challenge);
            pairs.append_pair("code_challenge_method", "S256");
        }
        if let Some(ref params) = config.extra_auth_params {
            for (key, value) in params {
                if !is_reserved_oauth_param(key) {
                    pairs.append_pair(key, value);
                }
            }
        }
    }

    Ok(url.into())
}

/// Refresh an OAuth token using refresh_token grant.
pub async fn refresh_token(
    token_url: &str,
    client_id: &str,
    client_secret: Option<&str>,
    refresh_tok: &str,
    auth_method: &str,
    client_id_param_name: Option<&str>,
    request_options: &OAuthRequestOptions,
) -> Result<TokenResponse> {
    let endpoint = ProviderEndpoint::new(token_url)?;
    let client_id_param_name = client_id_param_name.unwrap_or("client_id");

    let mut req = endpoint.post();

    match auth_method {
        "client_secret_basic" => {
            req = req.basic_auth(client_id, client_secret);
            req = request_options.encode_token_request(
                req,
                &[
                    ("grant_type".into(), "refresh_token".into()),
                    ("refresh_token".into(), refresh_tok.into()),
                ],
            )?;
        }
        _ => {
            // client_secret_post (default)
            let mut form = vec![
                ("grant_type".to_string(), "refresh_token".to_string()),
                ("refresh_token".to_string(), refresh_tok.to_string()),
                (client_id_param_name.to_string(), client_id.to_string()),
            ];
            if let Some(secret) = client_secret {
                form.push(("client_secret".to_string(), secret.to_string()));
            }
            req = request_options.encode_token_request(req, &form)?;
        }
    }

    let resp = req
        .send()
        .await
        .map_err(|e| Error::Config(format!("Token refresh failed: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(Error::Config(format!(
            "Token refresh error {status}: {text}"
        )));
    }

    resp.json()
        .await
        .map_err(|e| Error::Config(format!("Failed to parse refresh response: {e}")))
}

fn is_reserved_oauth_param(key: &str) -> bool {
    matches!(
        key,
        "client_id"
            | "client_secret"
            | "redirect_uri"
            | "response_type"
            | "state"
            | "code"
            | "code_challenge"
            | "code_challenge_method"
            | "scope"
    )
}

fn generate_state() -> String {
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn generate_pkce_verifier() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn pkce_code_challenge(verifier: &str) -> Result<String> {
    let digest = Sha256::digest(verifier.as_bytes());
    Ok(URL_SAFE_NO_PAD.encode(digest))
}

enum CallbackResult {
    Success(String),
    Error(String),
    Ignore,
}

async fn wait_for_authorization_code(
    listener: TcpListener,
    expected_state: &str,
) -> Result<String> {
    listener
        .set_nonblocking(true)
        .map_err(|e| Error::Config(format!("Failed to set callback listener non-blocking: {e}")))?;
    let listener = tokio::net::TcpListener::from_std(listener)
        .map_err(|e| Error::Config(format!("Failed to create async callback listener: {e}")))?;

    let timeout = tokio::time::sleep(std::time::Duration::from_secs(180));
    tokio::pin!(timeout);

    loop {
        tokio::select! {
            accept = listener.accept() => {
                let (mut stream, _) = accept
                    .map_err(|e| Error::Config(format!("Failed to accept callback connection: {e}")))?;
                let mut buf = vec![0u8; 8192];
                let n = stream
                    .read(&mut buf)
                    .await
                    .map_err(|e| Error::Config(format!("Failed to read callback request: {e}")))?;
                let request = String::from_utf8_lossy(&buf[..n]);

                match parse_callback_request(&request, expected_state) {
                    CallbackResult::Success(code) => {
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n{}",
                            callback_success_html()
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                        return Ok(code);
                    }
                    CallbackResult::Error(message) => {
                        let response = format!(
                            "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n{}",
                            callback_error_html()
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                        return Err(Error::Config(message));
                    }
                    CallbackResult::Ignore => {
                        let response = "HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(response.as_bytes()).await;
                    }
                }
            }
            () = &mut timeout => {
                return Err(Error::Config("OAuth authorization timed out after 180s".to_string()));
            }
        }
    }
}

fn parse_callback_request(request: &str, expected_state: &str) -> CallbackResult {
    let Some(first_line) = request.lines().next() else {
        return CallbackResult::Ignore;
    };
    let Some(path) = first_line.split_whitespace().nth(1) else {
        return CallbackResult::Ignore;
    };
    if !path.starts_with("/callback") {
        return CallbackResult::Ignore;
    }

    let Some(query) = path.split('?').nth(1) else {
        return CallbackResult::Error(
            "OAuth callback did not include query parameters".to_string(),
        );
    };
    let params: HashMap<&str, &str> = query
        .split('&')
        .filter_map(|pair| {
            let mut parts = pair.splitn(2, '=');
            Some((parts.next()?, parts.next()?))
        })
        .collect();

    let state = params
        .get("state")
        .and_then(|value| urlencoding::decode(value).ok())
        .map(|value| value.into_owned());
    if state.as_deref() != Some(expected_state) {
        return CallbackResult::Error("OAuth callback state mismatch".to_string());
    }

    if let Some(error) = params
        .get("error")
        .and_then(|value| urlencoding::decode(value).ok())
        .map(|value| value.into_owned())
    {
        let description = params
            .get("error_description")
            .and_then(|value| urlencoding::decode(value).ok())
            .map(|value| value.into_owned())
            .unwrap_or(error.clone());
        return CallbackResult::Error(format!("OAuth authorization failed: {description}"));
    }

    let Some(code) = params
        .get("code")
        .and_then(|value| urlencoding::decode(value).ok())
        .map(|value| value.into_owned())
        .filter(|value| !value.is_empty())
    else {
        return CallbackResult::Error(
            "OAuth callback did not include an authorization code".to_string(),
        );
    };

    CallbackResult::Success(code)
}

async fn exchange_authorization_code(
    config: &OAuthConfig,
    client_id: &str,
    client_secret: Option<&str>,
    code: &str,
    redirect_uri: &str,
    code_verifier: Option<&str>,
) -> Result<TokenResponse> {
    let endpoint = ProviderEndpoint::new(&config.token_url)?;
    let mut req = endpoint.post();
    let client_id_param_name = config.client_id_param_name().to_string();

    match config.token_endpoint_auth_method.as_str() {
        "client_secret_basic" => {
            req = req.basic_auth(client_id, client_secret);
            let mut form = vec![
                ("grant_type".to_string(), "authorization_code".to_string()),
                ("code".to_string(), code.to_string()),
                ("redirect_uri".to_string(), redirect_uri.to_string()),
            ];
            if client_secret.is_none() {
                form.push((client_id_param_name, client_id.to_string()));
            }
            if let Some(verifier) = code_verifier {
                form.push(("code_verifier".to_string(), verifier.to_string()));
            }
            req = config.request_options.encode_token_request(req, &form)?;
        }
        _ => {
            let mut form = vec![
                ("grant_type".to_string(), "authorization_code".to_string()),
                ("code".to_string(), code.to_string()),
                ("redirect_uri".to_string(), redirect_uri.to_string()),
                (client_id_param_name, client_id.to_string()),
            ];
            if let Some(secret) = client_secret {
                form.push(("client_secret".to_string(), secret.to_string()));
            }
            if let Some(verifier) = code_verifier {
                form.push(("code_verifier".to_string(), verifier.to_string()));
            }
            req = config.request_options.encode_token_request(req, &form)?;
        }
    }

    let resp = req
        .send()
        .await
        .map_err(|e| Error::Config(format!("Token exchange failed: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(Error::Config(format!(
            "Token exchange error {status}: {text}"
        )));
    }

    resp.json()
        .await
        .map_err(|e| Error::Config(format!("Failed to parse token response: {e}")))
}

fn callback_success_html() -> &'static str {
    r#"<!doctype html>
<html>
<head><title>NyxID Node OAuth</title></head>
<body style="display:flex;align-items:center;justify-content:center;min-height:100vh;font-family:system-ui;background:#0f172a;color:#e2e8f0">
<div style="text-align:center">
<h2>Authorization complete</h2>
<p style="color:#94a3b8">You can close this tab and return to your terminal.</p>
</div>
</body>
</html>"#
}

fn callback_error_html() -> &'static str {
    r#"<!doctype html>
<html>
<head><title>NyxID Node OAuth</title></head>
<body style="display:flex;align-items:center;justify-content:center;min-height:100vh;font-family:system-ui;background:#0f172a;color:#e2e8f0">
<div style="text-align:center">
<h2>Authorization failed</h2>
<p style="color:#94a3b8">Return to your terminal for the error details.</p>
</div>
</body>
</html>"#
}

#[cfg(test)]
mod tests {
    use super::{
        CallbackResult, DeviceCodeResponse, OAuthConfig, exchange_authorization_code,
        fetch_catalog_oauth_config, is_reserved_oauth_param, oauth_config_from_catalog_value,
        parse_callback_request, pkce_code_challenge, refresh_token,
    };
    use wiremock::matchers::{body_string, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn oauth_resource_rejects_metadata_ip_encodings() {
        for resource in [
            "https://169.254.170.2",
            "https://[::ffff:169.254.169.254]",
            "https://[64:ff9b::a9fe:a9fe]",
            "https://[fd00:ec2::254]",
        ] {
            assert!(
                super::validate_oauth_resource(resource).is_err(),
                "{resource}"
            );
        }
    }

    #[tokio::test]
    async fn oauth_resource_is_not_sent_by_device_code_flow() {
        let server = MockServer::start().await;
        Mock::given(method("POST")).and(path("/device"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"device_code":"fixture","user_code":"fixture","verification_uri":"https://example.com/verify","expires_in":60,"interval":1}))).expect(1).mount(&server).await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"access_token":"fixture","token_type":"Bearer"}),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;
        let config = oauth_config_from_catalog_value(&serde_json::json!({"device_code_url":format!("{}/device",server.uri()),"token_url":format!("{}/token",server.uri()),"oauth_resource":"https://example.com/mcp"})).unwrap();
        super::run_device_code_flow(&config, "client", None, "openid")
            .await
            .unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        for request in requests {
            let fields: std::collections::HashMap<String, String> =
                url::form_urlencoded::parse(&request.body)
                    .into_owned()
                    .collect();
            assert!(!fields.contains_key("resource"));
        }
    }

    #[tokio::test]
    async fn oauth_resource_survives_node_storage_and_all_token_auth_methods() {
        let server = MockServer::start().await;
        for auth in ["none", "client_secret_post", "client_secret_basic"] {
            let config = oauth_config_from_catalog_value(&serde_json::json!({
                "authorization_url": format!("{}/authorize?prompt=consent", server.uri()),
                "token_url": format!("{}/token", server.uri()),
                "token_endpoint_auth_method": auth,
                "supports_pkce": true,
                "oauth_resource": "https://aspire-mcp.aspireapp.com/mcp"
            }))
            .unwrap();
            let persisted = toml::to_string(&config.request_options).unwrap();
            let restored: super::OAuthRequestOptions = toml::from_str(&persisted).unwrap();
            assert!(restored == config.request_options);
            let url = super::build_authorization_url(
                &config,
                "client",
                "http://127.0.0.1/callback",
                "state-fixture",
                "openid",
                Some("challenge"),
            )
            .unwrap();
            let parsed = url::Url::parse(&url).unwrap();
            let pairs: Vec<_> = parsed
                .query_pairs()
                .filter(|(key, _)| key == "resource")
                .collect();
            assert_eq!(pairs.len(), 1);
            assert_eq!(pairs[0].1, "https://aspire-mcp.aspireapp.com/mcp");
            Mock::given(method("POST"))
                .and(path("/token"))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"access_token":"fixture","token_type":"Bearer"}),
                ))
                .mount(&server)
                .await;
            let secret = (auth != "none").then_some("fixture-secret");
            exchange_authorization_code(
                &config,
                "client",
                secret,
                "fixture-code",
                "http://127.0.0.1/callback",
                Some("verifier"),
            )
            .await
            .unwrap();
            refresh_token(
                &config.token_url,
                "client",
                secret,
                "fixture-refresh",
                auth,
                None,
                &restored,
            )
            .await
            .unwrap();
            let requests = server.received_requests().await.unwrap();
            for request in requests.iter().rev().take(2) {
                let fields: std::collections::HashMap<String, String> =
                    url::form_urlencoded::parse(&request.body)
                        .into_owned()
                        .collect();
                assert_eq!(fields["resource"], "https://aspire-mcp.aspireapp.com/mcp");
                if auth == "none" {
                    assert!(!fields.contains_key("client_secret"));
                    assert!(!request.headers.contains_key("authorization"));
                }
            }
        }
    }

    #[test]
    fn parses_catalog_oauth_config_with_provider_specific_fields() {
        let body = serde_json::json!({
            "authorization_url": "https://example.com/oauth/authorize",
            "token_url": "https://example.com/oauth/token",
            "default_scopes": ["profile", "email"],
            "supports_pkce": true,
            "token_endpoint_auth_method": "client_secret_basic",
            "oauth_client_id": "shared-client-id",
            "client_id_param_name": "client_key",
            "extra_auth_params": {
                "access_type": "offline"
            }
        });

        let config = oauth_config_from_catalog_value(&body).expect("config");
        assert_eq!(
            config.authorization_url.as_deref(),
            Some("https://example.com/oauth/authorize")
        );
        assert_eq!(config.token_url, "https://example.com/oauth/token");
        assert_eq!(config.oauth_client_id.as_deref(), Some("shared-client-id"));
        assert_eq!(config.client_id_param_name.as_deref(), Some("client_key"));
        assert!(config.supports_pkce);
        assert_eq!(
            config
                .extra_auth_params
                .as_ref()
                .and_then(|params| params.get("access_type"))
                .map(String::as_str),
            Some("offline")
        );
    }

    #[test]
    fn parses_valid_authorization_callback() {
        let request =
            "GET /callback?code=auth_code_123&state=deadbeef HTTP/1.1\r\nHost: 127.0.0.1\r\n";
        match parse_callback_request(request, "deadbeef") {
            CallbackResult::Success(code) => assert_eq!(code, "auth_code_123"),
            other => panic!(
                "unexpected callback result: {:?}",
                callback_result_name(&other)
            ),
        }
    }

    #[test]
    fn rejects_callback_with_wrong_state() {
        let request =
            "GET /callback?code=auth_code_123&state=wrong HTTP/1.1\r\nHost: 127.0.0.1\r\n";
        match parse_callback_request(request, "deadbeef") {
            CallbackResult::Error(message) => {
                assert!(message.contains("state mismatch"));
            }
            other => panic!(
                "unexpected callback result: {:?}",
                callback_result_name(&other)
            ),
        }
    }

    fn callback_result_name(result: &CallbackResult) -> &'static str {
        match result {
            CallbackResult::Success(_) => "success",
            CallbackResult::Error(_) => "error",
            CallbackResult::Ignore => "ignore",
        }
    }

    #[test]
    fn ignores_non_callback_path() {
        let request = "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n";
        assert!(matches!(
            parse_callback_request(request, "x"),
            CallbackResult::Ignore
        ));
    }

    #[test]
    fn callback_missing_query_is_error() {
        let request = "GET /callback HTTP/1.1\r\nHost: 127.0.0.1\r\n";
        assert!(matches!(
            parse_callback_request(request, "x"),
            CallbackResult::Error(_)
        ));
    }

    #[test]
    fn callback_with_error_param_returns_error() {
        let request =
            "GET /callback?error=access_denied&error_description=denied&state=s1 HTTP/1.1\r\n";
        match parse_callback_request(request, "s1") {
            CallbackResult::Error(msg) => assert!(msg.contains("denied")),
            other => panic!("expected error, got {}", callback_result_name(&other)),
        }
    }

    #[test]
    fn callback_missing_code_is_error() {
        let request = "GET /callback?state=s1 HTTP/1.1\r\n";
        match parse_callback_request(request, "s1") {
            CallbackResult::Error(msg) => assert!(msg.contains("authorization code")),
            other => panic!("expected error, got {}", callback_result_name(&other)),
        }
    }

    #[test]
    fn ignores_empty_request() {
        assert!(matches!(
            parse_callback_request("", "x"),
            CallbackResult::Ignore
        ));
    }

    #[test]
    fn catalog_config_missing_token_url_errors() {
        let body = serde_json::json!({ "authorization_url": "https://example.com" });
        assert!(oauth_config_from_catalog_value(&body).is_err());
    }

    #[test]
    fn catalog_config_defaults() {
        let body = serde_json::json!({ "token_url": "https://example.com/token" });
        let config = oauth_config_from_catalog_value(&body).expect("config");
        assert!(!config.supports_pkce);
        assert_eq!(config.device_code_format, "rfc8628");
        assert_eq!(config.token_endpoint_auth_method, "client_secret_post");
        assert!(config.default_scopes.is_empty());
        assert!(config.authorization_url.is_none());
        assert!(config.oauth_client_id.is_none());
        assert!(config.request_options.token_request_encoding.is_none());
        assert!(config.request_options.oauth_request_headers.is_empty());
        assert!(config.request_options.supports_oauth_scopes);
    }

    #[tokio::test]
    async fn notion_catalog_authorize_exchange_and_persisted_refresh_use_oauth_contract() {
        use super::build_authorization_url;
        use crate::node::config::CredentialConfig;
        use wiremock::matchers::body_json;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/catalog/api-notion"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "authorization_url": "https://api.notion.com/v1/oauth/authorize?scope=stale",
                "token_url": format!("{}/token", server.uri()),
                "token_endpoint_auth_method": "client_secret_basic",
                "token_request_encoding": "json",
                "oauth_request_headers": { "Notion-Version": "2022-06-28" },
                "supports_oauth_scopes": false,
                "default_scopes": ["stale-default"],
                "extra_auth_params": { "owner": "user", "scope": "stale-extra" }
            })))
            .expect(1)
            .mount(&server)
            .await;
        let config = fetch_catalog_oauth_config(&server.uri(), None, "api-notion")
            .await
            .unwrap();
        let authorize = build_authorization_url(
            &config,
            "client-1",
            "http://localhost/callback",
            "state-1",
            "caller-scope",
            None,
        )
        .unwrap();
        let authorize = url::Url::parse(&authorize).unwrap();
        let params: std::collections::HashMap<_, _> =
            authorize.query_pairs().into_owned().collect();
        assert!(!params.contains_key("scope"));
        assert!(!params.contains_key("code_challenge"));
        assert_eq!(params["owner"], "user");
        assert_eq!(params["state"], "state-1");
        Mock::given(method("POST")).and(path("/token"))
            .and(header("authorization", "Basic Y2xpZW50LTE6c2VjcmV0LTE="))
            .and(header("content-type", "application/json"))
            .and(header("accept", "application/json"))
            .and(header("notion-version", "2022-06-28"))
            .and(body_json(serde_json::json!({
                "grant_type": "authorization_code", "code": "code-1", "redirect_uri": "http://localhost/callback"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "access_token": "access-1", "refresh_token": "ref-1" })))
            .expect(1).mount(&server).await;
        let token = exchange_authorization_code(
            &config,
            "client-1",
            Some("secret-1"),
            "code-1",
            "http://localhost/callback",
            None,
        )
        .await
        .unwrap();
        assert!(token.expires_in.is_none());
        let mut credential = CredentialConfig::new_header("Authorization".into(), None, None);
        credential.oauth_request_options = config.request_options;
        let stored = toml::to_string(&credential).unwrap();
        let restored: CredentialConfig = toml::from_str(&stored).unwrap();
        assert!(!restored.oauth_request_options.supports_oauth_scopes);
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(header("authorization", "Basic Y2xpZW50LTE6c2VjcmV0LTE="))
            .and(header("content-type", "application/json"))
            .and(header("notion-version", "2022-06-28"))
            .and(body_json(
                serde_json::json!({ "grant_type": "refresh_token", "refresh_token": "ref-1" }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "access_token": "access-2", "refresh_token": "ref-2" }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let refreshed = refresh_token(
            &config.token_url,
            "client-1",
            Some("secret-1"),
            token.refresh_token.as_deref().unwrap(),
            &config.token_endpoint_auth_method,
            None,
            &restored.oauth_request_options,
        )
        .await
        .unwrap();
        assert_eq!(refreshed.access_token, "access-2");
        assert_eq!(refreshed.refresh_token.as_deref(), Some("ref-2"));
        server.verify().await;
    }

    #[test]
    fn catalog_oauth_options_reject_invalid_encoding_and_secret_headers() {
        for options in [
            serde_json::json!({ "token_request_encoding": "xml" }),
            serde_json::json!({ "oauth_request_headers": { "X-API-Key": "secret-sentinel" } }),
            serde_json::json!({ "oauth_request_headers": { "Notion-Version": "secret-sentinel" } }),
        ] {
            let mut body = options;
            body["token_url"] = "https://example.com/token".into();
            assert!(oauth_config_from_catalog_value(&body).is_err());
        }
    }

    #[test]
    fn catalog_rejects_insecure_credential_endpoints() {
        for field in [
            "token_url",
            "device_code_url",
            "device_token_url",
            "revocation_url",
        ] {
            let mut body = serde_json::json!({"token_url": "https://provider.example/token"});
            body[field] = "http://provider.example/credential-endpoint".into();
            assert!(oauth_config_from_catalog_value(&body).is_err(), "{field}");
        }
        let body = serde_json::json!({
            "token_url": "https://provider.example/token",
            "revocation": {"url": "http://provider.example/revoke"}
        });
        assert!(oauth_config_from_catalog_value(&body).is_err());
    }

    #[tokio::test]
    async fn exchange_and_refresh_reject_public_http_before_sending_credentials() {
        let mut config = oauth_config_from_catalog_value(&serde_json::json!({
            "token_url": "https://provider.example/token"
        }))
        .unwrap();
        // CLI-provided and previously persisted URLs must pass the same gate.
        config.token_url = "http://provider.example/token".into();
        for auth_method in ["client_secret_basic", "client_secret_post"] {
            config.token_endpoint_auth_method = auth_method.into();
            let error = exchange_authorization_code(
                &config,
                "test-client",
                Some("test-secret"),
                "test-code",
                "http://localhost/callback",
                None,
            )
            .await
            .unwrap_err();
            assert!(error.to_string().contains("must use HTTPS"));
            let error = refresh_token(
                &config.token_url,
                "test-client",
                Some("test-secret"),
                "test-refresh",
                auth_method,
                None,
                &config.request_options,
            )
            .await
            .unwrap_err();
            assert!(error.to_string().contains("must use HTTPS"));
        }
    }

    #[tokio::test]
    async fn device_flow_checks_both_endpoints_before_sending_credentials() {
        let server = MockServer::start().await;
        let mut config = oauth_config_from_catalog_value(&serde_json::json!({
            "token_url": format!("{}/token", server.uri()),
            "device_code_url": format!("{}/device", server.uri()),
        }))
        .unwrap();
        config.device_token_url = Some("http://provider.example/token".into());
        let error = super::run_device_code_flow(&config, "test-client", Some("test-secret"), "")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("must use HTTPS"));
        assert!(server.received_requests().await.unwrap().is_empty());

        config.device_token_url = None;
        config.device_code_url = Some("http://provider.example/device".into());
        let error = super::run_device_code_flow(&config, "test-client", Some("test-secret"), "")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("must use HTTPS"));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn device_flow_allows_loopback_polling() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/device"))
            .and(body_string(
                "client_id=test-client&client_secret=test-secret",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "device_code": "test-device", "user_code": "TEST", "expires_in": 30,
                "interval": 1, "verification_uri": "https://provider.example/device"
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/poll"))
            .and(body_string("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&device_code=test-device&client_id=test-client&client_secret=test-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "test-access"
            })))
            .expect(1).mount(&server).await;
        let config = oauth_config_from_catalog_value(&serde_json::json!({
            "token_url": format!("{}/token", server.uri()),
            "device_code_url": format!("{}/device", server.uri()),
            "device_token_url": format!("{}/poll", server.uri()),
        }))
        .unwrap();
        let response = super::run_device_code_flow(&config, "test-client", Some("test-secret"), "")
            .await
            .unwrap();
        assert_eq!(response.access_token, "test-access");
        server.verify().await;
    }

    #[test]
    fn client_id_param_name_defaults_to_client_id() {
        let body = serde_json::json!({ "token_url": "https://example.com/token" });
        let config = oauth_config_from_catalog_value(&body).expect("config");
        assert_eq!(config.client_id_param_name(), "client_id");
    }

    #[test]
    fn device_code_response_prefers_verification_uri_over_legacy_url() {
        let response: DeviceCodeResponse = serde_json::from_value(serde_json::json!({
            "device_code": "dev-1",
            "user_code": "ABCD-EFGH",
            "verification_uri": "https://provider.example/device",
            "verification_url": "https://legacy.example/device",
            "expires_in": 900,
            "interval": 7
        }))
        .expect("device response");

        assert_eq!(
            response.verification_uri(),
            "https://provider.example/device"
        );
        assert_eq!(response.interval, 7);
    }

    #[test]
    fn device_code_response_falls_back_to_verification_url_and_default_text() {
        let legacy: DeviceCodeResponse = serde_json::from_value(serde_json::json!({
            "device_code": "dev-1",
            "user_code": "ABCD-EFGH",
            "verification_url": "https://legacy.example/device",
            "expires_in": 900,
            "interval": "11"
        }))
        .expect("legacy device response");
        assert_eq!(legacy.verification_uri(), "https://legacy.example/device");
        assert_eq!(legacy.interval, 11);

        let missing: DeviceCodeResponse = serde_json::from_value(serde_json::json!({
            "device_code": "dev-1",
            "user_code": "ABCD-EFGH",
            "expires_in": 900,
            "interval": 5
        }))
        .expect("missing verification URL response");
        assert_eq!(missing.verification_uri(), "(no verification URL provided)");
    }

    #[test]
    fn device_code_response_rejects_non_numeric_interval_string() {
        let err = serde_json::from_value::<DeviceCodeResponse>(serde_json::json!({
            "device_code": "dev-1",
            "user_code": "ABCD-EFGH",
            "verification_uri": "https://provider.example/device",
            "expires_in": 900,
            "interval": "slow"
        }))
        .expect_err("invalid interval should fail");

        assert!(err.to_string().contains("interval must be a number"));
    }

    #[test]
    fn catalog_config_ignores_non_string_scopes_and_extra_params() {
        let body = serde_json::json!({
            "token_url": "https://example.com/token",
            "default_scopes": ["profile", 42, "email"],
            "extra_auth_params": {
                "prompt": "consent",
                "ignored": true
            }
        });
        let config = oauth_config_from_catalog_value(&body).expect("config");

        assert_eq!(config.default_scopes, vec!["profile", "email"]);
        assert_eq!(
            config
                .extra_auth_params
                .as_ref()
                .and_then(|params| params.get("prompt"))
                .map(String::as_str),
            Some("consent")
        );
        assert!(
            !config
                .extra_auth_params
                .as_ref()
                .expect("params")
                .contains_key("ignored")
        );
    }

    #[test]
    fn reserved_oauth_param_filter_covers_builtin_authorization_fields() {
        for key in [
            "client_id",
            "client_secret",
            "redirect_uri",
            "response_type",
            "state",
            "code",
            "code_challenge",
            "code_challenge_method",
            "scope",
        ] {
            assert!(is_reserved_oauth_param(key), "{key} should be reserved");
        }
        assert!(!is_reserved_oauth_param("access_type"));
        assert!(!is_reserved_oauth_param("prompt"));
    }

    #[test]
    fn pkce_challenge_matches_rfc7636_example() {
        let challenge =
            pkce_code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk").expect("challenge");
        assert_eq!(challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn callback_decodes_url_encoded_code_and_description() {
        let request =
            "GET /callback?code=auth%2Fcode%2B1&state=state%201 HTTP/1.1\r\nHost: 127.0.0.1\r\n";
        match parse_callback_request(request, "state 1") {
            CallbackResult::Success(code) => assert_eq!(code, "auth/code+1"),
            other => panic!("expected success, got {}", callback_result_name(&other)),
        }

        let denied = "GET /callback?error=access_denied&error_description=needs%20approval&state=s HTTP/1.1\r\n";
        match parse_callback_request(denied, "s") {
            CallbackResult::Error(message) => {
                assert!(message.contains("needs approval"), "{message}");
            }
            other => panic!("expected error, got {}", callback_result_name(&other)),
        }
    }

    #[tokio::test]
    async fn fetch_catalog_oauth_config_sends_bearer_and_parses_body() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/catalog/openai"))
            .and(header("authorization", "Bearer access-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "authorization_url": "https://provider.example/oauth/authorize",
                "token_url": "https://provider.example/oauth/token",
                "supports_pkce": true
            })))
            .expect(1)
            .mount(&server)
            .await;

        let config = fetch_catalog_oauth_config(&server.uri(), Some("access-1"), "openai")
            .await
            .expect("catalog config");

        assert_eq!(
            config.authorization_url.as_deref(),
            Some("https://provider.example/oauth/authorize")
        );
        assert_eq!(config.token_url, "https://provider.example/oauth/token");
        assert!(config.supports_pkce);
    }

    #[tokio::test]
    async fn fetch_catalog_oauth_config_surfaces_non_success_status() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/catalog/missing"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .expect(1)
            .mount(&server)
            .await;

        let err = match fetch_catalog_oauth_config(&server.uri(), None, "missing").await {
            Ok(_) => panic!("missing catalog should fail"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("Catalog returned 404"));
    }

    #[tokio::test]
    async fn refresh_token_uses_custom_client_id_param_for_post_auth() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string(
                "grant_type=refresh_token&refresh_token=ref-1&client_key=client-1&client_secret=secret-1",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "access-2",
                "refresh_token": "ref-2",
                "expires_in": 3600,
                "token_type": "Bearer",
                "scope": "read write"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let token = refresh_token(
            &format!("{}/token", server.uri()),
            "client-1",
            Some("secret-1"),
            "ref-1",
            "client_secret_post",
            Some("client_key"),
            &Default::default(),
        )
        .await
        .expect("refresh token");

        assert_eq!(token.access_token, "access-2");
        assert_eq!(token.refresh_token.as_deref(), Some("ref-2"));
        assert_eq!(token.expires_in, Some(3600));
        assert_eq!(token.token_type.as_deref(), Some("Bearer"));
        assert_eq!(token.scope.as_deref(), Some("read write"));
    }

    #[tokio::test]
    async fn refresh_token_uses_basic_auth_without_client_secret_in_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(header("authorization", "Basic Y2xpZW50LTE6c2VjcmV0LTE="))
            .and(body_string("grant_type=refresh_token&refresh_token=ref-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "access-2"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let token = refresh_token(
            &format!("{}/token", server.uri()),
            "client-1",
            Some("secret-1"),
            "ref-1",
            "client_secret_basic",
            None,
            &Default::default(),
        )
        .await
        .expect("refresh token");

        assert_eq!(token.access_token, "access-2");
        assert!(token.refresh_token.is_none());
    }

    #[tokio::test]
    async fn exchange_authorization_code_posts_code_verifier_and_custom_client_id() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string(
                "grant_type=authorization_code&code=code-1&redirect_uri=http%3A%2F%2F127.0.0.1%3A9000%2Fcallback&client_key=client-1&client_secret=secret-1&code_verifier=verifier-1",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "access-3",
                "refresh_token": "ref-3"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let config = OAuthConfig {
            authorization_url: Some("https://provider.example/authorize".to_string()),
            token_url: format!("{}/token", server.uri()),
            device_code_url: None,
            device_verification_url: None,
            device_token_url: None,
            default_scopes: vec![],
            supports_pkce: true,
            device_code_format: "rfc8628".to_string(),
            token_endpoint_auth_method: "client_secret_post".to_string(),
            extra_auth_params: None,
            oauth_client_id: None,
            client_id_param_name: Some("client_key".to_string()),
            request_options: Default::default(),
        };

        let token = exchange_authorization_code(
            &config,
            "client-1",
            Some("secret-1"),
            "code-1",
            "http://127.0.0.1:9000/callback",
            Some("verifier-1"),
        )
        .await
        .expect("token exchange");

        assert_eq!(token.access_token, "access-3");
        assert_eq!(token.refresh_token.as_deref(), Some("ref-3"));
    }
}

impl std::fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TokenResponse([REDACTED])")
    }
}

impl std::fmt::Debug for DeviceCodeResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeviceCodeResponse([REDACTED])")
    }
}

#[cfg(test)]
mod secret_debug_tests {
    use super::*;
    #[test]
    fn token_and_device_code_debug_redacts_capabilities() {
        let secret = "distinctive-cli-oauth-secret-b29c";
        let tokens = TokenResponse {
            access_token: secret.into(),
            refresh_token: Some(secret.into()),
            token_type: None,
            expires_in: None,
            scope: None,
        };
        let device = DeviceCodeResponse {
            device_code: secret.into(),
            user_code: secret.into(),
            verification_uri: Some(format!("https://example.invalid/{secret}")),
            verification_url: None,
            expires_in: 600,
            interval: 5,
        };
        assert!(!format!("{tokens:?}").contains(secret));
        assert!(!format!("{device:?}").contains(secret));
    }
}
