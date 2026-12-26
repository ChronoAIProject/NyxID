use std::{sync::Arc, time::Duration};

use reqwest::{RequestBuilder, StatusCode, redirect::Policy};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use tokio::{sync::Semaphore, time::Instant};
use url::Url;

use crate::{Error, Secret, SettingsError, keys::Keys};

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

/// The way to one NyxID. Make one when the server starts and share it. A clone is cheap and shares
/// everything.
#[derive(Clone)]
pub struct NyxId(pub(crate) Arc<Inner>);

pub(crate) struct Inner {
    pub settings: Settings,
    pub aliases: Aliases,
    pub url: Url,
    pub keys: Keys,
    http: reqwest::Client,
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
        let url =
            Url::parse(settings.url.trim_end_matches('/')).map_err(|_| SettingsError::Address)?;
        let here = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        let safe = url.scheme() == "https" || (url.scheme() == "http" && here);
        let bare = url.username().is_empty() && url.password().is_none();
        if !safe
            || !bare
            || url.query().is_some()
            || url.fragment().is_some()
            || url.host().is_none()
        {
            return Err(SettingsError::Address);
        }
        let empty = [&settings.issuer, &settings.audience]
            .into_iter()
            .chain(&aliases.issuers)
            .chain(&aliases.audiences)
            .any(String::is_empty);
        if empty {
            return Err(SettingsError::Empty);
        }
        // An answer from anywhere else, by a redirect or a proxy in the environment, is not NyxID's.
        let http = reqwest::Client::builder()
            .timeout(QUESTION)
            .redirect(Policy::none())
            .no_proxy()
            .user_agent(concat!("nyxid-client/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| SettingsError::Http)?;
        let room = || Semaphore::new(QUESTIONS_AT_ONCE);
        Ok(Self(Arc::new(Inner {
            settings,
            aliases,
            url,
            keys: Keys::default(),
            http,
            agent_keys: room(),
            sign_ins: room(),
            others: room(),
        })))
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
    /// An address at NyxID. `path` starts with a slash.
    pub fn address(&self, path: &str) -> String {
        format!("{}{path}", self.url.as_str().trim_end_matches('/'))
    }

    pub fn get(&self, path: &str) -> RequestBuilder {
        self.http.get(self.address(path))
    }

    pub fn post(&self, path: &str) -> RequestBuilder {
        self.http.post(self.address(path))
    }

    pub fn post_form(&self, path: &str, fields: &[(&str, &str)]) -> Result<RequestBuilder, Error> {
        let body = serde_urlencoded::to_string(fields).map_err(|_| Error::Misconfigured)?;
        Ok(self
            .post(path)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body))
    }

    /// Sends one question and reads the answer. It never asks twice, because some questions count only
    /// once.
    pub async fn ask(
        &self,
        about: About,
        request: RequestBuilder,
    ) -> Result<(StatusCode, Vec<u8>), Error> {
        let room = match about {
            About::PublicKeys => None,
            About::AgentKey => Some(&self.agent_keys),
            About::SignIn => Some(&self.sign_ins),
            About::Other => Some(&self.others),
        };
        let end = Instant::now() + QUESTION;
        let _room = match room {
            Some(room) => match tokio::time::timeout(WAIT, room.acquire()).await {
                Ok(Ok(room)) => Some(room),
                // Nobody closes it, so only the wait can end without room.
                _ => return Err(Error::Busy),
            },
            None => None,
        };
        let question = async {
            let mut response = request.send().await.map_err(|_| Error::Unavailable)?;
            let mut body = Vec::new();
            while let Some(part) = response.chunk().await.map_err(|_| Error::Unavailable)? {
                if body.len() + part.len() > LONGEST_ANSWER {
                    return Err(Error::Unavailable);
                }
                body.extend_from_slice(&part);
            }
            Ok((response.status(), body))
        };
        // The wait for room counts too.
        tokio::time::timeout_at(end, question)
            .await
            .unwrap_or(Err(Error::Unavailable))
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
