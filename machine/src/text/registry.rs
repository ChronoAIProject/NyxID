use super::{
    CombinedRedactor, MAX_SECRET_BYTES, MIN_SECRET_BYTES, redact_window_sets, stream_sets,
};
use base64::{Engine, engine::general_purpose};
use zeroize::Zeroizing;

#[derive(Default)]
pub struct Redactor {
    pub(super) patterns: Vec<Zeroizing<String>>,
    bytes: usize,
}

impl Redactor {
    /// Register a candidate secret value and its common encodings in the
    /// bounded scrub registry. Values shorter than [`MIN_SECRET_BYTES`] (and
    /// their derived encodings) are ignored without error so ordinary flags or
    /// short words cannot poison output. Refuses values over
    /// [`MAX_SECRET_BYTES`] or when the registry byte cap would be exceeded.
    pub fn register(&mut self, secret: &str) -> Result<(), &'static str> {
        if secret.len() > MAX_SECRET_BYTES {
            return Err("invalid secret length");
        }
        if secret.len() < MIN_SECRET_BYTES {
            return Ok(());
        }
        self.register_unchecked_min(secret)
    }

    /// Register an explicitly node-injected credential (such as a saved login
    /// username, password, or 6-digit TOTP code, or a gateway token) without
    /// applying [`MIN_SECRET_BYTES`]. Rejects empty values, values over
    /// [`MAX_SECRET_BYTES`], and registry overflow.
    pub fn register_credential(&mut self, secret: &str) -> Result<(), &'static str> {
        if secret.is_empty() || secret.len() > MAX_SECRET_BYTES {
            return Err("invalid secret length");
        }
        self.register_unchecked_min(secret)
    }

    fn register_unchecked_min(&mut self, secret: &str) -> Result<(), &'static str> {
        let mut additions: Vec<Zeroizing<String>> = [
            secret.to_owned(),
            general_purpose::STANDARD.encode(secret),
            general_purpose::STANDARD_NO_PAD.encode(secret),
            general_purpose::URL_SAFE.encode(secret),
            general_purpose::URL_SAFE_NO_PAD.encode(secret),
            hex::encode(secret),
            hex::encode_upper(secret),
            urlencoding::encode(secret).into_owned(),
        ]
        .into_iter()
        .map(Zeroizing::new)
        .collect();
        let encoded = Zeroizing::new(
            secret
                .bytes()
                .map(|byte| format!("%{byte:02X}"))
                .collect::<String>(),
        );
        additions.push(Zeroizing::new(encoded.to_lowercase()));
        additions.push(encoded);
        let url = urlencoding::encode(secret);
        let mut lower = Zeroizing::new(String::new());
        let mut bytes = url.as_bytes().iter().copied();
        while let Some(byte) = bytes.next() {
            lower.push(byte as char);
            if byte == b'%' {
                for byte in bytes.by_ref().take(2) {
                    lower.push((byte as char).to_ascii_lowercase());
                }
            }
        }
        additions.push(lower);
        additions.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        additions.dedup();
        additions.retain(|value| !self.patterns.iter().any(|existing| **existing == **value));
        let size: usize = additions.iter().map(|v| v.len()).sum();
        if self.bytes.saturating_add(size) > 1024 * 1024 {
            return Err("scrub registry full");
        }
        self.bytes += size;
        self.patterns.extend(additions);
        self.patterns
            .sort_by_key(|value| std::cmp::Reverse(value.len()));
        Ok(())
    }

    pub fn byte_len(&self) -> usize {
        self.bytes
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    pub fn clear(&mut self) {
        self.patterns.clear();
        self.bytes = 0;
    }

    pub fn combined<'a>(&'a self, other: &'a Redactor) -> CombinedRedactor<'a> {
        CombinedRedactor {
            first: self,
            second: other,
        }
    }

    pub fn max_pattern_bytes(&self) -> usize {
        self.patterns.first().map_or(0, |value| value.len())
    }

    /// Redact the requested byte window using context on both sides. Callers
    /// include max_pattern_bytes() of padding so paginated reads cannot recover
    /// a secret one byte at a time. Overlapping secrets form one hidden interval.
    pub fn redact_window(&self, value: &[u8], start: usize, end: usize) -> Vec<u8> {
        redact_window_sets(&[&self.patterns], value, start, end)
    }

    pub fn stream(&self, pending: &mut Zeroizing<Vec<u8>>, eof: bool) -> Vec<u8> {
        stream_sets(&[&self.patterns], self.max_pattern_bytes(), pending, eof)
    }

    pub fn redact(&self, value: &str) -> String {
        String::from_utf8_lossy(&self.redact_window(value.as_bytes(), 0, value.len())).into_owned()
    }
}
