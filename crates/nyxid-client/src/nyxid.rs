use std::{collections::HashMap, sync::Arc, time::Duration};

use http::{HeaderValue, Request, StatusCode, header};
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::Value;
use tokio::sync::Semaphore;
use url::Url;

use crate::{
    Error, NoAnswer, Secret, SettingsError, Transport,
    keys::{Keys, Need},
    platform::{self, Instant},
    transport::default_transport,
};

/// How long one question to NyxID may take in all.
const QUESTION: Duration = Duration::from_secs(5);
/// How much of that it may wait for room. A question that waits longer would be sent with too little time
/// left. In a crowd that lasts, it would be so for every question, and none would get an answer.
const WAIT: Duration = Duration::from_secs(2);
/// How many questions of one kind run at once.
const QUESTIONS_AT_ONCE: usize = 32;
/// No answer of NyxID is close to this size.
const LONGEST_ANSWER: usize = 1024 * 1024;

/// An OAuth client of your server in NyxID.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Client {
    /// Its id.
    pub id: String,
    /// None for a public client. Only a confidential one can ask about tokens and organizations.
    pub secret: Option<Secret>,
}

impl Client {
    /// A client with a secret.
    pub fn confidential(id: impl Into<String>, secret: impl Into<Secret>) -> Self {
        Self {
            id: id.into(),
            secret: Some(secret.into()),
        }
    }

    /// A client without a secret.
    pub fn public(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            secret: None,
        }
    }

    pub(crate) fn fields(&self) -> Vec<(&str, &str)> {
        let secret = self
            .secret
            .as_ref()
            .map(|secret| ("client_secret", secret.expose()));
        [("client_id", self.id.as_str())]
            .into_iter()
            .chain(secret)
            .collect()
    }
}

/// Your server's entry in NyxID's catalog of services.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    /// The id of the entry.
    pub id: String,
    /// The audience that the entry sets for identity tokens. If it sets none, the address of the
    /// service.
    pub audience: String,
}

/// An address that can differ from its usual path under the address of NyxID.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
#[non_exhaustive]
pub enum Endpoint {
    /// Where to send the browser.
    Authorization,
    /// Sign-in and refresh.
    Token,
    /// The signing keys (JWKS).
    PublicKeys,
    /// End a refresh token.
    Revocation,
    /// Ask about access tokens and agent keys.
    Introspection,
    /// Check client credentials, memberships and accounts.
    Memberships,
    /// Read the profile of a signed-in person.
    UserInfo,
}

impl Endpoint {
    fn path(self) -> &'static str {
        match self {
            Self::Authorization => "/oauth/authorize",
            Self::Token => "/oauth/token",
            Self::PublicKeys => "/.well-known/jwks.json",
            Self::Revocation => "/oauth/revoke",
            Self::Introspection => "/oauth/introspect",
            Self::Memberships => "/oauth/organization-memberships",
            Self::UserInfo => "/oauth/userinfo",
        }
    }
}

/// What differs from the usual. [`NyxId::builder`] makes one.
#[must_use = "call `build`"]
pub struct Builder {
    url: String,
    issuers: Vec<String>,
    audiences: Vec<String>,
    endpoints: HashMap<Endpoint, String>,
    transport: Option<Box<dyn Transport>>,
    question_timeout: Duration,
    // No override inherits the question timeout. An explicit None leaves it to the transport.
    grant_timeout: Option<Option<Duration>>,
    key_cache_lifetime: Duration,
    product: Option<(String, String)>,
}

impl Builder {
    /// Every name that this NyxID has as `iss` in its tokens. Without a call, that is its address. A
    /// NyxID that moves to another address has two for a while, and the same keys sign for both.
    ///
    /// Never list another NyxID, because its people and agents have ids of their own.
    pub fn issuers<I: Into<String>>(mut self, all: impl IntoIterator<Item = I>) -> Self {
        self.issuers = all.into_iter().map(Into::into).collect();
        self
    }

    /// Every name that this NyxID has as `aud` in its access tokens. Without a call, that is its
    /// address. Each one counts with each issuer.
    pub fn audiences<I: Into<String>>(mut self, all: impl IntoIterator<Item = I>) -> Self {
        self.audiences = all.into_iter().map(Into::into).collect();
        self
    }

    /// Names your product to NyxID, as in `user-agent: my-app/1.0 nyxid-client/0.6.0`. Whoever runs
    /// NyxID then sees in its logs who asks. Give no more than a name and a version, and nothing about a
    /// person or a computer. In a web page the browser sets its own user agent.
    pub fn product(mut self, name: impl Into<String>, version: impl Into<String>) -> Self {
        self.product = Some((name.into(), version.into()));
        self
    }

    /// Set a full address from trusted configuration. The same rules apply as to the address of NyxID.
    pub fn endpoint(mut self, endpoint: Endpoint, address: impl Into<String>) -> Self {
        self.endpoints.insert(endpoint, address.into());
        self
    }

    /// Send all requests through this transport. Required without the `reqwest` feature.
    pub fn transport(mut self, transport: impl Transport + 'static) -> Self {
        self.transport = Some(Box::new(transport));
        self
    }

    /// Deadline for each request, including the wait for room and the entire response body.
    /// Applies to public keys too. Defaults to five seconds.
    pub fn question_timeout(mut self, timeout: Duration) -> Self {
        self.question_timeout = timeout;
        self
    }

    /// How long to reuse public keys. Defaults to 60 seconds. Choose five seconds to five minutes.
    pub fn key_cache_lifetime(mut self, lifetime: Duration) -> Self {
        self.key_cache_lifetime = lifetime;
        self
    }

    /// Override [the deadline](Self::question_timeout) for sign-in and refresh token exchanges.
    /// Use `None` to leave their deadline to the transport.
    /// The two-second queue limit and the separate deadline for public keys stay in effect.
    pub fn grant_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.grant_timeout = Some(timeout);
        self
    }

    /// Check all settings without contacting NyxID.
    pub fn build(self) -> Result<NyxId, SettingsError> {
        let url = address(self.url.trim_end_matches('/'))?;
        let endpoints = self.endpoints.into_iter();
        let endpoints = endpoints
            .map(|(endpoint, text)| Ok((endpoint, address(&text)?)))
            .collect::<Result<_, SettingsError>>()?;
        for names in [&self.issuers, &self.audiences] {
            if names.is_empty() || names.iter().any(String::is_empty) {
                return Err(SettingsError::Empty);
            }
        }
        if !(Duration::from_secs(5)..=Duration::from_secs(300)).contains(&self.key_cache_lifetime) {
            return Err(SettingsError::KeyCacheLifetime);
        }
        let room = || Semaphore::new(QUESTIONS_AT_ONCE);
        Ok(NyxId(Arc::new(Inner {
            url,
            issuers: self.issuers,
            audiences: self.audiences,
            endpoints,
            user_agent: user_agent(self.product)?,
            keys: Keys::default(),
            transport: match self.transport {
                Some(transport) => transport,
                None => default_transport()?,
            },
            question_timeout: self.question_timeout,
            grant_timeout: self.grant_timeout.unwrap_or(Some(self.question_timeout)),
            key_cache_lifetime: self.key_cache_lifetime,
            agent_keys: room(),
            sign_ins: room(),
            others: room(),
        })))
    }
}

fn user_agent(product: Option<(String, String)>) -> Result<HeaderValue, SettingsError> {
    let mut text = concat!("nyxid-client/", env!("CARGO_PKG_VERSION")).to_owned();
    if let Some((name, version)) = product {
        // What HTTP calls a token. So nobody can add a header or another product.
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte);
        if [&name, &version]
            .iter()
            .any(|word| word.is_empty() || !word.bytes().all(plain))
        {
            return Err(SettingsError::Product);
        }
        text = format!("{name}/{version} {text}");
    }
    HeaderValue::try_from(text).map_err(|_| SettingsError::Product)
}

pub(crate) fn address(text: &str) -> Result<Url, SettingsError> {
    let url = Url::parse(text).map_err(|_| SettingsError::Address)?;
    let here = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    let safe = url.scheme() == "https" || (url.scheme() == "http" && here);
    let bare = url.username().is_empty() && url.password().is_none();
    if !safe || !bare || url.query().is_some() || url.fragment().is_some() || url.host().is_none() {
        return Err(SettingsError::Address);
    }
    Ok(url)
}

/// The way to one NyxID. Make one when the server starts and share it. A clone is cheap and shares
/// everything.
#[derive(Clone)]
pub struct NyxId(pub(crate) Arc<Inner>);

pub(crate) struct Inner {
    url: Url,
    pub issuers: Vec<String>,
    pub audiences: Vec<String>,
    endpoints: HashMap<Endpoint, Url>,
    user_agent: HeaderValue,
    pub keys: Keys,
    pub(crate) transport: Box<dyn Transport>,
    question_timeout: Duration,
    grant_timeout: Option<Duration>,
    pub key_cache_lifetime: Duration,
    agent_keys: Semaphore,
    sign_ins: Semaphore,
    others: Semaphore,
}

/// What a question is about. A stranger can send any number of made-up agent keys and sign-ins, so
/// these have room of their own and never delay the people who are signed in.
#[derive(Clone, Copy)]
pub(crate) enum About {
    /// NyxID's public keys. [`Keys`] asks for them once at a time, so they need no limit.
    PublicKeys,
    AgentKey,
    SignIn,
    #[cfg(feature = "device-sign-in")]
    Poll,
    Refresh,
    Other,
}

impl std::fmt::Debug for NyxId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NyxId")
            .field("url", &self.0.url.as_str())
            .field("issuers", &self.0.issuers)
            .field("audiences", &self.0.audiences)
            .finish_non_exhaustive()
    }
}

impl NyxId {
    /// For the NyxID at this address, such as `https://nyx-api.example.com`, with everything as usual. It
    /// asks NyxID nothing.
    pub fn new(url: impl Into<String>) -> Result<Self, SettingsError> {
        Self::builder(url).build()
    }

    /// For a NyxID with more than one name, or with a transport, addresses or a deadline of your own.
    pub fn builder(url: impl Into<String>) -> Builder {
        let url = url.into();
        let name = url.trim_end_matches('/').to_owned();
        Builder {
            url,
            issuers: vec![name.clone()],
            audiences: vec![name],
            endpoints: HashMap::new(),
            transport: None,
            question_timeout: QUESTION,
            grant_timeout: None,
            key_cache_lifetime: Duration::from_secs(60),
            product: None,
        }
    }

    /// Asks for NyxID's public keys again before the next check. Call it when
    /// [`Change::SigningKeysChanged`](crate::events::Change::SigningKeysChanged) arrives.
    pub fn forget_keys(&self) {
        self.0.keys.forget();
    }

    /// Whether NyxID's public keys can be had, so that tokens can be checked. It asks NyxID, unless the
    /// keys came in the last 5 seconds. Call it when the server starts, or to see the end of an outage.
    pub async fn check_keys(&self) -> Result<(), Error> {
        self.0.keys.get(&self.0, Need::JustNow).await.map(drop)
    }
}

impl Inner {
    pub fn address(&self, endpoint: Endpoint) -> Url {
        self.endpoints
            .get(&endpoint)
            .cloned()
            .unwrap_or_else(|| self.under(endpoint.path()))
    }

    pub fn under(&self, path: &str) -> Url {
        let mut url = self.url.clone();
        let base = url.path().trim_end_matches('/').to_owned();
        url.set_path(&(base + path));
        url
    }

    pub fn post_form(
        &self,
        endpoint: Endpoint,
        fields: &[(&str, &str)],
    ) -> Result<Request<Vec<u8>>, Error> {
        let body = serde_urlencoded::to_string(fields).map_err(|_| Error::Misconfigured)?;
        Request::post(self.address(endpoint).as_str())
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body.into_bytes())
            .map_err(|_| Error::Misconfigured)
    }

    /// Sends one question and reads the answer. It never asks twice, because some questions count only
    /// once.
    pub async fn ask(
        &self,
        about: About,
        request: Request<Vec<u8>>,
    ) -> Result<(StatusCode, Vec<u8>), Error> {
        let response = self.send(about, request).await?;
        let status = response.status();
        if matches!(status.as_u16(), 408 | 425 | 429 | 500..) {
            return Err(NoAnswer::Status(status).into());
        }
        Ok((status, response.into_body()))
    }

    // A private poll must also see the reason for a 429 and the Retry-After header.
    pub async fn send(
        &self,
        about: About,
        mut request: Request<Vec<u8>>,
    ) -> Result<http::Response<Vec<u8>>, Error> {
        if !cfg!(all(target_arch = "wasm32", target_os = "unknown")) {
            request
                .headers_mut()
                .insert(header::USER_AGENT, self.user_agent.clone());
        }
        let room = match about {
            About::PublicKeys => None,
            About::AgentKey => Some(&self.agent_keys),
            About::SignIn => Some(&self.sign_ins),
            #[cfg(feature = "device-sign-in")]
            About::Poll => Some(&self.sign_ins),
            About::Refresh | About::Other => Some(&self.others),
        };
        let timeout = match about {
            About::SignIn | About::Refresh => self.grant_timeout,
            _ => Some(self.question_timeout),
        };
        let start = Instant::now();
        let _room = match room {
            Some(room) => {
                let wait = timeout.unwrap_or(WAIT).min(WAIT);
                Some(
                    platform::timeout(wait, room.acquire())
                        .await
                        .map_err(|_| Error::Busy)?
                        .map_err(|_| Error::Busy)?,
                )
            }
            None => None,
        };
        let send = self.transport.send(request, LONGEST_ANSWER);
        let response = match timeout {
            Some(limit) => platform::timeout(limit.saturating_sub(start.elapsed()), send)
                .await
                .map_err(|_| NoAnswer::TooSlow)?,
            None => send.await,
        }?;
        let status = response.status();
        if response.body().len() > LONGEST_ANSWER || status.is_redirection() {
            return Err(NoAnswer::Status(status).into());
        }
        Ok(response)
    }
}

/// Reads a name. It is for people to read and decides nothing, so one that is no text is only absent.
pub(crate) fn name<'de, D: Deserializer<'de>>(from: D) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(from)? {
        Value::String(name) => Some(name),
        _ => None,
    })
}

/// Reads an answer. One that cannot be read is no answer.
pub(crate) fn read<T: DeserializeOwned>(status: StatusCode, body: &[u8]) -> Result<T, NoAnswer> {
    serde_json::from_slice(body).map_err(|_| NoAnswer::Status(status))
}
