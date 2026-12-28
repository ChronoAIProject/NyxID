//! Manage NyxID resources with credentials from `nyxid-client`.
//!
//! Supply a [Transport] and a [Credential] to [Client::new]. Every call sends at most
//! once. Keep the same [IdempotencyKey] and inputs for one logical creation.
//! Check [Error::outcome_unknown] before deciding how to recover from a lost answer.

#![doc = include_str!("../README.md")]

use http::{HeaderValue, Method, Request, Response, StatusCode, header};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{fmt, sync::Arc, time::Duration};
use url::Url;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use nyxid_client::on_page;
pub use nyxid_client::{NoAnswer, ResponseFuture, Secret, Transport};

mod error;
pub use error::{CreationConflict, Error, Refusal};

macro_rules! redact {
    ($name:ident) => {
        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct(stringify!($name)).finish_non_exhaustive()
            }
        }
    };
}
// Fields are named directly after the wire contract. Each generated operation
// documents its callers and the conditions that govern access.
#[allow(missing_docs)]
mod wire;
pub use wire::*;

/// Authentication for one caller. Never put a credential in the address.
#[derive(Clone, Debug)]
pub enum Credential {
    /// An account, app or service account access token, or a bound reply token.
    Bearer(Secret),
    /// An Agent Key sent as `X-API-Key`.
    ApiKey(Secret),
    /// No authentication header. Use a cookie-free transport for anonymous previews.
    Anonymous,
}

/// Arbitrary JSON marked secret by the server. Debug output omits the payload.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretJson(Value);
redact!(SecretJson);

impl SecretJson {
    /// Borrow the value when the caller has a reason to inspect it.
    pub fn expose(&self) -> &Value {
        &self.0
    }
}

impl From<Value> for SecretJson {
    fn from(value: Value) -> Self {
        Self(value)
    }
}

/// One caller-generated key per logical creation. Keep it across process restarts.
#[derive(Clone, Debug)]
pub struct IdempotencyKey(Secret);

impl IdempotencyKey {
    /// Validate a unique value such as a fresh random UUID.
    pub fn new(value: impl Into<Secret>) -> Result<Self, Error> {
        let value = value.into();
        let bytes = value.expose().as_bytes();
        if !(1..=128).contains(&bytes.len()) || !bytes.iter().all(u8::is_ascii_graphic) {
            return Err(Error::Request);
        }
        Ok(Self(value))
    }
}

/// A successful call, including the original HTTP status.
pub struct Reply<T> {
    /// Distinguishes, for example, a newly registered bot from a reused one.
    pub status: StatusCode,
    /// The decoded JSON, attachment or empty success value.
    pub body: T,
}

impl<T> fmt::Debug for Reply<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reply")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// A bounded binary response.
pub struct Attachment {
    /// Media type as sent by the server.
    pub content_type: Option<String>,
    /// Raw content, including non-UTF-8 data.
    pub bytes: Vec<u8>,
}
redact!(Attachment);

/// A cheap handle for one caller. Clones share the transport.
#[derive(Clone)]
pub struct Client {
    base: Url,
    transport: Arc<dyn Transport>,
    credential: Credential,
    timeout: Duration,
    limit: usize,
}
redact!(Client);

impl Client {
    /// Use the NyxID server root, including any deployment prefix. HTTPS is
    /// required outside loopback. Defaults to 30 seconds and 20 MiB per response.
    pub fn new(
        root: &str,
        transport: impl Transport + 'static,
        credential: Credential,
    ) -> Result<Self, Error> {
        let base = Url::parse(root).map_err(|_| Error::Request)?;
        let local = matches!(base.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        if !(base.scheme() == "https" || base.scheme() == "http" && local)
            || base.host().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(Error::Request);
        }
        Ok(Self {
            base,
            transport: Arc::new(transport),
            credential,
            timeout: Duration::from_secs(30),
            limit: 20 * 1024 * 1024,
        })
    }

    /// Use a new token after refresh, keeping the other settings.
    #[must_use]
    pub fn with_credential(mut self, credential: Credential) -> Self {
        self.credential = credential;
        self
    }

    /// Bound one request including reading its entire response.
    #[must_use]
    pub fn with_limits(mut self, timeout: Duration, response_bytes: usize) -> Self {
        self.timeout = timeout;
        self.limit = response_bytes;
        self
    }

    fn request(&self, method: Method, segments: &[&str]) -> Result<Call<'_>, Error> {
        let mut url = self.base.clone();
        {
            let mut path = url.path_segments_mut().map_err(|_| Error::Request)?;
            path.pop_if_empty().extend(["api", "v1"]);
            for &segment in segments {
                if matches!(segment, "" | "." | "..") || segment.chars().any(char::is_control) {
                    return Err(Error::Request);
                }
                path.push(segment);
            }
        }
        let mut request = Request::new(Vec::new());
        *request.method_mut() = method;
        let mut call = Call {
            client: self,
            url,
            request,
        };
        match &self.credential {
            Credential::Bearer(token) => {
                check_token(token)?;
                call.sensitive(header::AUTHORIZATION, &format!("Bearer {}", token.expose()))?;
            }
            Credential::ApiKey(token) => {
                check_token(token)?;
                call.sensitive("x-api-key", token.expose())?;
            }
            Credential::Anonymous => {}
        }
        Ok(call)
    }

    /// Read an OpenAI-compatible provider's model list through the service proxy.
    /// Use an Agent Key or access token with proxy scope and access to that service.
    /// The provider owns this response shape.
    pub async fn models(&self, slug: &str) -> Result<Reply<Models>, Error> {
        self.request(Method::GET, &["proxy", "s", slug, "models"])?
            .send(&[200])
            .await?
            .json()
    }
}

fn check_token(token: &Secret) -> Result<(), Error> {
    if token.expose().is_empty() || !token.expose().as_bytes().iter().all(u8::is_ascii_graphic) {
        return Err(Error::Request);
    }
    Ok(())
}

/// OpenAI-compatible model discovery result.
#[derive(Deserialize)]
pub struct Models {
    /// Models available on this service.
    pub data: Vec<Model>,
}
redact!(Models);

/// A provider model identifier.
#[derive(Deserialize)]
pub struct Model {
    /// Use this identifier with the same provider.
    pub id: String,
}
redact!(Model);

struct Call<'a> {
    client: &'a Client,
    url: Url,
    request: Request<Vec<u8>>,
}

impl Call<'_> {
    fn binary(mut self) -> Self {
        self.request
            .headers_mut()
            .insert(header::ACCEPT, HeaderValue::from_static("*/*"));
        self
    }

    fn sensitive(&mut self, name: impl header::IntoHeaderName, value: &str) -> Result<(), Error> {
        let mut value = HeaderValue::from_str(value).map_err(|_| Error::Request)?;
        value.set_sensitive(true);
        self.request.headers_mut().insert(name, value);
        Ok(())
    }

    fn key(mut self, key: &IdempotencyKey) -> Result<Self, Error> {
        self.sensitive("idempotency-key", key.0.expose())?;
        Ok(self)
    }

    fn query(mut self, query: &impl Serialize) -> Result<Self, Error> {
        let query = serde_urlencoded::to_string(query).map_err(|_| Error::Request)?;
        if !query.is_empty() {
            self.url.set_query(Some(&query));
        }
        Ok(self)
    }

    fn body(mut self, body: &impl Serialize) -> Result<Self, Error> {
        *self.request.body_mut() = serde_json::to_vec(body).map_err(|_| Error::Request)?;
        self.request.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        Ok(self)
    }

    async fn send(mut self, expected: &[u16]) -> Result<Received, Error> {
        *self.request.uri_mut() = self.url.as_str().parse().map_err(|_| Error::Request)?;
        self.request
            .headers_mut()
            .entry(header::ACCEPT)
            .or_insert(HeaderValue::from_static("application/json"));
        let limit = self.client.limit;
        if self.client.timeout.is_zero() {
            return Err(Error::Request);
        }
        let work = self.client.transport.send(self.request, limit);
        let response = timed(self.client.timeout, work).await?;
        let status = response.status();
        if response.body().len() > limit {
            return Err(NoAnswer::Status(status).into());
        }
        if !status.is_success() {
            return Err(Error::refused(status, response.body()));
        }
        if !expected.contains(&status.as_u16()) {
            return Err(NoAnswer::Status(status).into());
        }
        Ok(Received(response))
    }
}

struct Received(Response<Vec<u8>>);
impl Received {
    fn reply<T>(&self, body: T) -> Reply<T> {
        Reply {
            status: self.0.status(),
            body,
        }
    }
    fn json<T: DeserializeOwned>(self) -> Result<Reply<T>, Error> {
        let value =
            serde_json::from_slice(self.0.body()).map_err(|_| NoAnswer::Status(self.0.status()))?;
        Ok(self.reply(value))
    }
    fn optional<T: DeserializeOwned>(self) -> Result<Reply<Option<T>>, Error> {
        if self.0.status() == StatusCode::NO_CONTENT {
            return Ok(self.reply(None));
        }
        self.json().map(|reply| Reply {
            status: reply.status,
            body: Some(reply.body),
        })
    }
    fn empty(self) -> Result<Reply<()>, Error> {
        if !self.0.body().is_empty() {
            return Err(NoAnswer::Status(self.0.status()).into());
        }
        Ok(self.reply(()))
    }
    fn attachment(self) -> Result<Reply<Attachment>, Error> {
        let content_type = self
            .0
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .map(str::to_owned);
        Ok(Reply {
            status: self.0.status(),
            body: Attachment {
                content_type,
                bytes: self.0.into_body(),
            },
        })
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
async fn timed(limit: Duration, work: ResponseFuture<'_>) -> Result<Response<Vec<u8>>, NoAnswer> {
    tokio::time::timeout(limit, work)
        .await
        .map_err(|_| NoAnswer::TooSlow)?
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn timed(limit: Duration, work: ResponseFuture<'_>) -> Result<Response<Vec<u8>>, NoAnswer> {
    use futures_util::future::{Either, select};
    use gloo_timers::future::TimeoutFuture;
    let timer = on_page(async move {
        let mut left = limit.as_nanos().div_ceil(1_000_000);
        while left > 0 {
            let part = left.min(i32::MAX as u128);
            TimeoutFuture::new(part as u32).await;
            left -= part;
        }
        Err(NoAnswer::TooSlow)
    });
    match select(work, timer).await {
        Either::Left((result, _)) | Either::Right((result, _)) => result,
    }
}

// Serde otherwise collapses absent and explicit null. Use the outer Option
// only for absence, and require presence even for nullable required fields.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn required<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    T::deserialize(d)
}

fn absent<T>(field: &Option<T>) -> bool {
    field.is_none()
}
