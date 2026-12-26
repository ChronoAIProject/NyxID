use std::{fs::File, io::Read, path::Path};

use guild_client::contract::{ids::RuntimeId, signing::Secret as SigningSecret};
use serde::Deserialize;
use url::Url;
use zeroize::Zeroizing;

use super::limits::MAX_CONFIG_BYTES;

const PATH: &str = "GUILD_CONFIG_PATH";

pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

pub struct Config {
    pub url: Url,
    pub runtime_id: String,
    pub runner_client_id: Option<String>,
    pub service_account_id: String,
    pub service_account_secret: Secret,
    pub(crate) capacity: tokio::sync::broadcast::Sender<String>,
    pub(super) wake: tokio::sync::broadcast::Sender<()>,
    pub(super) token: tokio::sync::Mutex<Option<super::directory::Token>>,
    pub(super) history_labels: super::owners::HistoryCache,
    pub signing_secrets: Vec<SigningSecret>,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GuildConfig([REDACTED])")
    }
}

// Preserve missing vs present (including null). Only the static field name
// can cross the loader's error boundary, never a serde or filesystem error.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    url: Field,
    runtime_id: Field,
    runner_client_id: Field,
    service_account_id: Field,
    service_account_secret: Field,
    signing_secret: Field,
    previous_signing_secret: Field,
}

#[derive(Default)]
enum Field {
    #[default]
    Missing,
    Invalid,
    Value(Zeroizing<String>),
}

impl<'de> Deserialize<'de> for Field {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let raw = <&serde_json::value::RawValue>::deserialize(de)?;
        Ok(serde_json::from_str(raw.get()).map_or(Self::Invalid, Self::Value))
    }
}

impl Field {
    fn signing_key(self, name: &'static str) -> Result<SigningSecret, &'static str> {
        let Self::Value(value) = self else {
            return Err(name);
        };
        SigningSecret::parse(&value).map_err(|_| name)
    }

    fn required(
        self,
        name: &'static str,
        valid: fn(&str) -> bool,
    ) -> Result<Zeroizing<String>, &'static str> {
        match self {
            Self::Value(value) if valid(&value) => Ok(value),
            _ => Err(name),
        }
    }
}

impl Config {
    pub fn from_env() -> Option<Self> {
        Self::from_path(std::env::var_os(PATH).as_deref().map(Path::new))
    }

    fn from_path(path: Option<&Path>) -> Option<Self> {
        Self::load(path?)
            .map_err(|field| {
                tracing::error!(field, "Guild configuration invalid, integration disabled");
            })
            .ok()
    }

    fn load(path: &Path) -> Result<Self, &'static str> {
        if !path.is_file() {
            return Err(PATH);
        }
        let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_CONFIG_BYTES + 1));
        File::open(path)
            .and_then(|file| {
                file.take((MAX_CONFIG_BYTES + 1) as u64)
                    .read_to_end(&mut bytes)
            })
            .map_err(|_| PATH)?;
        // Serde also accepts a positional sequence for a struct.
        if bytes.len() > MAX_CONFIG_BYTES || bytes.trim_ascii_start().first() != Some(&b'{') {
            return Err(PATH);
        }
        let settings: Settings = serde_json::from_slice(&bytes).map_err(|_| PATH)?;
        let Field::Value(base) = settings.url else {
            return Err("url");
        };
        let url = Url::parse(&base).map_err(|_| "url")?;
        if !base.strip_prefix("https://").is_some_and(|rest| {
            let authority = rest.split('/').next().unwrap_or_default();
            !authority.is_empty() && !authority.contains('@')
        }) || base.contains(['\\', '?', '#'])
            || base.chars().any(|c| c.is_whitespace() || c.is_control())
            || !url.has_host()
        {
            return Err("url");
        }
        let mut signing_secrets = vec![settings.signing_secret.signing_key("signing_secret")?];
        if !matches!(settings.previous_signing_secret, Field::Missing) {
            signing_secrets.push(
                settings
                    .previous_signing_secret
                    .signing_key("previous_signing_secret")?,
            );
        }
        Ok(Self {
            url,
            runner_client_id: match settings.runner_client_id {
                Field::Missing => None,
                client => Some(
                    client
                        .required("runner_client_id", |s| {
                            s.len() <= 128
                                && !s.is_empty()
                                && !s.starts_with("nyxid-workspaces-")
                                && !s.starts_with("sas_")
                                && !s.starts_with("whsec_")
                                && s.bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
                        })?
                        .to_string(),
                ),
            },
            runtime_id: settings
                .runtime_id
                .required("runtime_id", runtime_id)?
                .to_string(),
            service_account_id: settings
                .service_account_id
                .required("service_account_id", |s| hex_id(s, "sa_", 24))?
                .to_string(),
            service_account_secret: Secret(
                settings
                    .service_account_secret
                    .required("service_account_secret", |s| hex_id(s, "sas_", 64))?,
            ),
            capacity: tokio::sync::broadcast::channel(64).0,
            wake: tokio::sync::broadcast::channel(32).0,
            token: Default::default(),
            history_labels: Default::default(),
            signing_secrets,
        })
    }
}

fn hex_id(value: &str, prefix: &str, len: usize) -> bool {
    value.strip_prefix(prefix).is_some_and(|id| {
        id.len() == len && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn runtime_id(value: &str) -> bool {
    RuntimeId::try_from(value.to_owned()).is_ok()
}

#[cfg(test)]
pub(crate) mod tests;
