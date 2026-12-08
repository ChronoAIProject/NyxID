use super::record_field::authenticated::{LogicalKey, Slot};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::errors::AppError;

/// A DEK wrapped (encrypted) by a KEK via the KeyProvider.
///
/// The `ciphertext` field holds already-encrypted data, so zeroization is
/// defense-in-depth rather than strictly necessary. We wrap it in
/// `Zeroizing` to scrub wrapped key material from memory on drop.
#[derive(Clone)]
pub struct WrappedKey {
    /// Stable identifier stored in the ciphertext header for the wrapping key.
    pub key_id: u8,
    /// The wrapped (encrypted) DEK bytes. Zeroized on drop for defense-in-depth.
    pub ciphertext: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for WrappedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WrappedKey")
            .field("key_id", &"[REDACTED]")
            .field("ciphertext", &"[REDACTED]")
            .finish()
    }
}

/// A configured cloud resource can decrypt historical internal versions. The
/// one-byte selector identifies a resource, so primary-only authentication alone
/// cannot attest that an individual historical cloud version is destroyable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyVersionRetirementEvidence {
    ExactCurrentVersion,
    OperatorUnverifiedInternalVersions,
}

/// A successful provider unwrap may identify the exact logical key it used.
pub struct Unwrapped {
    pub(super) dek: Zeroizing<Vec<u8>>,
    pub(super) key: Option<(Slot, LogicalKey)>,
}

impl Unwrapped {
    #[cfg(any(test, feature = "aws-kms"))]
    pub(super) fn aws(dek: Zeroizing<Vec<u8>>, slot: Slot, arn: Option<String>) -> Self {
        let key = arn.filter(|arn| matches!(arn.split(':').collect::<Vec<_>>().as_slice(),
            ["arn", partition, "kms", region, account, key] if !partition.is_empty() && !region.is_empty() && !account.is_empty() && key.strip_prefix("key/").is_some_and(|id| !id.is_empty() && !id.contains('/'))))
            .map(|arn| (slot, LogicalKey::Aws(arn)));
        Self { dek, key }
    }

    #[cfg(any(test, feature = "gcp-kms"))]
    pub(super) fn gcp(dek: Zeroizing<Vec<u8>>, slot: Slot, name: &str) -> Self {
        let key = matches!(name.split('/').collect::<Vec<_>>().as_slice(),
            ["projects", project, "locations", location, "keyRings", ring, "cryptoKeys", key]
            if [project, location, ring, key].iter().all(|part| !part.is_empty()))
        .then(|| (slot, LogicalKey::Gcp(name.to_owned())));
        Self { dek, key }
    }
}

/// Abstraction over KEK wrap/unwrap operations.
///
/// Implementations provide the mechanism for protecting DEKs at rest.
/// Phase 4: async trait via `async-trait` crate for KMS network I/O.
#[async_trait]
#[expect(
    clippy::double_must_use,
    reason = "async_trait adds must_use to its generated boxed futures"
)]
pub trait KeyProvider: Send + Sync + std::fmt::Debug {
    /// Conservative by default for providers without version-pinned evidence.
    /// AWS/GCP logical resources deliberately retain this default. A migration
    /// runner must surface it as an unresolved version-retirement prerequisite.
    fn key_version_retirement_evidence(&self) -> KeyVersionRetirementEvidence {
        KeyVersionRetirementEvidence::OperatorUnverifiedInternalVersions
    }

    /// Wrap (encrypt) a plaintext DEK with the current KEK.
    async fn wrap_dek(&self, plaintext_dek: &[u8]) -> Result<WrappedKey, AppError>;

    /// Unwrap (decrypt) a previously wrapped DEK.
    ///
    /// Returns the plaintext DEK wrapped in [`Zeroizing`] so it is automatically
    /// scrubbed from memory when the caller drops it.
    async fn unwrap_dek(&self, wrapped: &WrappedKey) -> Result<Zeroizing<Vec<u8>>, AppError>;

    /// Providers opt in to logical attribution. An ordinary successful unwrap
    /// by an unrecognized provider still reads the data but supplies no key.
    async fn unwrap_for_observation(&self, wrapped: &WrappedKey) -> Result<Unwrapped, AppError> {
        Ok(Unwrapped {
            dek: self.unwrap_dek(wrapped).await?,
            key: None,
        })
    }

    /// Stable identifier stored in the header for the current (active) KEK.
    fn current_key_id(&self) -> u8;

    /// Returns true when the provider can unwrap data for this key id.
    fn has_key_id(&self, key_id: u8) -> bool;

    /// Whether a previous key is available for unwrapping.
    fn has_previous_key(&self) -> bool;
}

/// Derive a single-byte key ID from raw key material via SHA-256.
///
/// Used by both `LocalKeyProvider` and `EncryptionKeys` to compute a stable,
/// content-derived identifier for a given key.
pub(crate) fn derive_key_id(key: &[u8]) -> u8 {
    let digest = Sha256::digest(key);
    digest[0]
}

/// Derive a single-byte key ID from a string identifier (ARN, resource name)
/// via SHA-256.
///
/// Used by KMS providers (`AwsKmsProvider`, `GcpKmsProvider`) to compute a
/// stable key ID from cloud-specific key identifiers rather than raw bytes.
#[cfg(any(feature = "aws-kms", feature = "gcp-kms"))]
pub(crate) fn derive_key_id_from_str(identifier: &str) -> u8 {
    let digest = Sha256::digest(identifier.as_bytes());
    digest[0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_key_id_is_deterministic() {
        let key = b"my-secret-key-material";
        let id1 = derive_key_id(key);
        let id2 = derive_key_id(key);
        assert_eq!(id1, id2);
    }

    #[test]
    fn derive_key_id_different_keys_likely_differ() {
        let id_a = derive_key_id(b"key-alpha");
        let id_b = derive_key_id(b"key-beta");
        // SHA-256 first bytes of different inputs differ with high probability
        // (1/256 chance of collision). This is a sanity check, not a guarantee.
        assert_ne!(id_a, id_b);
    }

    #[test]
    fn derive_key_id_empty_input() {
        let id = derive_key_id(b"");
        // SHA-256("") starts with 0xe3
        assert_eq!(id, 0xe3);
    }

    #[test]
    fn derive_key_id_single_byte() {
        let id = derive_key_id(&[0x00]);
        // Should return a valid u8 without panicking
        let _ = id;
    }

    #[test]
    fn derive_key_id_large_input() {
        let large = vec![0xAB; 10_000];
        let id = derive_key_id(&large);
        let _ = id;
    }

    #[test]
    fn wrapped_key_stores_key_id_and_ciphertext() {
        let wk = WrappedKey {
            key_id: 42,
            ciphertext: Zeroizing::new(vec![1, 2, 3]),
        };
        assert_eq!(wk.key_id, 42);
        assert_eq!(&*wk.ciphertext, &[1, 2, 3]);
    }

    #[test]
    fn wrapped_key_clone_is_independent() {
        let wk = WrappedKey {
            key_id: 7,
            ciphertext: Zeroizing::new(vec![10, 20]),
        };
        let cloned = wk.clone();
        assert_eq!(cloned.key_id, wk.key_id);
        assert_eq!(&*cloned.ciphertext, &*wk.ciphertext);
    }

    #[test]
    fn wrapped_key_debug_redacts_key_identifier_and_material() {
        let wk = WrappedKey {
            key_id: 239,
            ciphertext: Zeroizing::new(vec![187, 188, 189, 190]),
        };
        for debug in [format!("{wk:?}"), format!("{wk:#?}")] {
            assert!(!debug.contains("239"));
            assert!(!debug.contains("187"));
            assert!(debug.contains("[REDACTED]"));
        }
    }
}
