//! Sign in with a code or QR. Enable the `device-sign-in` feature.
//!
//! [Request a device sign-in](NyxId::request_device) to let the person choose the grant.
//! [Request an Agent Key](NyxId::request_agent_key) if full account access is unacceptable.
//! Neither exchange opens a browser, approves anything or stores credentials.

mod pending;
mod reply;

use std::time::Duration;

use http::{HeaderValue, Method, Request, StatusCode, header};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    NoAnswer, NyxId, Secret,
    nyxid::{About, read},
};

pub use pending::Pending;
pub use reply::{DeviceError, Refusal};

/// Details that help a person recognize a request. Omit what you do not need.
#[derive(Default, Serialize)]
#[non_exhaustive]
pub struct Requester<'a> {
    /// A local profile name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_profile: Option<&'a str>,
    /// A short name for this device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_label: Option<&'a str>,
    /// The application making the request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_app: Option<&'a str>,
    /// The device's operating system.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_platform: Option<&'a str>,
}

/// The access the person chose. Keep the two kinds of sign-in separate.
#[derive(Debug)]
pub enum Grant {
    /// An account signed in to NyxID.
    Account(AccountSession),
    /// A restricted child credential.
    AgentKey(AgentCredential),
}

/// A pair of first-party tokens. Save both together before any other work.
#[derive(Debug, Deserialize)]
#[non_exhaustive]
pub struct AccountSession {
    /// The bearer for account calls, including logout.
    #[serde(rename = "access_token", deserialize_with = "reply::token")]
    pub access: Secret,
    /// Use only with [NyxId::refresh_account].
    #[serde(rename = "refresh_token", deserialize_with = "reply::token")]
    pub refresh: Secret,
    /// Lifetime of the access token.
    #[serde(deserialize_with = "reply::duration")]
    pub expires_in: Duration,
}

/// A child of an Agent Key. It cannot refresh or authorize a new sign-in.
#[derive(Debug, Deserialize)]
#[non_exhaustive]
pub struct AgentCredential {
    /// Store this like a password.
    #[serde(deserialize_with = "reply::credential")]
    pub credential: Secret,
    /// What the credential belongs to.
    #[serde(flatten)]
    pub info: Box<AgentKeyInfo>,
}

/// Metadata returned at delivery and by [NyxId::agent_key_self].
#[derive(Deserialize)]
#[non_exhaustive]
pub struct AgentKeyInfo {
    /// The child credential's id.
    pub credential_id: String,
    /// The child's RFC 3339 expiry. Older children may have none.
    pub credential_expires_at: Option<String>,
    /// Name of the login.
    pub label: String,
    /// The parent key, whose live permissions govern every request.
    pub api_key: KeySummary,
}

/// A snapshot for display. NyxID checks the live parent on each use.
#[derive(Deserialize)]
#[non_exhaustive]
pub struct KeySummary {
    /// Parent key id.
    pub id: String,
    /// Display name of the parent key.
    pub name: String,
    /// Kind of owner, such as a user or organization.
    pub owner_type: String,
    /// The owner's id.
    pub owner_id: String,
    /// The owner's display name.
    pub owner_name: String,
    /// Space-separated NyxID scopes.
    pub scopes: String,
    /// Whether all services are in scope.
    pub allow_all_services: bool,
    /// Whether automatically connected services are also in scope.
    #[serde(default)]
    pub allow_auto_connected_services: bool,
    /// Explicit service grants.
    pub allowed_service_ids: Vec<String>,
    /// Whether all nodes are in scope.
    pub allow_all_nodes: bool,
    /// Explicit node grants.
    pub allowed_node_ids: Vec<String>,
    /// Parent expiry in RFC 3339, if any.
    pub expires_at: Option<String>,
    /// Per-second request limit, when set.
    pub rate_limit_per_second: Option<u32>,
    /// Burst allowance, when set.
    pub rate_limit_burst: Option<u32>,
    /// Platform attribution, when known.
    pub platform: Option<String>,
    /// Whether approval created the parent.
    #[serde(default)]
    pub created_now: bool,
}

/// State of the sign-in when NyxID read it.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Still awaiting a decision.
    Pending,
    /// Approved and waiting for collection.
    Approved,
    /// A person declined it.
    Denied,
    /// Too late to approve or collect.
    Expired,
    /// Already collected.
    Delivered,
}

/// Review details. Reported labels, software, addresses and locations are untrusted.
#[derive(Deserialize)]
#[non_exhaustive]
pub struct Preview {
    /// Whether NyxID offers a choice of account or Agent Key on its page.
    pub supports_grant_choice: bool,
    /// Current state. Only pending requests can be approved.
    pub status: Status,
    /// Time left when NyxID answered.
    pub seconds_remaining: u64,
    /// When the request began, in RFC 3339.
    pub initiated_at: String,
    /// When the request expires, in RFC 3339.
    pub expires_at: String,
    /// Requested local profile.
    pub requested_profile: Option<String>,
    /// Device label.
    pub client_label: Option<String>,
    /// Reported user agent.
    pub client_user_agent: Option<String>,
    /// Kind of client inferred by NyxID.
    pub client_kind: Option<String>,
    /// Reported application.
    pub client_app: Option<String>,
    /// Reported platform.
    pub client_platform: Option<String>,
    /// Reported device model.
    pub client_model: Option<String>,
    /// Reported form factor.
    pub client_form_factor: Option<String>,
    /// Reported locale.
    pub client_locale: Option<String>,
    /// Reported time zone.
    pub client_timezone: Option<String>,
    /// Whether the reported time zone fits the network location.
    pub client_timezone_matches_ip: Option<bool>,
    /// Initiating origin, if known.
    pub initiating_origin: Option<String>,
    /// NyxID's assessment of that origin.
    pub initiating_origin_status: String,
    /// Requester address.
    pub client_ip: Option<String>,
    /// How NyxID determined the address.
    pub client_ip_attribution: String,
    /// Country of that address, when available.
    pub client_country: Option<String>,
    /// City of that address, when available.
    pub client_city: Option<String>,
    /// Region of that address, when available.
    pub client_region: Option<String>,
    /// Whether the requester and viewer share an address.
    pub same_ip_as_viewer: Option<bool>,
    /// How the requester's network relates to the viewer's.
    pub network_relation: Option<String>,
}

// Never print free text supplied by the requester or the server.
impl std::fmt::Debug for Preview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Preview")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for AgentKeyInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentKeyInfo").finish_non_exhaustive()
    }
}

const SELF: &str = "/api/v1/auth/agent-key/self";

#[derive(Serialize)]
struct Code<'a> {
    user_code: &'a Secret,
}

#[derive(Deserialize)]
struct Decision {
    ok: bool,
}

impl NyxId {
    /// Exchange a code made by a person in NyxID. Send it again only after
    /// [DeviceError::never_sent] says it never went out.
    pub async fn redeem_login_code(
        &self,
        code: &Secret,
        requester: &Requester<'_>,
    ) -> Result<Grant, DeviceError> {
        #[derive(Serialize)]
        struct Redeem<'a> {
            code: &'a Secret,
            #[serde(flatten)]
            requester: &'a Requester<'a>,
        }
        let request = self.post(
            "/api/v1/auth/login-code/redeem",
            &Redeem { code, requester },
            None,
        )?;
        let body = self.answer(About::SignIn, request).await?;
        reply::grant(&body)
    }

    /// Read the calling child credential and its parent key.
    pub async fn agent_key_self(&self, credential: &Secret) -> Result<AgentKeyInfo, DeviceError> {
        let request = self.request(Method::GET, SELF, Some(credential), None)?;
        self.get_json(About::AgentKey, request).await
    }

    /// Revoke only the calling child credential. Other children and the parent stay active.
    pub async fn end_agent_key(&self, credential: &Secret) -> Result<(), DeviceError> {
        let request = self.request(Method::DELETE, SELF, Some(credential), None)?;
        self.decision(About::AgentKey, request).await
    }

    /// Read the request for review. This never approves a sign-in.
    pub async fn preview(&self, access: &Secret, code: &Secret) -> Result<Preview, DeviceError> {
        let request = self.post(
            "/api/v1/auth/device/preview",
            &Code { user_code: code },
            Some(access),
        )?;
        self.get_json(About::Other, request).await
    }

    /// Grant **full account access**. Call only after the person compared this code with
    /// the requesting device and explicitly approved. Use NyxID's page for restricted grants.
    pub async fn approve(
        &self,
        access: &Secret,
        compared_code: &Secret,
    ) -> Result<(), DeviceError> {
        let request = self.post(
            "/api/v1/auth/device/approve",
            &Code {
                user_code: compared_code,
            },
            Some(access),
        )?;
        self.decision(About::Other, request).await
    }

    /// Reject a device request with the person's first-party access token.
    pub async fn deny(&self, access: &Secret, code: &Secret) -> Result<(), DeviceError> {
        let request = self.post(
            "/api/v1/auth/device/deny",
            &Code { user_code: code },
            Some(access),
        )?;
        self.decision(About::Other, request).await
    }

    /// Rotate a first-party refresh token once. Save the returned pair immediately.
    /// Only [DeviceError::Refused] ends the session. On an outage retry within 120 seconds.
    pub async fn refresh_account(&self, refresh: &Secret) -> Result<AccountSession, DeviceError> {
        #[derive(Serialize)]
        struct Refresh<'a> {
            refresh_token: &'a Secret,
        }
        let request = self.post(
            "/api/v1/auth/refresh",
            &Refresh {
                refresh_token: refresh,
            },
            None,
        )?;
        self.get_json(About::Refresh, request).await
    }

    /// Revoke the session of this first-party access token. End the local session first.
    pub async fn logout_account(&self, access: &Secret) -> Result<(), DeviceError> {
        #[derive(Deserialize)]
        struct Logout {
            #[serde(rename = "message")]
            _message: String,
        }
        let request = self.request(Method::POST, "/api/v1/auth/logout", Some(access), None)?;
        self.get_json::<Logout>(About::Other, request)
            .await
            .map(drop)
    }

    async fn decision(&self, about: About, request: Request<Vec<u8>>) -> Result<(), DeviceError> {
        let answer: Decision = self.get_json(about, request).await?;
        if !answer.ok {
            return Err(NoAnswer::Status(StatusCode::OK).into());
        }
        Ok(())
    }

    fn post(
        &self,
        path: &str,
        body: &impl Serialize,
        bearer: Option<&Secret>,
    ) -> Result<Request<Vec<u8>>, DeviceError> {
        let bytes = serde_json::to_vec(body).map_err(|_| DeviceError::InvalidRequest)?;
        self.request(Method::POST, path, bearer, Some(bytes))
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        bearer: Option<&Secret>,
        body: Option<Vec<u8>>,
    ) -> Result<Request<Vec<u8>>, DeviceError> {
        let mut request = Request::builder()
            .method(method)
            .uri(self.0.under(path).as_str());
        if let Some(token) = bearer {
            if token.expose().is_empty() || token.expose().bytes().any(|b| !b.is_ascii_graphic()) {
                return Err(DeviceError::InvalidRequest);
            }
            let mut value = HeaderValue::try_from(format!("Bearer {}", token.expose()))
                .map_err(|_| DeviceError::InvalidRequest)?;
            value.set_sensitive(true);
            request = request.header(header::AUTHORIZATION, value);
        }
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        request
            .body(body.unwrap_or_default())
            .map_err(|_| DeviceError::InvalidRequest)
    }

    async fn get_json<T: DeserializeOwned>(
        &self,
        about: About,
        request: Request<Vec<u8>>,
    ) -> Result<T, DeviceError> {
        let body = self.answer(about, request).await?;
        Ok(read(StatusCode::OK, &body)?)
    }

    async fn answer(
        &self,
        about: About,
        request: Request<Vec<u8>>,
    ) -> Result<Vec<u8>, DeviceError> {
        let (status, body) = self.0.ask(about, request).await?;
        if status == StatusCode::OK {
            return Ok(body);
        }
        Err(reply::error(about, status, &body))
    }
}
