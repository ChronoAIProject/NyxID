use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Instant;

use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::errors::{AppError, AppResult};

#[cfg(test)]
tokio::task_local! {
    static MOCK_PUSH: (String, Client);
}

#[cfg(test)]
fn test_target(url: String, client: &Client) -> (String, Client) {
    MOCK_PUSH
        .try_with(|(origin, http)| {
            let parsed = url::Url::parse(&url).unwrap();
            (format!("{origin}{}", parsed.path()), http.clone())
        })
        .unwrap_or_else(|_| (url, client.clone()))
}

#[cfg(test)]
pub(super) async fn with_mock_push<T>(
    server: &wiremock::MockServer,
    future: impl std::future::Future<Output = T>,
) -> T {
    MOCK_PUSH
        .scope(
            (server.uri(), Client::builder().no_proxy().build().unwrap()),
            future,
        )
        .await
}

#[cfg(test)]
pub(super) fn test_push_auth(secret: &str) -> (FcmAuth, ApnsAuth) {
    let apns = ApnsAuth {
        encoding_key: crate::crypto::dpop::test_dpop_keypair().0,
        key_id: "fixture".into(),
        team_id: "fixture".into(),
        cached_token: RwLock::new(Some(CachedToken {
            access_token: secret.to_owned().into(),
            expires_at: Instant::now() + std::time::Duration::from_secs(60),
        })),
    };
    let fcm = FcmAuth {
        service_account: FcmServiceAccount {
            client_email: "fixture@example.test".into(),
            private_key: "unused-fixture-key".into(),
        },
        cached_token: RwLock::new(Some(CachedToken {
            access_token: secret.to_owned().into(),
            expires_at: Instant::now() + std::time::Duration::from_secs(60),
        })),
    };
    (fcm, apns)
}

// Provider responses can contain the submitted device token or credentials.
// Only fixed protocol reason codes cross the diagnostic boundary.
async fn response_reason(mut response: reqwest::Response, provider: &str) -> &'static str {
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if bytes.len().saturating_add(chunk.len()) <= 16 * 1024 => {
                bytes.extend_from_slice(&chunk)
            }
            Ok(Some(_)) | Err(_) => return "invalid_response",
            Ok(None) => break,
        }
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return "invalid_response";
    };
    if provider == "fcm"
        && value
            .pointer("/error/details")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|details| {
                details.iter().any(|detail| {
                    detail["@type"] == "type.googleapis.com/google.firebase.fcm.v1.FcmError"
                        && detail["errorCode"] == "UNREGISTERED"
                })
            })
    {
        return "UNREGISTERED";
    }
    let code = if provider == "apns" {
        value.get("reason").and_then(serde_json::Value::as_str)
    } else {
        value
            .pointer("/error/status")
            .and_then(serde_json::Value::as_str)
    };
    match (provider, code) {
        ("apns", Some("BadDeviceToken")) => "BadDeviceToken",
        ("apns", Some("ExpiredProviderToken")) => "ExpiredProviderToken",
        ("apns", Some("Unregistered")) => "Unregistered",
        ("apns", Some("DeviceTokenNotForTopic")) => "DeviceTokenNotForTopic",
        ("apns", Some("TooManyRequests")) => "TooManyRequests",
        ("apns", Some("ServiceUnavailable")) => "ServiceUnavailable",
        ("apns", Some("InvalidProviderToken")) => "InvalidProviderToken",
        ("fcm", Some("INVALID_ARGUMENT")) => "INVALID_ARGUMENT",
        ("fcm", Some("NOT_FOUND")) => "NOT_FOUND",
        ("fcm", Some("UNAUTHENTICATED")) => "UNAUTHENTICATED",
        ("fcm", Some("PERMISSION_DENIED")) => "PERMISSION_DENIED",
        ("fcm", Some("RESOURCE_EXHAUSTED")) => "RESOURCE_EXHAUSTED",
        ("fcm", Some("UNAVAILABLE")) => "UNAVAILABLE",
        ("fcm", Some("INTERNAL")) => "INTERNAL",
        _ => "provider_rejected",
    }
}

// A provider refusal may include either HTTP Retry-After form. The scheduler
// bounds its own retry window; do not shorten a provider's requested delay.
fn retry_after_seconds(response: &reqwest::Response) -> Option<u64> {
    let value = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?;
    value.parse().ok().or_else(|| {
        chrono::DateTime::parse_from_rfc2822(value).ok().map(|at| {
            (at.with_timezone(&chrono::Utc) - chrono::Utc::now())
                .num_seconds()
                .max(1) as u64
        })
    })
}

// ---------------------------------------------------------------------------
// Dedicated HTTP/2 client for APNs
// ---------------------------------------------------------------------------
// Apple requires HTTP/2 for all APNs connections. The shared reqwest client
// negotiates the protocol via ALPN, which can cause hyper Parse(Version)
// errors when the connection pool mixes HTTP/1.1 and HTTP/2 origins.
// A dedicated client with `http2_prior_knowledge()` forces HTTP/2 framing
// unconditionally, eliminating the mismatch.

static APNS_HTTP_CLIENT: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .http2_prior_knowledge()
        .connect_timeout(std::time::Duration::from_secs(10))
        .pool_idle_timeout(std::time::Duration::from_secs(90))
        .build()
        .expect("Failed to create APNs HTTP/2 client")
});

// ---------------------------------------------------------------------------
// Shared token cache
// ---------------------------------------------------------------------------

struct CachedToken {
    access_token: zeroize::Zeroizing<String>,
    expires_at: Instant,
}

// Google-issued FCM credentials normally last one hour. Accept at most one
// day, retaining the existing 60-second refresh margin with checked arithmetic.
fn fcm_token_expiry(expires_in: u64) -> AppResult<Instant> {
    if expires_in > 24 * 60 * 60 {
        return Err(AppError::Internal(
            "FCM token lifetime is unsupported".into(),
        ));
    }
    Instant::now()
        .checked_add(std::time::Duration::from_secs(
            expires_in.saturating_sub(60),
        ))
        .ok_or_else(|| AppError::Internal("FCM token lifetime is unsupported".into()))
}

// ---------------------------------------------------------------------------
// FCM (Firebase Cloud Messaging) via HTTP v1 API
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct FcmServiceAccount {
    client_email: String,
    private_key: String,
}

/// Holds the FCM service account credentials and a cached OAuth2 access token.
pub struct FcmAuth {
    service_account: FcmServiceAccount,
    cached_token: RwLock<Option<CachedToken>>,
}

impl FcmAuth {
    /// Load and parse a Google service account JSON file.
    pub fn from_service_account_file(path: &str) -> AppResult<Self> {
        let content = zeroize::Zeroizing::new(
            std::fs::read_to_string(path)
                .map_err(|_| AppError::Internal("Failed to read FCM service account".into()))?,
        );

        let sa: FcmServiceAccount = serde_json::from_str(&content)
            .map_err(|_| AppError::Internal("Invalid FCM service account JSON".into()))?;

        Ok(Self {
            service_account: sa,
            cached_token: RwLock::new(None),
        })
    }

    /// Get a valid OAuth2 access token, refreshing if needed.
    async fn get_access_token(
        &self,
        http_client: &Client,
    ) -> AppResult<zeroize::Zeroizing<String>> {
        // Check cached token
        {
            let guard = self.cached_token.read().await;
            if let Some(cached) = guard.as_ref()
                && Instant::now() < cached.expires_at
            {
                return Ok(cached.access_token.clone());
            }
        }

        self.refresh_access_token(http_client).await
    }

    async fn refresh_access_token(
        &self,
        http_client: &Client,
    ) -> AppResult<zeroize::Zeroizing<String>> {
        // Acquire write lock first to prevent thundering herd:
        // multiple tasks observing an expired token would otherwise all refresh concurrently.
        let mut guard = self.cached_token.write().await;

        // Double-check: another task may have refreshed while we waited for the write lock
        if let Some(cached) = guard.as_ref()
            && Instant::now() < cached.expires_at
        {
            return Ok(cached.access_token.clone());
        }

        let now = chrono::Utc::now();
        let exp = now + chrono::Duration::hours(1);

        let claims = serde_json::json!({
            "iss": self.service_account.client_email,
            "scope": "https://www.googleapis.com/auth/firebase.messaging",
            "aud": "https://oauth2.googleapis.com/token",
            "iat": now.timestamp(),
            "exp": exp.timestamp(),
        });

        let key =
            jsonwebtoken::EncodingKey::from_rsa_pem(self.service_account.private_key.as_bytes())
                .map_err(|e| AppError::Internal(format!("Invalid FCM private key: {e}")))?;

        let header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        let assertion = jsonwebtoken::encode(&header, &claims, &key)
            .map_err(|e| AppError::Internal(format!("Failed to sign FCM JWT assertion: {e}")))?;

        let resp = http_client
            .post("https://oauth2.googleapis.com/token")
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", &assertion),
            ])
            .send()
            .await
            .map_err(|_| AppError::Internal("FCM token request failed".into()))?;

        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let code = response_reason(resp, "fcm").await;
            return Err(AppError::Internal(format!(
                "FCM token exchange failed (HTTP {status}, {code})"
            )));
        }

        #[derive(Deserialize)]
        struct TokenResponse {
            access_token: zeroize::Zeroizing<String>,
            expires_in: u64,
        }

        let token_resp: TokenResponse = resp
            .json()
            .await
            .map_err(|_| AppError::Internal("FCM token parse failed".into()))?;

        let expires_at = fcm_token_expiry(token_resp.expires_in)?;

        let access_token = token_resp.access_token.clone();

        *guard = Some(CachedToken {
            access_token: token_resp.access_token,
            expires_at,
        });

        Ok(access_token)
    }
}

/// Result of sending an FCM notification.
pub enum FcmSendResult {
    /// Successful delivery (FCM accepted the message).
    Success {
        #[allow(dead_code)]
        message_name: String,
    },
    /// The device token is invalid (UNREGISTERED); caller should remove it.
    TokenInvalid,
    /// Send failed for another reason.
    Failed {
        reason: String,
        status: u16,
        retry_after: Option<u64>,
    },
}

#[derive(Serialize)]
struct FcmMessagePayload {
    message: FcmMessage,
}

#[derive(Serialize)]
struct FcmMessage {
    token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    notification: Option<FcmNotification>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    android: Option<FcmAndroidConfig>,
}

#[derive(Serialize)]
struct FcmNotification {
    title: String,
    body: String,
}

#[derive(Serialize)]
struct FcmAndroidConfig {
    priority: String,
    notification: FcmAndroidNotification,
}

#[derive(Serialize)]
struct FcmAndroidNotification {
    channel_id: String,
    sound: String,
    default_sound: bool,
    default_vibrate_timings: bool,
    notification_priority: String,
}

/// Parse a successful FCM response into an `FcmSendResult`.
async fn parse_fcm_success(resp: reqwest::Response) -> FcmSendResult {
    #[derive(Deserialize)]
    struct FcmResponse {
        name: String,
    }
    let fcm_resp: FcmResponse = resp.json().await.unwrap_or(FcmResponse {
        name: String::new(),
    });
    FcmSendResult::Success {
        message_name: fcm_resp.name,
    }
}

/// Send a push notification via FCM HTTP v1 API.
pub async fn send_fcm_notification(
    http_client: &Client,
    fcm_auth: &FcmAuth,
    project_id: &str,
    device_token: &str,
    title: &str,
    body: &str,
    data: &HashMap<String, String>,
) -> AppResult<FcmSendResult> {
    let endpoint = format!("https://fcm.googleapis.com/v1/projects/{project_id}/messages:send");
    #[cfg(test)]
    let (endpoint, test_client) = test_target(endpoint, http_client);
    #[cfg(test)]
    let http_client = &test_client;
    send_fcm_notification_to(
        http_client,
        fcm_auth,
        device_token,
        title,
        body,
        data,
        &endpoint,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn send_fcm_notification_to(
    http_client: &Client,
    fcm_auth: &FcmAuth,
    device_token: &str,
    title: &str,
    body: &str,
    data: &HashMap<String, String>,
    endpoint: &str,
) -> AppResult<FcmSendResult> {
    let access_token = fcm_auth.get_access_token(http_client).await?;

    let payload = FcmMessagePayload {
        message: FcmMessage {
            token: device_token.to_string(),
            notification: Some(FcmNotification {
                title: title.to_string(),
                body: body.to_string(),
            }),
            data: if data.is_empty() {
                None
            } else {
                Some(data.clone())
            },
            android: Some(FcmAndroidConfig {
                priority: "high".to_string(),
                notification: FcmAndroidNotification {
                    channel_id: "approvals".to_string(),
                    sound: "default".to_string(),
                    default_sound: true,
                    default_vibrate_timings: true,
                    notification_priority: "PRIORITY_MAX".to_string(),
                },
            }),
        },
    };

    let url = endpoint;

    let resp = http_client
        .post(url)
        .bearer_auth(access_token.as_str())
        .json(&payload)
        .send()
        .await
        .map_err(|_| AppError::Internal("FCM send request failed".into()))?;

    let status = resp.status();

    if status.is_success() {
        return Ok(parse_fcm_success(resp).await);
    }

    let retry_after = retry_after_seconds(&resp);
    let reason_code = response_reason(resp, "fcm").await;

    match status.as_u16() {
        404 if reason_code == "UNREGISTERED" => {
            tracing::warn!("FCM token unregistered, marking for removal");
            Ok(FcmSendResult::TokenInvalid)
        }
        401 => {
            // Token expired -- try refresh once
            tracing::warn!("FCM 401: refreshing access token and retrying");
            let new_token = fcm_auth.refresh_access_token(http_client).await?;

            let retry_resp = http_client
                .post(url)
                .bearer_auth(new_token.as_str())
                .json(&payload)
                .send()
                .await
                .map_err(|_| AppError::Internal("FCM retry failed".into()))?;

            if retry_resp.status().is_success() {
                Ok(parse_fcm_success(retry_resp).await)
            } else {
                let status = retry_resp.status().as_u16();
                let retry_after = retry_after_seconds(&retry_resp);
                let reason_code = response_reason(retry_resp, "fcm").await;
                tracing::warn!(status, reason_code, "FCM retry failed");
                Ok(FcmSendResult::Failed {
                    reason: format!("FCM retry failed (HTTP {status}, {reason_code})"),
                    status,
                    retry_after,
                })
            }
        }
        400 => {
            tracing::warn!(reason_code, "FCM bad request");
            Ok(FcmSendResult::Failed {
                reason: format!("FCM bad request ({reason_code})"),
                status: status.as_u16(),
                retry_after,
            })
        }
        _ => {
            tracing::warn!(status = status.as_u16(), reason_code, "FCM send failed");
            Ok(FcmSendResult::Failed {
                reason: format!("FCM error (HTTP {}, {reason_code})", status.as_u16()),
                status: status.as_u16(),
                retry_after,
            })
        }
    }
}

/// Send a silent (data-only) FCM notification for decision updates.
pub async fn send_fcm_silent(
    http_client: &Client,
    fcm_auth: &FcmAuth,
    project_id: &str,
    device_token: &str,
    data: &HashMap<String, String>,
) -> AppResult<FcmSendResult> {
    let access_token = fcm_auth.get_access_token(http_client).await?;

    let payload = FcmMessagePayload {
        message: FcmMessage {
            token: device_token.to_string(),
            notification: None,
            data: Some(data.clone()),
            android: None,
        },
    };

    let url = format!("https://fcm.googleapis.com/v1/projects/{project_id}/messages:send");
    #[cfg(test)]
    let (url, test_client) = test_target(url, http_client);
    #[cfg(test)]
    let http_client = &test_client;

    let resp = http_client
        .post(url)
        .bearer_auth(access_token.as_str())
        .json(&payload)
        .send()
        .await
        .map_err(|_| AppError::Internal("FCM silent send failed".into()))?;

    if resp.status().is_success() {
        Ok(FcmSendResult::Success {
            message_name: String::new(),
        })
    } else if resp.status().as_u16() == 404 {
        Ok(FcmSendResult::TokenInvalid)
    } else {
        let status = resp.status().as_u16();
        let retry_after = retry_after_seconds(&resp);
        let reason_code = response_reason(resp, "fcm").await;
        Ok(FcmSendResult::Failed {
            reason: format!("FCM silent error (HTTP {status}, {reason_code})"),
            status,
            retry_after,
        })
    }
}

// ---------------------------------------------------------------------------
// APNs (Apple Push Notification service)
// ---------------------------------------------------------------------------

/// Holds the APNs provider token credentials and a cached JWT.
pub struct ApnsAuth {
    encoding_key: jsonwebtoken::EncodingKey,
    key_id: String,
    team_id: String,
    cached_token: RwLock<Option<CachedToken>>,
}

impl ApnsAuth {
    /// Load an APNs .p8 key and prepare the signing state.
    pub fn new(key_path: &str, key_id: &str, team_id: &str) -> AppResult<Self> {
        let key_bytes = std::fs::read(key_path).map_err(|e| {
            AppError::Internal(format!("Failed to read APNs key at {key_path}: {e}"))
        })?;

        let encoding_key = jsonwebtoken::EncodingKey::from_ec_pem(&key_bytes)
            .map_err(|e| AppError::Internal(format!("Invalid APNs .p8 key: {e}")))?;

        Ok(Self {
            encoding_key,
            key_id: key_id.to_string(),
            team_id: team_id.to_string(),
            cached_token: RwLock::new(None),
        })
    }

    /// Get a valid APNs provider JWT, refreshing if needed.
    async fn get_token(&self) -> AppResult<zeroize::Zeroizing<String>> {
        {
            let guard = self.cached_token.read().await;
            if let Some(cached) = guard.as_ref()
                && Instant::now() < cached.expires_at
            {
                return Ok(cached.access_token.clone());
            }
        }

        self.refresh_token().await
    }

    async fn refresh_token(&self) -> AppResult<zeroize::Zeroizing<String>> {
        // Acquire write lock first to prevent redundant JWT signing
        let mut guard = self.cached_token.write().await;

        // Double-check: another task may have refreshed while we waited
        if let Some(cached) = guard.as_ref()
            && Instant::now() < cached.expires_at
        {
            return Ok(cached.access_token.clone());
        }

        let now = chrono::Utc::now();

        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256);
        header.kid = Some(self.key_id.clone());

        let claims = serde_json::json!({
            "iss": self.team_id,
            "iat": now.timestamp(),
        });

        let token = zeroize::Zeroizing::new(
            jsonwebtoken::encode(&header, &claims, &self.encoding_key)
                .map_err(|e| AppError::Internal(format!("Failed to sign APNs JWT: {e}")))?,
        );

        // Cache for 50 minutes (APNs tokens valid up to 1 hour)
        let expires_at = Instant::now() + std::time::Duration::from_secs(50 * 60);

        let token_clone = token.clone();
        *guard = Some(CachedToken {
            access_token: token,
            expires_at,
        });

        Ok(token_clone)
    }
}

/// Result of sending an APNs notification.
pub enum ApnsSendResult {
    /// Successfully accepted by APNs.
    Success,
    /// Device token is invalid (BadDeviceToken or Unregistered); remove it.
    TokenInvalid,
    /// Send failed for another reason.
    Failed {
        reason: String,
        status: u16,
        retry_after: Option<u64>,
    },
}

/// Send an alert notification via APNs HTTP/2 API.
///
/// Uses a dedicated HTTP/2 client (`APNS_HTTP_CLIENT`) instead of the shared
/// client to avoid protocol version mismatch errors with Apple's servers.
#[allow(clippy::too_many_arguments)]
pub async fn send_apns_notification(
    _http_client: &Client,
    apns_auth: &ApnsAuth,
    device_token: &str,
    topic: &str,
    sandbox: bool,
    title: &str,
    body: &str,
    data: &HashMap<String, String>,
) -> AppResult<ApnsSendResult> {
    let host = if sandbox {
        "api.sandbox.push.apple.com"
    } else {
        "api.push.apple.com"
    };
    let url = format!("https://{host}/3/device/{device_token}");
    #[cfg(test)]
    let (url, test_client) = test_target(url, &APNS_HTTP_CLIENT);
    #[cfg(test)]
    let http_client = &test_client;
    #[cfg(not(test))]
    let http_client = &*APNS_HTTP_CLIENT;
    send_apns_notification_to(http_client, apns_auth, &url, topic, title, body, data).await
}

#[allow(clippy::too_many_arguments)]
async fn send_apns_notification_to(
    http_client: &Client,
    apns_auth: &ApnsAuth,
    url: &str,
    topic: &str,
    title: &str,
    body: &str,
    data: &HashMap<String, String>,
) -> AppResult<ApnsSendResult> {
    let jwt = apns_auth.get_token().await?;

    // Store-and-forward for up to 5 minutes (matches typical approval timeout)
    let apns_expiration = format!("{}", chrono::Utc::now().timestamp() + 300);

    let payload = apns_alert_payload(title, body, data);

    let resp = http_client
        .post(url)
        .bearer_auth(jwt.as_str())
        .header("apns-topic", topic)
        .header("apns-push-type", "alert")
        .header("apns-priority", "10")
        .header("apns-expiration", &apns_expiration)
        .json(&payload)
        .send()
        .await
        .map_err(|_| {
            tracing::error!("APNs send failed");
            AppError::Internal("APNs send failed".into())
        })?;

    let status = resp.status();

    if status.is_success() {
        return Ok(ApnsSendResult::Success);
    }

    let retry_after = retry_after_seconds(&resp);
    let reason_code = response_reason(resp, "apns").await;

    match status.as_u16() {
        400 if reason_code == "BadDeviceToken" => {
            tracing::warn!("APNs BadDeviceToken, marking for removal");
            Ok(ApnsSendResult::TokenInvalid)
        }
        410 => {
            tracing::warn!("APNs 410 Unregistered, marking for removal");
            Ok(ApnsSendResult::TokenInvalid)
        }
        403 if reason_code == "ExpiredProviderToken" => {
            // Refresh JWT and retry once
            tracing::warn!("APNs ExpiredProviderToken: refreshing and retrying");
            let new_jwt = apns_auth.refresh_token().await?;

            let retry_resp = http_client
                .post(url)
                .bearer_auth(new_jwt.as_str())
                .header("apns-topic", topic)
                .header("apns-push-type", "alert")
                .header("apns-priority", "10")
                .header("apns-expiration", &apns_expiration)
                .json(&payload)
                .send()
                .await
                .map_err(|_| {
                    tracing::error!("APNs retry transport failed");
                    AppError::Internal("APNs retry transport failed".into())
                })?;

            if retry_resp.status().is_success() {
                Ok(ApnsSendResult::Success)
            } else {
                let status = retry_resp.status().as_u16();
                let retry_after = retry_after_seconds(&retry_resp);
                let reason_code = response_reason(retry_resp, "apns").await;
                Ok(ApnsSendResult::Failed {
                    reason: format!("APNs retry failed (HTTP {status}, {reason_code})"),
                    status,
                    retry_after,
                })
            }
        }
        _ => {
            tracing::warn!(status = status.as_u16(), reason_code, "APNs send failed");
            Ok(ApnsSendResult::Failed {
                reason: format!("APNs error (HTTP {}, {reason_code})", status.as_u16()),
                status: status.as_u16(),
                retry_after,
            })
        }
    }
}

/// Send a silent (background) notification via APNs.
///
/// Uses the dedicated HTTP/2 client (`APNS_HTTP_CLIENT`).
pub async fn send_apns_silent(
    _http_client: &Client,
    apns_auth: &ApnsAuth,
    device_token: &str,
    topic: &str,
    sandbox: bool,
    data: &HashMap<String, String>,
) -> AppResult<ApnsSendResult> {
    let jwt = apns_auth.get_token().await?;

    let host = if sandbox {
        "api.sandbox.push.apple.com"
    } else {
        "api.push.apple.com"
    };

    let url = format!("https://{host}/3/device/{device_token}");
    #[cfg(test)]
    let (url, test_client) = test_target(url, &APNS_HTTP_CLIENT);
    #[cfg(test)]
    let http_client = &test_client;
    #[cfg(not(test))]
    let http_client = &*APNS_HTTP_CLIENT;

    let mut payload = serde_json::json!({
        "aps": {
            "content-available": 1,
        }
    });

    if let Some(obj) = payload.as_object_mut() {
        for (k, v) in data {
            obj.insert(k.clone(), serde_json::Value::String(v.clone()));
        }
    }

    let resp = http_client
        .post(url)
        .bearer_auth(jwt.as_str())
        .header("apns-topic", topic)
        .header("apns-push-type", "background")
        .header("apns-priority", "5")
        .header("apns-expiration", "0")
        .json(&payload)
        .send()
        .await
        .map_err(|_| {
            tracing::error!("APNs silent send failed");
            AppError::Internal("APNs silent send failed".into())
        })?;

    let resp_status = resp.status().as_u16();

    if resp.status().is_success() {
        Ok(ApnsSendResult::Success)
    } else {
        let retry_after = retry_after_seconds(&resp);
        let reason_code = response_reason(resp, "apns").await;
        if resp_status == 410 || (resp_status == 400 && reason_code == "BadDeviceToken") {
            Ok(ApnsSendResult::TokenInvalid)
        } else {
            Ok(ApnsSendResult::Failed {
                reason: format!("APNs silent error (HTTP {resp_status}, {reason_code})"),
                status: resp_status,
                retry_after,
            })
        }
    }
}

/// Notification category that carries Approve/Deny actions on iPhone and
/// Apple Watch. Only a service approval request that can be decided from the
/// notification gets it; execution proposals (`can_decide: false`) need the
/// app's review, and every other push type is informational.
const APPROVAL_REQUEST_CATEGORY: &str = "APPROVAL_REQUEST";

fn apns_alert_category(data: &HashMap<String, String>) -> Option<&'static str> {
    let approval_request = data
        .get("type")
        .is_some_and(|kind| kind == "approval_request");
    let review_only = data.get("can_decide").is_some_and(|value| value == "false");
    (approval_request && !review_only).then_some(APPROVAL_REQUEST_CATEGORY)
}

fn apns_alert_payload(
    title: &str,
    body: &str,
    data: &HashMap<String, String>,
) -> serde_json::Value {
    let mut payload = serde_json::json!({
        "aps": {
            "alert": {
                "title": title,
                "body": body,
            },
            "sound": "default",
            "mutable-content": 1,
        }
    });

    if let Some(category) = apns_alert_category(data) {
        payload["aps"]["category"] = serde_json::Value::from(category);
    }

    // Merge data fields into the top-level payload
    if let Some(obj) = payload.as_object_mut() {
        for (k, v) in data {
            obj.insert(k.clone(), serde_json::Value::String(v.clone()));
        }
    }

    payload
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fcm_cache_expiry_bounds_provider_lifetime_and_preserves_refresh_margin() {
        for ttl in [u64::MAX, 24 * 60 * 60 + 1] {
            assert!(fcm_token_expiry(ttl).is_err());
        }
        let before = Instant::now();
        let expiry = fcm_token_expiry(3600).unwrap();
        assert!(expiry >= before + std::time::Duration::from_secs(3540));
        assert!(expiry <= Instant::now() + std::time::Duration::from_secs(3540));
    }

    #[tokio::test]
    async fn actual_push_transports_contain_provider_bodies_and_device_urls() {
        use tracing::instrument::WithSubscriber;
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};
        let secret = "distinctive-push-device-response-546c";
        let capture = tempfile::NamedTempFile::new().unwrap();
        let writer = capture.reopen().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || writer.try_clone().unwrap())
            .finish();
        let client = Client::new();
        let server = MockServer::start().await;
        let (fcm, apns) = test_push_auth(secret);
        let diagnostic = async {
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(400).set_body_json(
                    serde_json::json!({"reason":secret,"error":{"status":secret,"message":secret}}),
                ))
                .mount(&server)
                .await;
            let endpoint = format!("{}/3/device/{secret}", server.uri());
            let result = send_apns_notification_to(
                &client,
                &apns,
                &endpoint,
                "fixture.topic",
                "title",
                "body",
                &HashMap::new(),
            )
            .await
            .unwrap();
            let ApnsSendResult::Failed { reason, .. } = result else {
                panic!("expected provider rejection")
            };
            assert!(!reason.contains(secret));
            let result = send_fcm_notification_to(
                &client,
                &fcm,
                secret,
                "title",
                "body",
                &HashMap::new(),
                &endpoint,
            )
            .await
            .unwrap();
            let FcmSendResult::Failed { reason, .. } = result else {
                panic!("expected provider rejection")
            };
            assert!(!reason.contains(secret));
            server.reset().await;
            // A missing project/endpoint is not proof of an invalid device.
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(404).set_body_json(
                    serde_json::json!({"error":{"status":"NOT_FOUND","message":secret}}),
                ))
                .mount(&server)
                .await;
            assert!(matches!(
                send_fcm_notification_to(
                    &client,
                    &fcm,
                    secret,
                    "title",
                    "body",
                    &HashMap::new(),
                    &endpoint
                )
                .await
                .unwrap(),
                FcmSendResult::Failed { status: 404, .. }
            ));
            server.reset().await;
            Mock::given(method("POST")).respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "120").set_body_json(
                    serde_json::json!({"error":{"status":"RESOURCE_EXHAUSTED","message":secret},"reason":"TooManyRequests"}),
                )).mount(&server).await;
            assert!(matches!(
                send_fcm_notification_to(
                    &client,
                    &fcm,
                    secret,
                    "title",
                    "body",
                    &HashMap::new(),
                    &endpoint
                )
                .await
                .unwrap(),
                FcmSendResult::Failed {
                    status: 429,
                    retry_after: Some(120),
                    ..
                }
            ));
            assert!(matches!(
                send_apns_notification_to(
                    &client,
                    &apns,
                    &endpoint,
                    "fixture.topic",
                    "title",
                    "body",
                    &HashMap::new()
                )
                .await
                .unwrap(),
                ApnsSendResult::Failed {
                    status: 429,
                    retry_after: Some(120),
                    ..
                }
            ));
            server.reset().await;
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(400).set_body_json(
                        serde_json::json!({"reason":"BadDeviceToken","echo":secret}),
                    ),
                )
                .mount(&server)
                .await;
            assert!(matches!(
                send_apns_notification_to(
                    &client,
                    &apns,
                    &endpoint,
                    "fixture.topic",
                    "title",
                    "body",
                    &HashMap::new()
                )
                .await
                .unwrap(),
                ApnsSendResult::TokenInvalid
            ));
            server.reset().await;
            let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let observed = requests.clone();
            Mock::given(method("POST"))
                .respond_with(move |_: &wiremock::Request| {
                    if observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                        ResponseTemplate::new(403).set_body_json(
                            serde_json::json!({"reason":"ExpiredProviderToken","echo":secret}),
                        )
                    } else {
                        ResponseTemplate::new(200)
                    }
                })
                .mount(&server)
                .await;
            assert!(matches!(
                send_apns_notification_to(
                    &client,
                    &apns,
                    &endpoint,
                    "fixture.topic",
                    "title",
                    "body",
                    &HashMap::new()
                )
                .await
                .unwrap(),
                ApnsSendResult::Success
            ));
            assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 2);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let unavailable = format!(
                "http://{}/3/device/{secret}?credential={secret}",
                listener.local_addr().unwrap()
            );
            drop(listener);
            let error = send_apns_notification_to(
                &client,
                &apns,
                &unavailable,
                "fixture.topic",
                "title",
                "body",
                &HashMap::new(),
            )
            .await
            .err()
            .unwrap();
            assert!(!error.to_string().contains(secret));
            let response = axum::response::IntoResponse::into_response(error);
            let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains(secret));
        };
        diagnostic.with_subscriber(subscriber).await;
        assert!(
            !std::fs::read_to_string(capture.path())
                .unwrap()
                .contains(secret)
        );
    }

    #[test]
    fn fcm_send_result_variants() {
        let success = FcmSendResult::Success {
            message_name: "projects/test/messages/123".to_string(),
        };
        assert!(matches!(success, FcmSendResult::Success { .. }));
        assert!(matches!(
            FcmSendResult::TokenInvalid,
            FcmSendResult::TokenInvalid
        ));
        assert!(matches!(
            FcmSendResult::Failed {
                reason: String::new(),
                status: 400,
                retry_after: None
            },
            FcmSendResult::Failed { .. }
        ));
    }

    #[test]
    fn apns_send_result_variants() {
        assert!(matches!(ApnsSendResult::Success, ApnsSendResult::Success));
        assert!(matches!(
            ApnsSendResult::TokenInvalid,
            ApnsSendResult::TokenInvalid
        ));
        assert!(matches!(
            ApnsSendResult::Failed {
                reason: String::new(),
                status: 400,
                retry_after: None
            },
            ApnsSendResult::Failed { .. }
        ));
    }

    #[test]
    fn fcm_message_payload_serialization() {
        let payload = FcmMessagePayload {
            message: FcmMessage {
                token: "device-token-123".to_string(),
                notification: Some(FcmNotification {
                    title: "Test Title".to_string(),
                    body: "Test Body".to_string(),
                }),
                data: Some(HashMap::from([
                    ("type".to_string(), "approval_request".to_string()),
                    ("request_id".to_string(), "req-1".to_string()),
                ])),
                android: Some(FcmAndroidConfig {
                    priority: "high".to_string(),
                    notification: FcmAndroidNotification {
                        channel_id: "approvals".to_string(),
                        sound: "default".to_string(),
                        default_sound: true,
                        default_vibrate_timings: true,
                        notification_priority: "PRIORITY_MAX".to_string(),
                    },
                }),
            },
        };

        let json = serde_json::to_value(&payload).expect("serialize");
        assert_eq!(json["message"]["token"], "device-token-123");
        assert_eq!(json["message"]["notification"]["title"], "Test Title");
        assert_eq!(json["message"]["notification"]["body"], "Test Body");
        assert_eq!(json["message"]["android"]["priority"], "high");
        assert_eq!(
            json["message"]["android"]["notification"]["channel_id"],
            "approvals"
        );
        assert_eq!(
            json["message"]["android"]["notification"]["notification_priority"],
            "PRIORITY_MAX"
        );
        assert!(json["message"]["data"]["type"].is_string());
    }

    #[test]
    fn fcm_message_payload_omits_none_fields() {
        let payload = FcmMessagePayload {
            message: FcmMessage {
                token: "tok".to_string(),
                notification: None,
                data: None,
                android: None,
            },
        };

        let json = serde_json::to_value(&payload).expect("serialize");
        assert!(json["message"]["notification"].is_null());
        assert!(json["message"]["data"].is_null());
        assert!(json["message"]["android"].is_null());
    }

    #[test]
    fn apns_alert_payload_structure() {
        let payload = serde_json::json!({
            "aps": {
                "alert": {
                    "title": "Approval Required",
                    "body": "A service is requesting access",
                },
                "sound": "default",
                "mutable-content": 1,
                "category": "APPROVAL_REQUEST",
            },
            "type": "approval_request",
            "request_id": "req-123",
        });

        assert_eq!(payload["aps"]["alert"]["title"], "Approval Required");
        assert_eq!(payload["aps"]["category"], "APPROVAL_REQUEST");
        // Badge should NOT be present (app manages its own badge count)
        assert!(payload["aps"]["badge"].is_null());
        assert_eq!(payload["type"], "approval_request");
    }

    #[test]
    fn apns_silent_payload_structure() {
        let mut payload = serde_json::json!({
            "aps": {
                "content-available": 1,
            }
        });

        let data = HashMap::from([
            ("type".to_string(), "approval_decision".to_string()),
            ("request_id".to_string(), "req-456".to_string()),
        ]);

        if let Some(obj) = payload.as_object_mut() {
            for (k, v) in &data {
                obj.insert(k.clone(), serde_json::Value::String(v.clone()));
            }
        }

        assert_eq!(payload["aps"]["content-available"], 1);
        assert_eq!(payload["type"], "approval_decision");
        assert_eq!(payload["request_id"], "req-456");
        // Silent push should NOT have alert or badge
        assert!(payload["aps"]["alert"].is_null());
    }

    #[test]
    fn fcm_service_account_deserialization() {
        let json = r#"{"client_email":"test@project.iam.gserviceaccount.com","private_key":"-----BEGIN RSA PRIVATE KEY-----\nfake\n-----END RSA PRIVATE KEY-----\n"}"#;
        let sa: FcmServiceAccount = serde_json::from_str(json).expect("deserialize");
        assert_eq!(sa.client_email, "test@project.iam.gserviceaccount.com");
        assert!(sa.private_key.contains("RSA PRIVATE KEY"));
    }
}

#[cfg(test)]
mod group_mention_payload_tests {
    use super::*;
    #[test]
    fn group_mentions_have_no_approval_actions() {
        let mentions = HashMap::from([("type".into(), "group_mention".into())]);
        let payload = apns_alert_payload("Group", "Sender mentioned you", &mentions);
        assert!(payload["aps"].get("category").is_none());
        assert_eq!(payload["type"], "group_mention");
    }

    #[test]
    fn only_decidable_approval_requests_carry_approval_actions() {
        let decidable = HashMap::from([
            ("type".into(), "approval_request".into()),
            ("request_id".into(), "req-1".into()),
        ]);
        let payload = apns_alert_payload("Approval", "A service is requesting access", &decidable);
        assert_eq!(payload["aps"]["category"], "APPROVAL_REQUEST");
        assert_eq!(payload["request_id"], "req-1");

        let review_only = HashMap::from([
            ("type".into(), "approval_request".into()),
            ("decision_kind".into(), "execution_permission".into()),
            ("can_decide".into(), "false".into()),
        ]);
        assert!(
            apns_alert_payload("Approval", "Review in NyxID", &review_only)["aps"]
                .get("category")
                .is_none()
        );

        for kind in [
            "approval_decision",
            "machine_lifecycle",
            "trigger_event",
            "connection_expired",
            "channel_bot_failed",
            "chat_update",
        ] {
            let data = HashMap::from([("type".into(), kind.into())]);
            let payload = apns_alert_payload("Title", "Body", &data);
            assert!(
                payload["aps"].get("category").is_none(),
                "{kind} must not offer Approve/Deny"
            );
            assert_eq!(payload["aps"]["mutable-content"], 1);
        }
        assert!(
            apns_alert_payload("Title", "Body", &HashMap::new())["aps"]
                .get("category")
                .is_none()
        );
    }
}

#[cfg(test)]
mod guarded_push_cache_1955_tests {
    use super::*;

    #[tokio::test]
    async fn fcm_cache_hit_keeps_a_guard_and_expiry_reaches_the_signer() {
        let dummy = "nyx1955-dummy-fcm-cache";
        let auth = FcmAuth {
            service_account: FcmServiceAccount {
                client_email: "fixture@example.test".into(),
                private_key: "nyx1955-dummy-invalid-fcm-key".into(),
            },
            cached_token: RwLock::new(Some(CachedToken {
                access_token: dummy.to_owned().into(),
                expires_at: Instant::now() + std::time::Duration::from_secs(60),
            })),
        };
        let client = Client::new();
        let hit: zeroize::Zeroizing<String> = auth.get_access_token(&client).await.unwrap();
        assert_eq!(hit.as_str(), dummy);
        let double_checked: zeroize::Zeroizing<String> =
            auth.refresh_access_token(&client).await.unwrap();
        assert_eq!(double_checked.as_str(), dummy);
        assert!(!format!("{hit:?} {double_checked:?}").contains(dummy));
        auth.cached_token.write().await.as_mut().unwrap().expires_at =
            Instant::now() - std::time::Duration::from_secs(1);
        // The synthetic malformed key fails before any provider request.
        let error = auth.get_access_token(&client).await.unwrap_err();
        assert!(
            matches!(&error, AppError::Internal(message) if message.starts_with("Invalid FCM private key:"))
        );
        assert!(!format!("{error} {error:?}").contains("nyx1955-dummy-invalid-fcm-key"));
    }

    #[tokio::test]
    async fn apns_cache_refresh_keeps_guarded_tokens_and_the_fifty_minute_ttl() {
        let dummy = "nyx1955-dummy-apns-cache";
        let auth = ApnsAuth {
            encoding_key: crate::crypto::dpop::test_dpop_keypair().0,
            key_id: "fixture".into(),
            team_id: "fixture".into(),
            cached_token: RwLock::new(Some(CachedToken {
                access_token: dummy.to_owned().into(),
                expires_at: Instant::now() + std::time::Duration::from_secs(60),
            })),
        };
        let hit: zeroize::Zeroizing<String> = auth.get_token().await.unwrap();
        assert_eq!(hit.as_str(), dummy);
        let double_checked: zeroize::Zeroizing<String> = auth.refresh_token().await.unwrap();
        assert_eq!(double_checked.as_str(), dummy);
        assert!(!format!("{hit:?} {double_checked:?}").contains(dummy));
        auth.cached_token.write().await.as_mut().unwrap().expires_at =
            Instant::now() - std::time::Duration::from_secs(1);
        let before = Instant::now();
        let refreshed: zeroize::Zeroizing<String> = auth.get_token().await.unwrap();
        assert_ne!(refreshed.as_str(), dummy);
        let expiry = auth.cached_token.read().await.as_ref().unwrap().expires_at;
        let lifetime = std::time::Duration::from_secs(50 * 60);
        assert!(expiry >= before + lifetime);
        assert!(expiry <= Instant::now() + lifetime);
        let cached: zeroize::Zeroizing<String> = auth.get_token().await.unwrap();
        assert_eq!(cached.as_str(), refreshed.as_str());
        let header = jsonwebtoken::decode_header(&refreshed).unwrap();
        assert_eq!(header.alg, jsonwebtoken::Algorithm::ES256);
        assert_eq!(header.kid.as_deref(), Some("fixture"));
    }
}

#[cfg(test)]
crate::api_docs::secret_trait_tests::assert_not_impl!(FcmAuth, std::fmt::Debug);

#[cfg(test)]
crate::api_docs::secret_trait_tests::assert_not_impl!(FcmAuth, std::fmt::Display);

#[cfg(test)]
crate::api_docs::secret_trait_tests::assert_not_impl!(ApnsAuth, std::fmt::Debug);

#[cfg(test)]
crate::api_docs::secret_trait_tests::assert_not_impl!(ApnsAuth, std::fmt::Display);

#[cfg(test)]
crate::api_docs::secret_trait_tests::assert_not_impl!(CachedToken, std::fmt::Debug);

#[cfg(test)]
crate::api_docs::secret_trait_tests::assert_not_impl!(CachedToken, std::fmt::Display);
