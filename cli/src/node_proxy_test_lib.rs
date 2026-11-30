#![cfg(feature = "node-proxy-test")]
#![allow(dead_code)]

#[path = "node/config.rs"]
pub mod config;
#[path = "node/credential_store.rs"]
pub mod credential_store;
#[path = "node/custody.rs"]
pub(crate) mod custody;
#[path = "node/destination.rs"]
pub mod destination;
#[path = "node/encryption.rs"]
pub mod encryption;
#[path = "node/error.rs"]
pub mod error;
#[path = "node/keychain.rs"]
mod keychain;
#[path = "node/machine/runtime.rs"]
pub mod machine;
#[path = "node/managed_config.rs"]
pub mod managed_config;
#[path = "node/managed_deadline.rs"]
pub mod managed_deadline;
#[path = "node/metrics.rs"]
mod metrics;
#[path = "node/proxy_executor.rs"]
pub mod proxy_executor;
#[path = "node/proxy_upload.rs"]
pub mod proxy_upload;
#[path = "node/secret_backend.rs"]
pub mod secret_backend;
#[path = "node/signing.rs"]
mod signing;
#[path = "node/storage.rs"]
pub(crate) mod storage;
pub mod tls;
#[cfg(unix)]
#[path = "commands/update_attestation/trusted_directory.rs"]
mod trusted_directory;

pub mod ws_client {
    pub enum NodeWsMessage {
        Text(String),
        Binary(Vec<u8>),
    }
}

pub use credential_store::CredentialStore;
pub use metrics::NodeMetrics;
pub use signing::{ReplayGuard, verify_request_signature};

pub fn no_auth_credentials(service_slug: &str, target_url: &str) -> error::Result<CredentialStore> {
    test_credentials(service_slug, target_url, None)
}

pub fn bearer_credentials(
    service_slug: &str,
    target_url: &str,
    token: &str,
) -> error::Result<CredentialStore> {
    header_credentials(
        service_slug,
        target_url,
        "Authorization",
        &format!("Bearer {token}"),
    )
}

pub fn header_credentials(
    service_slug: &str,
    target_url: &str,
    name: &str,
    value: &str,
) -> error::Result<CredentialStore> {
    test_credentials(service_slug, target_url, Some((name, value)))
}

fn test_credentials(
    service_slug: &str,
    target_url: &str,
    header: Option<(&str, &str)>,
) -> error::Result<CredentialStore> {
    let config_dir = tempfile::tempdir()?;
    let backend = secret_backend::SecretBackend::new("file", "test-node", config_dir.path())?;
    let mut credentials = std::collections::BTreeMap::new();
    credentials.insert(
        service_slug.to_string(),
        match header {
            Some((name, value)) => config::CredentialConfig::new_header(
                name.into(),
                Some(
                    encryption::LocalEncryption::load_or_generate(config_dir.path())?
                        .encrypt(value)?,
                ),
                Some(target_url.into()),
            ),
            None => config::CredentialConfig::new_no_auth(Some(target_url.to_string())),
        },
    );
    let config = config::NodeConfig {
        server: config::ServerConfig {
            url: String::new(),
            proxy_max_body_size: config::DEFAULT_NODE_PROXY_MAX_BODY_SIZE,
        },
        node: config::NodeSection {
            id: "test-node".to_string(),
            auth_token_encrypted: String::new(),
        },
        managed_runtime: None,
        managed_capabilities: None,
        signing: config::SigningConfig::default(),
        ssh: config::SshConfig::default(),
        machine: Default::default(),
        storage_backend: "file".to_string(),
        credentials,
        ssh_keys: Vec::new(),
        pending_crypto_keys: std::collections::BTreeMap::new(),
        credential_generations: Default::default(),
        credential_generation_fences: Default::default(),
        destination_revision: None,
    };
    CredentialStore::from_config_with_backend(&config, &backend)
}

#[cfg(test)]
mod test_support {
    pub fn env_lock() -> &'static std::sync::Mutex<()> {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| std::sync::Mutex::new(()))
    }
}

pub mod node {
    pub(crate) use crate::custody;
    pub use crate::{config, machine, managed_config, managed_deadline, proxy_upload, ws_client};
}
