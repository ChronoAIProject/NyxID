pub(super) const MAX_CONFIG_BYTES: usize = 16 * 1024;
pub(crate) const MAX_PUSH_BYTES: usize = 1024 * 1024;
pub(crate) const PUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(9);
pub(super) const MAX_BATCH_EVENTS: usize = 100;
pub(super) const RECEIPT_TTL: chrono::TimeDelta = chrono::TimeDelta::days(90);
