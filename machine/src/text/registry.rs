use std::sync::Arc;

use super::{
    CombinedRedactor, MAX_SECRET_BYTES, MIN_SECRET_BYTES, redact_window_sets, stream_sets,
};
use base64::{Engine, engine::general_purpose};
use zeroize::Zeroizing;

const REGISTRY_CAPACITY: usize = 1024 * 1024;

fn maximum_pattern_bytes(text_bytes: usize) -> usize {
    // Raw + two hex + four percent encodings, plus four padded Base64 variants.
    17 * text_bytes + 16 * text_bytes.div_ceil(3)
}

#[must_use = "finish the field with the registry that reserved it"]
pub struct RedactionReservation {
    registry: Arc<()>,
    bytes: usize,
    max_text_bytes: usize,
}

#[derive(Default)]
pub struct Redactor {
    pub(super) patterns: Vec<Zeroizing<String>>,
    bytes: usize,
    reserved: usize,
    reservation_owner: Option<Arc<()>>,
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
        let additions = self.additions(secret);
        let size: usize = additions.iter().map(|v| v.len()).sum();
        if size > REGISTRY_CAPACITY - self.bytes - self.reserved {
            return Err("scrub registry full");
        }
        self.insert(additions, size);
        Ok(())
    }

    /// Reserve the worst-case encoding cost of a complete, bounded owner field.
    /// Only the issuing registry can consume the reservation.
    pub fn reserve_field(
        &mut self,
        max_text_bytes: usize,
    ) -> Result<RedactionReservation, &'static str> {
        if !(MIN_SECRET_BYTES..=MAX_SECRET_BYTES).contains(&max_text_bytes) {
            return Err("invalid field limit");
        }
        let bytes = maximum_pattern_bytes(max_text_bytes);
        if bytes > REGISTRY_CAPACITY - self.bytes - self.reserved {
            return Err("scrub registry full");
        }
        let registry = self
            .reservation_owner
            .get_or_insert_with(Arc::default)
            .clone();
        self.reserved += bytes;
        Ok(RedactionReservation {
            registry,
            bytes,
            max_text_bytes,
        })
    }

    /// Atomically replace the field's capacity reservation with its unique
    /// patterns. On refusal the caller retains both the value and reservation.
    pub fn finish_field(
        &mut self,
        reservation: &mut Option<RedactionReservation>,
        value: &str,
    ) -> Result<(), &'static str> {
        let held = reservation.as_ref().ok_or("field reservation missing")?;
        if !self
            .reservation_owner
            .as_ref()
            .is_some_and(|owner| Arc::ptr_eq(owner, &held.registry))
            || value.len() > held.max_text_bytes
            || held.bytes > self.reserved
        {
            return Err("field reservation mismatch");
        }
        let additions = if value.len() < MIN_SECRET_BYTES {
            Vec::new()
        } else {
            self.additions(value)
        };
        let size = additions.iter().map(|pattern| pattern.len()).sum();
        if size > held.bytes {
            return Err("field reservation bound exceeded");
        }
        self.reserved -= held.bytes;
        self.insert(additions, size);
        *reservation = None;
        Ok(())
    }

    fn insert(&mut self, additions: Vec<Zeroizing<String>>, size: usize) {
        self.bytes += size;
        self.patterns.extend(additions);
        self.patterns
            .sort_by_key(|value| std::cmp::Reverse(value.len()));
    }

    fn additions(&self, secret: &str) -> Vec<Zeroizing<String>> {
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
        additions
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

#[cfg(test)]
mod tests;
