use std::{collections::HashMap, sync::Arc, time::Duration};

use http::{Request, StatusCode, header};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use tokio::{sync::Semaphore, time::Instant};
use url::Url;

use crate::{
    Error, Secret, SettingsError, Transport, TransportError, keys::Keys,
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

/// Where NyxID is and how its tokens name it.
#[derive(Clone, Debug)]
pub struct Settings {
    /// The address of NyxID's API, such as `https://nyx-api.example.com`.
    pub url: String,
    /// `iss` of its tokens.
    pub issuer: String,
    /// `aud` of its access tokens.
    pub audience: String,
}

impl Settings {
    /// For a NyxID that names its own address as issuer and audience, as it does by default.
    pub fn at(url: impl Into<String>) -> Self {
        let url = url.into();
        let url = url.trim_end_matches('/').to_owned();
        Self {
            issuer: url.clone(),
            audience: url.clone(),
            url,
        }
    }
}

/// More names of the same NyxID, beside those in [`Settings`]. A NyxID that moves to another address
/// uses both for a while, so an app that has moved sends tokens with other names than one that has not.
///
/// The same keys sign all of them. Never list another NyxID here, because its people and agents have
/// ids of their own.
#[derive(Clone, Debug, Default)]
pub struct Aliases {
    /// Each is an `iss` that counts too.
    pub issuers: Vec<String>,
    /// Each is an `aud` of access tokens that counts too, whichever issuer the token names.
    pub audiences: Vec<String>,
}

/// An OAuth client of your server in NyxID.
#[derive(Clone, Debug)]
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

/// An address that can differ from its usual path under [`Settings::url`].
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

/// Optional settings for [`NyxId::builder`].
pub struct Builder {
    settings: Settings,
    aliases: Aliases,
    endpoints: HashMap<Endpoint, String>,
    transport: Option<Box<dyn Transport>>,
    grant_timeout: Option<Duration>,
}

impl Builder {
    /// Accept other names of the same NyxID.
    pub fn aliases(mut self, aliases: Aliases) -> Self {
        self.aliases = aliases;
        self
    }

    /// Set a full address from trusted configuration. The same rules apply as to [`Settings::url`].
    pub fn endpoint(mut self, endpoint: Endpoint, address: impl Into<String>) -> Self {
        self.endpoints.insert(endpoint, address.into());
        self
    }

    /// Send all requests through this transport. Required without the `reqwest` feature.
    pub fn transport(mut self, transport: impl Transport + 'static) -> Self {
        self.transport = Some(Box::new(transport));
        self
    }

    /// Time allowed for each sign-in or refresh token exchange, including the wait for room.
    /// The default is five seconds. Use `None` to leave the deadline to the transport.
    /// The two-second queue limit and the separate deadline for public keys stay in effect.
    pub fn grant_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.grant_timeout = timeout;
        self
    }

    /// Check all settings without contacting NyxID.
    pub fn build(self) -> Result<NyxId, SettingsError> {
        let Self {
            settings,
            aliases,
            mut endpoints,
            transport,
            grant_timeout,
        } = self;
        let url = address(settings.url.trim_end_matches('/'))?;
        for value in endpoints.values_mut() {
            *value = address(value)?.into();
        }
        let empty = [&settings.issuer, &settings.audience]
            .into_iter()
            .chain(&aliases.issuers)
            .chain(&aliases.audiences)
            .any(String::is_empty);
        if empty {
            return Err(SettingsError::Empty);
        }
        let room = || Semaphore::new(QUESTIONS_AT_ONCE);
        Ok(NyxId(Arc::new(Inner {
            settings,
            aliases,
            url,
            endpoints,
            keys: Keys::default(),
            transport: match transport {
                Some(transport) => transport,
                None => default_transport()?,
            },
            grant_timeout,
            agent_keys: room(),
            sign_ins: room(),
            others: room(),
        })))
    }
}

fn address(text: &str) -> Result<Url, SettingsError> {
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
    pub settings: Settings,
    pub aliases: Aliases,
    url: Url,
    endpoints: HashMap<Endpoint, String>,
    pub keys: Keys,
    transport: Box<dyn Transport>,
    grant_timeout: Option<Duration>,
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
    Refresh,
    Other,
}

impl std::fmt::Debug for NyxId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NyxId")
            .field("settings", &self.0.settings)
            .field("aliases", &self.0.aliases)
            .finish_non_exhaustive()
    }
}

impl NyxId {
    /// Checks the settings. It asks NyxID nothing.
    pub fn new(settings: Settings) -> Result<Self, SettingsError> {
        Self::with_aliases(settings, Aliases::default())
    }

    /// The same for a NyxID that has more than one name.
    pub fn with_aliases(settings: Settings, aliases: Aliases) -> Result<Self, SettingsError> {
        Self::builder(settings).aliases(aliases).build()
    }

    /// Choose a transport, endpoint addresses or additional names for this NyxID.
    pub fn builder(settings: Settings) -> Builder {
        Builder {
            settings,
            aliases: Aliases::default(),
            endpoints: HashMap::new(),
            transport: None,
            grant_timeout: Some(QUESTION),
        }
    }

    /// The settings that it was made with.
    pub fn settings(&self) -> &Settings {
        &self.0.settings
    }

    /// Asks for NyxID's public keys again before the next check. Call it when
    /// [`Change::SigningKeysChanged`](crate::events::Change::SigningKeysChanged) arrives.
    pub fn forget_keys(&self) {
        self.0.keys.forget();
    }
}

impl Inner {
    pub fn address(&self, endpoint: Endpoint) -> String {
        self.endpoints.get(&endpoint).cloned().unwrap_or_else(|| {
            format!(
                "{}{}",
                self.url.as_str().trim_end_matches('/'),
                endpoint.path()
            )
        })
    }

    pub fn post_form(
        &self,
        endpoint: Endpoint,
        fields: &[(&str, &str)],
    ) -> Result<Request<Vec<u8>>, Error> {
        let body = serde_urlencoded::to_string(fields).map_err(|_| Error::Misconfigured)?;
        Request::post(self.address(endpoint))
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
        let room = match about {
            About::PublicKeys => None,
            About::AgentKey => Some(&self.agent_keys),
            About::SignIn => Some(&self.sign_ins),
            About::Refresh | About::Other => Some(&self.others),
        };
        let timeout = match about {
            About::SignIn | About::Refresh => self.grant_timeout,
            _ => Some(QUESTION),
        };
        let start = Instant::now();
        let _room = match room {
            Some(room) => {
                let wait = timeout.unwrap_or(WAIT).min(WAIT);
                Some(
                    tokio::time::timeout(wait, room.acquire())
                        .await
                        .map_err(|_| Error::Busy)?
                        .map_err(|_| Error::Busy)?,
                )
            }
            None => None,
        };
        let send = self.transport.send(request, LONGEST_ANSWER);
        let response = match timeout {
            Some(limit) => tokio::time::timeout(limit.saturating_sub(start.elapsed()), send)
                .await
                .map_err(|_| Error::Unavailable)?,
            None => send.await,
        }
        .map_err(|error| match error {
            TransportError::NotSent => Error::NotSent,
            TransportError::Unknown => Error::Unavailable,
        })?;
        let status = response.status();
        if response.body().len() > LONGEST_ANSWER
            || status.is_redirection()
            || matches!(status.as_u16(), 408 | 425 | 429 | 500..)
        {
            return Err(Error::Unavailable);
        }
        Ok((status, response.into_body()))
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
pub(crate) fn read<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(body).map_err(|_| Error::Unavailable)
}
