use std::sync::LazyLock;
use std::time::Duration;

use hmac::{Hmac, Mac};
use reqwest::header::{ACCEPT, USER_AGENT};
use reqwest::{Method, StatusCode};
use sha2::Sha256;
use tokio::sync::{Semaphore, SemaphorePermit, TryAcquireError};
use zeroize::Zeroizing;

use crate::models::provider_config::{ProviderConfig, RevocationConfig};
use crate::services::oauth_flow;
use crate::services::user_credentials_service::ResolvedOAuthCredentials;

const MAX_REVOCATION_RESPONSE_BODY_SIZE: usize = 64 * 1024;
const REVOCATION_TIMEOUT: Duration = Duration::from_secs(30);
const GITHUB_USER_AGENT: &str = "nyxid";
const GITHUB_ACCEPT: &str = "application/vnd.github+json";

static REVOCATION_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REVOCATION_TIMEOUT)
        .build()
        .expect("revocation HTTP client must build")
});

static REVOCATION_SEMAPHORE: Semaphore = Semaphore::const_new(32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevocationScope {
    Grant,
    Token,
}

impl RevocationScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Grant => "grant",
            Self::Token => "token",
        }
    }
}

pub struct RevocationRequest<'a> {
    pub provider: &'a ProviderConfig,
    pub scope: RevocationScope,
    pub creds: Option<ResolvedOAuthCredentials>,
    pub access_token: Option<Zeroizing<String>>,
    pub refresh_token: Option<Zeroizing<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenOutcome {
    Delivered,
    NotFound,
    SendFailed,
    PermanentFailure,
    Skipped(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevocationOutcome {
    pub style: Option<String>,
    pub scope: RevocationScope,
    pub access: Option<TokenOutcome>,
    pub refresh: Option<TokenOutcome>,
}

pub fn effective_revocation(provider: &ProviderConfig) -> Option<RevocationConfig> {
    if provider
        .apex_profile
        .as_ref()
        .is_some_and(|p| !p.revocation_supported)
    {
        return None;
    }
    provider.revocation.clone().or_else(|| {
        provider
            .revocation_url
            .as_ref()
            .map(|url| RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: "rfc7009".to_string(),
                url: url.clone(),
                auth: "inherit".to_string(),
                revokes_grant: false,
            })
    })
}

/// A historical false/default flag is not affirmative effect-scope evidence.
pub(crate) fn verified_token_only(config: &RevocationConfig) -> bool {
    use crate::models::provider_config::RevocationEffectScope;
    match config.effect_scope {
        Some(RevocationEffectScope::TokenOnly) => !config.revokes_grant,
        Some(RevocationEffectScope::RequestScoped) => {
            config.style == "github" && config.revokes_grant
        }
        _ => false,
    }
}

pub(crate) fn grant_capable(config: &RevocationConfig) -> bool {
    use crate::models::provider_config::RevocationEffectScope;
    config.revokes_grant
        || matches!(
            config.effect_scope,
            Some(RevocationEffectScope::GrantWide | RevocationEffectScope::RequestScoped)
        )
}

pub(crate) fn effect_scope_name(config: &RevocationConfig) -> Option<&'static str> {
    use crate::models::provider_config::RevocationEffectScope;
    config.effect_scope.map(|scope| match scope {
        RevocationEffectScope::TokenOnly => "token_only",
        RevocationEffectScope::GrantWide => "grant_wide",
        RevocationEffectScope::RequestScoped => "request_scoped",
    })
}

pub fn try_acquire_revocation_permit() -> Result<SemaphorePermit<'static>, TryAcquireError> {
    REVOCATION_SEMAPHORE.try_acquire()
}

/// Best-effort remote revocation. All failures are represented in the outcome.
pub async fn revoke_remote(req: RevocationRequest<'_>) -> RevocationOutcome {
    let Some(config) = effective_revocation(req.provider) else {
        return RevocationOutcome {
            style: None,
            scope: req.scope,
            access: req
                .access_token
                .as_ref()
                .map(|_| TokenOutcome::Skipped("not_configured")),
            refresh: req
                .refresh_token
                .as_ref()
                .map(|_| TokenOutcome::Skipped("not_configured")),
        };
    };

    let style = config.style.clone();
    let access_token = req.access_token.as_ref().map(|token| token.as_str());
    let refresh_token = req.refresh_token.as_ref().map(|token| token.as_str());
    let (access, refresh) = match config.style.as_str() {
        "rfc7009" => {
            let access = revoke_rfc7009_token(
                req.provider,
                &config,
                req.creds.as_ref(),
                access_token,
                "access_token",
            )
            .await;
            let refresh = revoke_rfc7009_token(
                req.provider,
                &config,
                req.creds.as_ref(),
                refresh_token,
                "refresh_token",
            )
            .await;
            (access, refresh)
        }
        "github" => {
            let access =
                revoke_github_token(&config, req.scope, req.creds.as_ref(), access_token).await;
            (access, None)
        }
        "self_bearer" => {
            let access = revoke_self_bearer(&config, access_token).await;
            let refresh = revoke_self_bearer(&config, refresh_token).await;
            (access, refresh)
        }
        "facebook_deauth" if req.scope == RevocationScope::Token => (
            req.access_token
                .as_ref()
                .map(|_| TokenOutcome::Skipped("grant_only")),
            None,
        ),
        "facebook_deauth" => {
            let access = revoke_facebook_grant(&config, req.creds.as_ref(), access_token).await;
            (access, None)
        }
        unknown => {
            tracing::warn!(
                provider_slug = %req.provider.slug,
                revocation_style = %unknown,
                "Skipping unsupported OAuth revocation style"
            );
            (
                req.access_token
                    .as_ref()
                    .map(|_| TokenOutcome::Skipped("unsupported_style")),
                req.refresh_token
                    .as_ref()
                    .map(|_| TokenOutcome::Skipped("unsupported_style")),
            )
        }
    };

    RevocationOutcome {
        style: Some(style),
        scope: req.scope,
        access,
        refresh,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rfc7009Auth {
    None,
    ClientId,
    Basic,
    Post,
    Inherited(super::oauth_client_auth::ClientAuthMethod),
}

async fn revoke_rfc7009_token(
    provider: &ProviderConfig,
    config: &RevocationConfig,
    creds: Option<&ResolvedOAuthCredentials>,
    token: Option<&str>,
    token_type_hint: &'static str,
) -> Option<TokenOutcome> {
    let token = token?;
    let auth = match config.auth.as_str() {
        "inherit" => {
            if provider
                .apex_profile
                .as_ref()
                .is_some_and(|p| !p.revocation_supported)
            {
                return Some(TokenOutcome::Skipped("unsupported_grant"));
            }
            let Ok(method) = super::oauth_client_auth::ClientAuthMethod::parse(
                &provider.token_endpoint_auth_method,
            ) else {
                return Some(TokenOutcome::Skipped("unsupported_auth"));
            };
            if method == super::oauth_client_auth::ClientAuthMethod::PublicNone {
                Rfc7009Auth::ClientId
            } else {
                Rfc7009Auth::Inherited(method)
            }
        }
        "none" => Rfc7009Auth::None,
        "client_id" => Rfc7009Auth::ClientId,
        "basic" => Rfc7009Auth::Basic,
        "post" => Rfc7009Auth::Post,
        unknown => {
            tracing::warn!(
                provider_slug = %provider.slug,
                revocation_auth = %unknown,
                "Skipping unsupported RFC 7009 client authentication mode"
            );
            return Some(TokenOutcome::Skipped("unsupported_auth"));
        }
    };

    if auth == Rfc7009Auth::ClientId && creds.is_none() {
        return Some(TokenOutcome::Skipped("no_credentials"));
    }

    let mut params = zeroize::Zeroizing::new(vec![("token".to_string(), token.to_string())]);
    if config.request_encoding == "form" {
        params.push(("token_type_hint".to_string(), token_type_hint.to_string()));
    }
    let mut request = REVOCATION_CLIENT.post(&config.url);

    match (auth, creds) {
        (Rfc7009Auth::Inherited(method), Some(creds)) => {
            if method.append(provider, creds, &mut params).is_err() {
                return Some(TokenOutcome::Skipped("unsupported_auth"));
            }
            request = match method.apply(
                provider,
                creds,
                request,
                super::oauth_client_auth::AuthPurpose::Revocation,
            ) {
                Ok(request) => request,
                Err(_) => return Some(TokenOutcome::Skipped("unsupported_auth")),
            };
        }
        (
            Rfc7009Auth::Inherited(
                super::oauth_client_auth::ClientAuthMethod::SecretPost
                | super::oauth_client_auth::ClientAuthMethod::SecretBasic,
            ),
            None,
        ) if provider.apex_profile.is_none() => {
            // Legacy RFC 7009 token-only requests remain supported for ordinary providers.
        }
        (Rfc7009Auth::Inherited(_), None) => return Some(TokenOutcome::Skipped("no_credentials")),
        (Rfc7009Auth::Basic, Some(creds)) => {
            request = request.basic_auth(
                creds.client_id.as_str(),
                creds.client_secret.as_ref().map(|s| s.as_str()),
            );
        }
        (Rfc7009Auth::Post, Some(creds)) => {
            params.push((
                oauth_flow::client_id_param_name(provider).to_string(),
                creds.client_id.to_string(),
            ));
            if let Some(secret) = &creds.client_secret {
                params.push(("client_secret".to_string(), secret.to_string()));
            }
        }
        (Rfc7009Auth::ClientId, Some(creds)) => params.push((
            oauth_flow::client_id_param_name(provider).to_string(),
            creds.client_id.to_string(),
        )),
        _ => {}
    }

    let Ok(request) =
        oauth_flow::encode_oauth_request(request, provider, &config.request_encoding, &params)
    else {
        return Some(TokenOutcome::Skipped("unsupported_encoding"));
    };
    Some(match send_revocation_request(request).await {
        Ok(response) if response.status.is_success() => TokenOutcome::Delivered,
        Ok(response)
            if response.status.is_client_error()
                && !matches!(
                    response.status,
                    StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
                ) =>
        {
            TokenOutcome::PermanentFailure
        }
        Ok(_) | Err(_) => TokenOutcome::SendFailed,
    })
}

async fn revoke_github_token(
    config: &RevocationConfig,
    scope: RevocationScope,
    creds: Option<&ResolvedOAuthCredentials>,
    token: Option<&str>,
) -> Option<TokenOutcome> {
    let token = token?;
    let Some(creds) = creds.filter(|creds| creds.client_secret.is_some()) else {
        return Some(TokenOutcome::Skipped("no_credentials"));
    };
    let Some(url) = github_revocation_url(&config.url, &creds.client_id, scope) else {
        return Some(TokenOutcome::SendFailed);
    };

    #[derive(serde::Serialize)]
    struct TokenBody<'a> {
        access_token: &'a str,
    }
    let request = REVOCATION_CLIENT
        .request(Method::DELETE, url)
        .basic_auth(
            creds.client_id.as_str(),
            creds.client_secret.as_ref().map(|s| s.as_str()),
        )
        .header(USER_AGENT, GITHUB_USER_AGENT)
        .header(ACCEPT, GITHUB_ACCEPT)
        .json(&TokenBody {
            access_token: token,
        });

    Some(match send_revocation_request(request).await {
        Ok(response) if response.status == StatusCode::NO_CONTENT => TokenOutcome::Delivered,
        Ok(response) if response.status == StatusCode::NOT_FOUND => TokenOutcome::NotFound,
        Ok(response)
            if response.status.is_client_error()
                && !matches!(
                    response.status,
                    StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
                ) =>
        {
            TokenOutcome::PermanentFailure
        }
        Ok(_) | Err(_) => TokenOutcome::SendFailed,
    })
}

fn github_revocation_url(
    base: &str,
    client_id: &str,
    scope: RevocationScope,
) -> Option<reqwest::Url> {
    let mut url = reqwest::Url::parse(base).ok()?;
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .push(client_id)
        .push(scope.as_str());
    Some(url)
}

async fn revoke_self_bearer(
    config: &RevocationConfig,
    token: Option<&str>,
) -> Option<TokenOutcome> {
    let token = token?;
    let request = REVOCATION_CLIENT.post(&config.url).bearer_auth(token);
    Some(match send_revocation_request(request).await {
        Ok(response) if response.status.is_success() => {
            match serde_json::from_slice::<crate::crypto::secret_json::SecretJson>(&response.body) {
                Ok(body) if body.get("ok").and_then(serde_json::Value::as_bool) != Some(false) => {
                    TokenOutcome::Delivered
                }
                Ok(_) | Err(_) => TokenOutcome::SendFailed,
            }
        }
        Ok(response)
            if response.status.is_client_error()
                && !matches!(
                    response.status,
                    StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
                ) =>
        {
            TokenOutcome::PermanentFailure
        }
        Ok(_) | Err(_) => TokenOutcome::SendFailed,
    })
}

async fn revoke_facebook_grant(
    config: &RevocationConfig,
    creds: Option<&ResolvedOAuthCredentials>,
    token: Option<&str>,
) -> Option<TokenOutcome> {
    let token = token?;
    let mut request = REVOCATION_CLIENT.delete(&config.url).bearer_auth(token);
    if let Some(secret) = creds.and_then(|creds| creds.client_secret.as_deref()) {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
            .expect("HMAC accepts keys of any size");
        mac.update(token.as_bytes());
        let proof = Zeroizing::new(hex::encode(mac.finalize().into_bytes()));
        request = request.form(&[("appsecret_proof", proof.as_str())]);
    }

    Some(match send_revocation_request(request).await {
        Ok(response) if response.status.is_success() => {
            match serde_json::from_slice::<crate::crypto::secret_json::SecretJson>(&response.body) {
                Ok(body)
                    if body.get("success").and_then(serde_json::Value::as_bool) != Some(false) =>
                {
                    TokenOutcome::Delivered
                }
                Ok(_) | Err(_) => TokenOutcome::SendFailed,
            }
        }
        Ok(response)
            if response.status.is_client_error()
                && !matches!(
                    response.status,
                    StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
                ) =>
        {
            TokenOutcome::PermanentFailure
        }
        Ok(_) | Err(_) => TokenOutcome::SendFailed,
    })
}

struct RevocationHttpResponse {
    status: StatusCode,
    body: Zeroizing<Vec<u8>>,
}

#[derive(Clone, Copy, Debug)]
enum RedactedSendFailure {
    Timeout,
    Connect,
    Request,
    Body,
    ResponseTooLarge,
    Other,
}

impl RedactedSendFailure {
    fn from_reqwest(error: &reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else if error.is_connect() {
            Self::Connect
        } else if error.is_request() {
            Self::Request
        } else if error.is_body() || error.is_decode() {
            Self::Body
        } else {
            Self::Other
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Connect => "connect",
            Self::Request => "request",
            Self::Body => "body",
            Self::ResponseTooLarge => "response_too_large",
            Self::Other => "other",
        }
    }
}

async fn send_revocation_request(
    request: reqwest::RequestBuilder,
) -> Result<RevocationHttpResponse, RedactedSendFailure> {
    let mut response = request.send().await.map_err(|error| {
        let redacted = RedactedSendFailure::from_reqwest(&error);
        tracing::warn!(
            failure_kind = redacted.as_str(),
            "OAuth revocation request failed"
        );
        redacted
    })?;
    let status = response.status();
    let mut body = Zeroizing::new(Vec::with_capacity(MAX_REVOCATION_RESPONSE_BODY_SIZE));

    loop {
        let chunk = response.chunk().await.map_err(|error| {
            let redacted = RedactedSendFailure::from_reqwest(&error);
            tracing::warn!(
                failure_kind = redacted.as_str(),
                "OAuth revocation response read failed"
            );
            redacted
        })?;
        let Some(chunk) = chunk else {
            break;
        };
        if body.len().saturating_add(chunk.len()) > MAX_REVOCATION_RESPONSE_BODY_SIZE {
            tracing::warn!(
                failure_kind = RedactedSendFailure::ResponseTooLarge.as_str(),
                "OAuth revocation response exceeded size limit"
            );
            return Err(RedactedSendFailure::ResponseTooLarge);
        }
        body.extend_from_slice(&chunk);
    }

    Ok(RevocationHttpResponse { status, body })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::extract::{Request, State};
    use axum::http::{HeaderMap, Response};
    use axum::routing::any;
    use chrono::Utc;
    use tokio::sync::mpsc;

    use super::*;

    #[derive(Debug)]
    struct CapturedRequest {
        method: Method,
        uri: String,
        headers: HeaderMap,
        body: Vec<u8>,
    }

    #[derive(Clone)]
    struct CaptureState {
        sender: mpsc::UnboundedSender<CapturedRequest>,
        status: StatusCode,
        body: Vec<u8>,
    }

    struct TestServer {
        base_url: String,
        receiver: mpsc::UnboundedReceiver<CapturedRequest>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn capture_request(
        State(state): State<CaptureState>,
        request: Request,
    ) -> Response<Body> {
        let (parts, body) = request.into_parts();
        let body = to_bytes(body, usize::MAX)
            .await
            .expect("read test request body")
            .to_vec();
        state
            .sender
            .send(CapturedRequest {
                method: parts.method,
                uri: parts.uri.to_string(),
                headers: parts.headers,
                body,
            })
            .expect("test receiver should remain open");

        Response::builder()
            .status(state.status)
            .header("content-type", "application/json")
            .body(Body::from(state.body))
            .expect("build test response")
    }

    async fn spawn_server(status: StatusCode, body: impl Into<Vec<u8>>) -> TestServer {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let address = listener.local_addr().expect("test listener address");
        let (sender, receiver) = mpsc::unbounded_channel();
        let state = CaptureState {
            sender,
            status,
            body: body.into(),
        };
        let app = Router::new()
            .fallback(any(capture_request))
            .with_state(state);
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("test server should run");
        });
        TestServer {
            base_url: format!("http://{address}"),
            receiver,
            task,
        }
    }

    fn provider(style: &str, url: String, auth: &str, revokes_grant: bool) -> ProviderConfig {
        ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: "provider-id".to_string(),
            slug: "test-provider".to_string(),
            name: "Test Provider".to_string(),
            description: None,
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://example.com/authorize".to_string()),
            token_url: Some("https://example.com/token".to_string()),
            revocation_url: None,
            revocation: Some(RevocationConfig {
                effect_scope: if style == "github" && revokes_grant {
                    Some(crate::models::provider_config::RevocationEffectScope::RequestScoped)
                } else if !revokes_grant {
                    Some(crate::models::provider_config::RevocationEffectScope::TokenOnly)
                } else {
                    None
                },
                request_encoding: "form".to_string(),
                style: style.to_string(),
                url,
                auth: auth.to_string(),
                revokes_grant,
            }),
            default_scopes: None,
            client_id_encrypted: None,
            client_secret_encrypted: None,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: None,
            is_active: true,
            credential_mode: "admin".to_string(),
            token_endpoint_auth_method: "client_secret_post".to_string(),
            token_request_encoding: None,
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: true,
            extra_auth_params: None,
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: None,
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "test".to_string(),
            revocation_seed_version: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn credentials() -> ResolvedOAuthCredentials {
        ResolvedOAuthCredentials {
            signing_key: None,
            app_source: crate::services::oauth_app_source::OAuthAppSource::Platform,
            client_id: "client-id".to_string().into(),
            client_secret: Some("client-secret".to_string().into()),
            credential_user_id: None,
        }
    }

    #[tokio::test]
    async fn notion_revocation_sends_json_basic_auth_and_version() {
        use wiremock::matchers::{body_json, header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let mut provider = provider(
            "rfc7009",
            format!("{}/v1/oauth/revoke", server.uri()),
            "inherit",
            false,
        );
        provider.token_endpoint_auth_method = "client_secret_basic".into();
        provider.revocation.as_mut().unwrap().request_encoding = "json".into();
        provider
            .oauth_request_headers
            .insert("Notion-Version".into(), "2022-06-28".into());
        for token in ["notion-access", "notion-refresh"] {
            Mock::given(method("POST"))
                .and(path("/v1/oauth/revoke"))
                .and(header("content-type", "application/json"))
                .and(header(
                    "authorization",
                    "Basic Y2xpZW50LWlkOmNsaWVudC1zZWNyZXQ=",
                ))
                .and(header("notion-version", "2022-06-28"))
                .and(body_json(serde_json::json!({ "token": token })))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
                .expect(1)
                .mount(&server)
                .await;
        }
        let outcome = revoke_remote(request(
            &provider,
            RevocationScope::Token,
            Some(credentials()),
            Some("notion-access"),
            Some("notion-refresh"),
        ))
        .await;
        assert_eq!(outcome.access, Some(TokenOutcome::Delivered));
        assert_eq!(outcome.refresh, Some(TokenOutcome::Delivered));
        server.verify().await;
    }

    fn request<'a>(
        provider: &'a ProviderConfig,
        scope: RevocationScope,
        creds: Option<ResolvedOAuthCredentials>,
        access_token: Option<&str>,
        refresh_token: Option<&str>,
    ) -> RevocationRequest<'a> {
        RevocationRequest {
            provider,
            scope,
            creds,
            access_token: access_token.map(|token| Zeroizing::new(token.to_string())),
            refresh_token: refresh_token.map(|token| Zeroizing::new(token.to_string())),
        }
    }

    fn form_fields(body: &[u8]) -> HashMap<String, String> {
        url::form_urlencoded::parse(body)
            .into_owned()
            .collect::<HashMap<_, _>>()
    }

    #[test]
    fn effective_revocation_lifts_legacy_url_without_mutating_provider() {
        let mut provider = provider(
            "rfc7009",
            "https://example.com/structured".to_string(),
            "none",
            false,
        );
        provider.revocation = None;
        provider.revocation_url = Some("https://example.com/legacy".to_string());

        let effective = effective_revocation(&provider).expect("legacy URL should be lifted");
        assert_eq!(effective.style, "rfc7009");
        assert_eq!(effective.url, "https://example.com/legacy");
        assert_eq!(effective.auth, "inherit");
        assert!(!effective.revokes_grant);
        assert!(provider.revocation.is_none());
    }

    #[tokio::test]
    async fn omitted_effect_scope_and_legacy_url_preserve_ordinary_token_revocation() {
        let mut server = spawn_server(StatusCode::OK, Vec::new()).await;
        for legacy in [false, true] {
            let mut config = provider(
                "rfc7009",
                format!("{}/revoke", server.base_url),
                "none",
                false,
            );
            config.revocation.as_mut().unwrap().effect_scope = None;
            if legacy {
                config.revocation_url = Some(config.revocation.take().unwrap().url);
            }
            let result = revoke_remote(request(
                &config,
                RevocationScope::Token,
                None,
                Some("access-never-sent"),
                Some("refresh-never-sent"),
            ))
            .await;
            assert_eq!(result.access, Some(TokenOutcome::Delivered));
            assert_eq!(result.refresh, Some(TokenOutcome::Delivered));
            for _ in 0..2 {
                assert_eq!(server.receiver.recv().await.unwrap().method, Method::POST);
            }
        }
    }

    #[tokio::test]
    async fn public_oauth_revocation_inherits_client_id_only() {
        let mut server = spawn_server(StatusCode::OK, Vec::new()).await;
        let mut provider = provider(
            "rfc7009",
            format!("{}/revoke", server.base_url),
            "inherit",
            false,
        );
        provider.token_endpoint_auth_method = "none".into();
        let mut creds = credentials();
        creds.client_secret = None;
        provider.oauth_resource = Some("https://aspire-mcp.aspireapp.com/mcp".into());
        let outcome = revoke_remote(request(
            &provider,
            RevocationScope::Token,
            Some(creds),
            Some("access-token"),
            None,
        ))
        .await;
        assert_eq!(outcome.access, Some(TokenOutcome::Delivered));
        let captured = server.receiver.recv().await.unwrap();
        assert!(
            !captured
                .headers
                .contains_key(reqwest::header::AUTHORIZATION)
        );
        let fields = form_fields(&captured.body);
        assert!(!fields.contains_key("resource"));
        assert_eq!(fields["client_id"], "client-id");
        assert!(!fields.contains_key("client_secret"));
    }

    #[tokio::test]
    async fn rfc7009_honors_auth_modes_and_never_places_tokens_in_urls() {
        let mut server = spawn_server(StatusCode::OK, Vec::new()).await;
        let mut provider = provider(
            "rfc7009",
            format!("{}/revoke", server.base_url),
            "basic",
            false,
        );

        provider.oauth_resource = Some("https://aspire-mcp.aspireapp.com/mcp".into());
        let outcome = revoke_remote(request(
            &provider,
            RevocationScope::Token,
            Some(credentials()),
            Some("access-secret"),
            None,
        ))
        .await;
        assert_eq!(outcome.access, Some(TokenOutcome::Delivered));
        let captured = server.receiver.recv().await.expect("basic request");
        assert_eq!(captured.method, Method::POST);
        assert_eq!(captured.uri, "/revoke");
        assert_eq!(
            captured.headers[reqwest::header::AUTHORIZATION],
            "Basic Y2xpZW50LWlkOmNsaWVudC1zZWNyZXQ="
        );
        let fields = form_fields(&captured.body);
        assert!(!fields.contains_key("resource"));
        assert_eq!(fields["token"], "access-secret");
        assert_eq!(fields["token_type_hint"], "access_token");
        assert!(!fields.contains_key("client_id"));

        provider.revocation.as_mut().expect("config").auth = "post".to_string();
        revoke_remote(request(
            &provider,
            RevocationScope::Token,
            Some(credentials()),
            Some("post-secret"),
            None,
        ))
        .await;
        let captured = server.receiver.recv().await.expect("post request");
        assert!(
            captured
                .headers
                .get(reqwest::header::AUTHORIZATION)
                .is_none()
        );
        assert!(!captured.uri.contains("post-secret"));
        let fields = form_fields(&captured.body);
        assert!(!fields.contains_key("resource"));
        assert_eq!(fields["client_id"], "client-id");
        assert_eq!(fields["client_secret"], "client-secret");

        provider.revocation.as_mut().expect("config").auth = "client_id".to_string();
        provider.client_id_param_name = Some("client_key".to_string());
        revoke_remote(request(
            &provider,
            RevocationScope::Token,
            Some(credentials()),
            Some("client-id-secret"),
            None,
        ))
        .await;
        let captured = server.receiver.recv().await.expect("client-id request");
        let fields = form_fields(&captured.body);
        assert!(!fields.contains_key("resource"));
        assert_eq!(fields["client_key"], "client-id");
        assert!(!fields.contains_key("client_secret"));

        provider.revocation.as_mut().expect("config").auth = "none".to_string();
        revoke_remote(request(
            &provider,
            RevocationScope::Token,
            None,
            Some("no-auth-secret"),
            None,
        ))
        .await;
        let captured = server.receiver.recv().await.expect("no-auth request");
        let fields = form_fields(&captured.body);
        assert!(!fields.contains_key("resource"));
        assert_eq!(fields.len(), 2);
        assert_eq!(fields["token"], "no-auth-secret");

        provider.revocation.as_mut().expect("config").auth = "basic".to_string();
        revoke_remote(request(
            &provider,
            RevocationScope::Token,
            None,
            Some("degraded-secret"),
            None,
        ))
        .await;
        let captured = server.receiver.recv().await.expect("degraded request");
        assert!(
            captured
                .headers
                .get(reqwest::header::AUTHORIZATION)
                .is_none()
        );
        let fields = form_fields(&captured.body);
        assert!(!fields.contains_key("resource"));
        assert_eq!(fields.len(), 2);
        assert_eq!(fields["token"], "degraded-secret");

        provider.revocation.as_mut().expect("config").auth = "inherit".to_string();
        provider.token_endpoint_auth_method = "client_secret_basic".to_string();
        revoke_remote(request(
            &provider,
            RevocationScope::Token,
            Some(credentials()),
            Some("inherit-secret"),
            None,
        ))
        .await;
        let captured = server.receiver.recv().await.expect("inherited request");
        assert!(
            captured.headers[reqwest::header::AUTHORIZATION]
                .to_str()
                .expect("authorization header")
                .starts_with("Basic ")
        );
    }

    #[tokio::test]
    async fn stripe_apps_inherited_revocation_preserves_client_id_basic_and_token_only_fallback() {
        let mut server = spawn_server(StatusCode::OK, Vec::new()).await;
        let mut provider = provider(
            "rfc7009",
            format!("{}/revoke", server.base_url),
            "inherit",
            false,
        );
        provider.slug = "stripe".into();
        provider.authorization_url =
            Some("https://marketplace.stripe.com/oauth/v2/authorize".into());
        provider.token_endpoint_auth_method = "client_secret_basic".into();
        let outcome = revoke_remote(request(
            &provider,
            RevocationScope::Token,
            Some(credentials()),
            Some("access-secret"),
            None,
        ))
        .await;
        assert_eq!(outcome.access, Some(TokenOutcome::Delivered));
        let captured = server.receiver.recv().await.unwrap();
        assert_eq!(
            captured.headers[reqwest::header::AUTHORIZATION],
            "Basic Y2xpZW50LWlkOmNsaWVudC1zZWNyZXQ="
        );
        assert!(!form_fields(&captured.body).contains_key("client_id"));
        let outcome = revoke_remote(request(
            &provider,
            RevocationScope::Token,
            None,
            Some("access-secret"),
            None,
        ))
        .await;
        assert_eq!(outcome.access, Some(TokenOutcome::Delivered));
        let captured = server.receiver.recv().await.unwrap();
        assert!(
            !captured
                .headers
                .contains_key(reqwest::header::AUTHORIZATION)
        );
        assert_eq!(form_fields(&captured.body).len(), 2);
        provider.token_endpoint_auth_method = "unknown".into();
        let outcome = revoke_remote(request(
            &provider,
            RevocationScope::Token,
            Some(credentials()),
            Some("access-secret"),
            None,
        ))
        .await;
        assert_eq!(
            outcome.access,
            Some(TokenOutcome::Skipped("unsupported_auth"))
        );
        assert!(server.receiver.try_recv().is_err());
    }

    #[tokio::test]
    async fn rfc7009_attempts_refresh_after_access_failure() {
        let mut server = spawn_server(StatusCode::BAD_GATEWAY, Vec::new()).await;
        let provider = provider(
            "rfc7009",
            format!("{}/revoke", server.base_url),
            "none",
            false,
        );

        let outcome = revoke_remote(request(
            &provider,
            RevocationScope::Grant,
            None,
            Some("access-token"),
            Some("refresh-token"),
        ))
        .await;

        assert_eq!(outcome.access, Some(TokenOutcome::SendFailed));
        assert_eq!(outcome.refresh, Some(TokenOutcome::SendFailed));
        let access = server.receiver.recv().await.expect("access request");
        let refresh = server.receiver.recv().await.expect("refresh request");
        assert_eq!(form_fields(&access.body)["token_type_hint"], "access_token");
        assert_eq!(
            form_fields(&refresh.body)["token_type_hint"],
            "refresh_token"
        );
    }

    #[tokio::test]
    async fn permanent_provider_rejections_are_distinct_from_retryable_failures() {
        for (status, expected) in [
            (StatusCode::BAD_REQUEST, TokenOutcome::PermanentFailure),
            (StatusCode::UNAUTHORIZED, TokenOutcome::PermanentFailure),
            (StatusCode::NOT_FOUND, TokenOutcome::PermanentFailure),
            (StatusCode::TOO_MANY_REQUESTS, TokenOutcome::SendFailed),
            (StatusCode::REQUEST_TIMEOUT, TokenOutcome::SendFailed),
            (StatusCode::SERVICE_UNAVAILABLE, TokenOutcome::SendFailed),
        ] {
            let mut server = spawn_server(status, Vec::new()).await;
            let provider = provider(
                "rfc7009",
                format!("{}/revoke", server.base_url),
                "none",
                false,
            );
            let result = revoke_remote(request(
                &provider,
                RevocationScope::Token,
                None,
                Some("synthetic-token"),
                None,
            ))
            .await;
            assert_eq!(result.access, Some(expected));
            assert_eq!(server.receiver.recv().await.unwrap().method, Method::POST);
        }
    }

    #[tokio::test]
    async fn github_uses_scoped_paths_basic_auth_and_required_headers() {
        let mut server = spawn_server(StatusCode::NO_CONTENT, Vec::new()).await;
        let provider = provider(
            "github",
            format!("{}/applications/", server.base_url),
            "inherit",
            true,
        );

        let grant = revoke_remote(request(
            &provider,
            RevocationScope::Grant,
            Some(credentials()),
            Some("github-access"),
            Some("github-refresh"),
        ))
        .await;
        assert_eq!(grant.access, Some(TokenOutcome::Delivered));
        assert_eq!(grant.refresh, None);
        let captured = server.receiver.recv().await.expect("grant request");
        assert_eq!(captured.method, Method::DELETE);
        assert_eq!(captured.uri, "/applications/client-id/grant");
        assert_eq!(captured.headers[USER_AGENT], GITHUB_USER_AGENT);
        assert_eq!(captured.headers[ACCEPT], GITHUB_ACCEPT);
        assert!(
            captured.headers[reqwest::header::AUTHORIZATION]
                .to_str()
                .expect("authorization header")
                .starts_with("Basic ")
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&captured.body)
                .expect("github request json")["access_token"],
            "github-access"
        );
        assert!(!captured.uri.contains("github-access"));
        assert!(server.receiver.try_recv().is_err());

        let token = revoke_remote(request(
            &provider,
            RevocationScope::Token,
            Some(credentials()),
            Some("github-access"),
            Some("github-refresh"),
        ))
        .await;
        assert_eq!(token.access, Some(TokenOutcome::Delivered));
        assert_eq!(token.refresh, None);
        let captured = server.receiver.recv().await.expect("token request");
        assert_eq!(captured.uri, "/applications/client-id/token");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&captured.body)
                .expect("github request json")["access_token"],
            "github-access"
        );
        assert!(server.receiver.try_recv().is_err());
    }

    #[tokio::test]
    async fn github_distinguishes_not_found_and_requires_credentials() {
        let mut server = spawn_server(StatusCode::NOT_FOUND, Vec::new()).await;
        let provider = provider(
            "github",
            format!("{}/applications", server.base_url),
            "inherit",
            true,
        );

        let not_found = revoke_remote(request(
            &provider,
            RevocationScope::Token,
            Some(credentials()),
            Some("missing-token"),
            None,
        ))
        .await;
        assert_eq!(not_found.access, Some(TokenOutcome::NotFound));
        server.receiver.recv().await.expect("not-found request");

        let skipped = revoke_remote(request(
            &provider,
            RevocationScope::Token,
            None,
            Some("unattempted-token"),
            None,
        ))
        .await;
        assert_eq!(
            skipped.access,
            Some(TokenOutcome::Skipped("no_credentials"))
        );
        assert!(server.receiver.try_recv().is_err());
    }

    #[tokio::test]
    async fn self_bearer_rejects_ok_false_and_keeps_token_out_of_url() {
        let mut server = spawn_server(StatusCode::OK, br#"{"ok":false}"#.to_vec()).await;
        let provider = provider(
            "self_bearer",
            format!("{}/slack/revoke", server.base_url),
            "inherit",
            false,
        );

        let outcome = revoke_remote(request(
            &provider,
            RevocationScope::Token,
            None,
            Some("slack-secret"),
            None,
        ))
        .await;
        assert_eq!(outcome.access, Some(TokenOutcome::SendFailed));
        let captured = server.receiver.recv().await.expect("slack request");
        assert_eq!(captured.method, Method::POST);
        assert_eq!(captured.uri, "/slack/revoke");
        assert_eq!(
            captured.headers[reqwest::header::AUTHORIZATION],
            "Bearer slack-secret"
        );
        assert!(captured.body.is_empty());
    }

    #[tokio::test]
    async fn self_bearer_requires_a_parseable_success_body() {
        for (body, expected) in [
            (br#"{"ok":true}"#.as_slice(), TokenOutcome::Delivered),
            (br#"{"ok":false}"#.as_slice(), TokenOutcome::SendFailed),
            (b"".as_slice(), TokenOutcome::SendFailed),
            (b"not-json".as_slice(), TokenOutcome::SendFailed),
        ] {
            let mut server = spawn_server(StatusCode::OK, body.to_vec()).await;
            let provider = provider(
                "self_bearer",
                format!("{}/revoke", server.base_url),
                "none",
                false,
            );
            let outcome = revoke_remote(request(
                &provider,
                RevocationScope::Token,
                None,
                Some("self-bearer-secret"),
                None,
            ))
            .await;
            assert_eq!(outcome.access, Some(expected));
            assert_eq!(server.receiver.recv().await.unwrap().uri, "/revoke");
        }
    }

    #[tokio::test]
    async fn facebook_token_scope_skips_and_grant_uses_bearer_with_proof() {
        let mut server = spawn_server(StatusCode::OK, br#"{"success":true}"#.to_vec()).await;
        let provider = provider(
            "facebook_deauth",
            format!("{}/me/permissions", server.base_url),
            "inherit",
            true,
        );

        let skipped = revoke_remote(request(
            &provider,
            RevocationScope::Token,
            Some(credentials()),
            Some("facebook-secret"),
            None,
        ))
        .await;
        assert_eq!(skipped.access, Some(TokenOutcome::Skipped("grant_only")));
        assert!(server.receiver.try_recv().is_err());

        let delivered = revoke_remote(request(
            &provider,
            RevocationScope::Grant,
            Some(credentials()),
            Some("facebook-secret"),
            None,
        ))
        .await;
        assert_eq!(delivered.access, Some(TokenOutcome::Delivered));
        let captured = server.receiver.recv().await.expect("facebook request");
        assert_eq!(captured.method, Method::DELETE);
        assert_eq!(captured.uri, "/me/permissions");
        assert_eq!(
            captured.headers[reqwest::header::AUTHORIZATION],
            "Bearer facebook-secret"
        );
        let fields = form_fields(&captured.body);
        let proof = fields.get("appsecret_proof").expect("appsecret proof");
        assert_eq!(proof.len(), 64);
        assert!(proof.chars().all(|character| character.is_ascii_hexdigit()));
    }

    #[tokio::test]
    async fn oversized_response_and_unknown_style_fail_without_leaking_or_sending() {
        let mut oversized_server = spawn_server(
            StatusCode::OK,
            vec![b'x'; MAX_REVOCATION_RESPONSE_BODY_SIZE + 1],
        )
        .await;
        let oversized_provider = provider(
            "rfc7009",
            format!("{}/revoke", oversized_server.base_url),
            "none",
            false,
        );
        let outcome = revoke_remote(request(
            &oversized_provider,
            RevocationScope::Token,
            None,
            Some("oversized-secret"),
            None,
        ))
        .await;
        assert_eq!(outcome.access, Some(TokenOutcome::SendFailed));
        let captured = oversized_server
            .receiver
            .recv()
            .await
            .expect("oversized request");
        assert!(!captured.uri.contains("oversized-secret"));

        let mut unused_server = spawn_server(StatusCode::OK, Vec::new()).await;
        let unknown_provider = provider(
            "future_style",
            format!("{}/must-not-run", unused_server.base_url),
            "inherit",
            false,
        );
        let skipped = revoke_remote(request(
            &unknown_provider,
            RevocationScope::Token,
            Some(credentials()),
            Some("unknown-secret"),
            None,
        ))
        .await;
        assert_eq!(
            skipped.access,
            Some(TokenOutcome::Skipped("unsupported_style"))
        );
        assert!(unused_server.receiver.try_recv().is_err());
    }
}
