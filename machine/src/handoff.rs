//! Signed metadata commits to the first manifest_len bytes. File bodies
//! follow in manifest order. No content or names in Debug or acknowledgments.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MAX_FILES: usize = 10;
pub const MAX_MANIFEST: usize = 256 * 1024;
pub const MAX_STREAM: usize = MAX_MANIFEST + MAX_FILES * crate::MAX_ATTACHMENT_UPLOAD_BYTES;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub platform: String,
    pub bot_id: String,
    pub conversation_id: String,
    pub sender_id: String,
    pub platform_message_id: String,
    pub received_at_ms: i64,
    pub untrusted_text: String,
    pub files: Vec<File>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

impl Manifest {
    pub fn directory(&self) -> String {
        let hash = hex::encode(Sha256::digest(self.platform_message_id.as_bytes()));
        format!("{}-{}", self.received_at_ms, &hash[..16])
    }
}

pub fn filename(index: usize, label: &str) -> String {
    let clean = label
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(55)
        .collect::<String>();
    format!(
        "{index:02}-{}",
        if clean.is_empty() {
            "attachment"
        } else {
            &clean
        }
    )
}
