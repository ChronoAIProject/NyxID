use std::sync::{Arc, OnceLock};

use aho_corasick::{AhoCorasick, AhoCorasickKind};
use base64::{Engine, engine::general_purpose};
use zeroize::Zeroizing;

use super::{CombinedRedactor, MAX_SECRET_BYTES, MIN_SECRET_BYTES};

const CREDENTIAL_PATTERN_BYTES: usize = 1024 * 1024;
const OWNER_PATTERN_BYTES: usize = 4 * 1024 * 1024;
pub(super) const INDEX_PREFIX_BYTES: usize = 64;

fn maximum_pattern_bytes(text_bytes: usize) -> usize {
    // Raw, hex, full percent, URL encoding and two unpadded base64 forms.
    9 * text_bytes + 2 * (4 * text_bytes).div_ceil(3)
}

#[must_use = "finish the field with the redactor that reserved it"]
pub struct RedactionReservation {
    registry: Arc<()>,
    bytes: usize,
    max_text_bytes: usize,
}

#[derive(Default)]
pub struct Redactor {
    general: Registry,
    credentials: Registry,
    reserved: usize,
    reservation_owner: Option<Arc<()>>,
}

#[derive(Default)]
struct Registry {
    patterns: Vec<Pattern>,
    matcher: OnceLock<AhoCorasick>,
    bytes: usize,
    longest: usize,
}

#[derive(PartialEq, Eq)]
struct Pattern {
    text: Zeroizing<String>,
    form: Form,
}

#[derive(PartialEq, Eq)]
enum Form {
    Literal,
    Base64,
    Hex,
    Percent,
}

impl Pattern {
    fn new(text: String, form: Form) -> Self {
        Self {
            text: Zeroizing::new(text),
            form,
        }
    }

    fn padding(&self) -> usize {
        if self.form == Form::Base64 {
            (4 - self.text.len() % 4) % 4
        } else {
            0
        }
    }

    // A bounded prefix keeps index construction independent of the length of
    // a paste. Each automaton hit is verified against the full stored pattern.
    fn prefix(&self) -> &[u8] {
        let bytes = self.text.as_bytes();
        &bytes[..bytes.len().min(INDEX_PREFIX_BYTES)]
    }

    fn match_len(&self, candidate: &[u8]) -> Option<usize> {
        let pattern = self.text.as_bytes();
        let text = candidate.get(..pattern.len())?;
        let matches = match self.form {
            Form::Literal | Form::Base64 => text == pattern,
            Form::Hex => text.eq_ignore_ascii_case(pattern),
            Form::Percent => {
                let mut escape_digits = 0;
                pattern.iter().zip(text).all(|(&original, &byte)| {
                    if escape_digits > 0 {
                        escape_digits -= 1;
                        original.eq_ignore_ascii_case(&byte)
                    } else {
                        if original == b'%' {
                            escape_digits = 2;
                        }
                        original == byte
                    }
                })
            }
        };
        if !matches {
            return None;
        }
        let pad = self.padding();
        let trailing = &candidate[pattern.len()..];
        Some(
            pattern.len()
                + if trailing.starts_with(&b"=="[..pad]) {
                    pad
                } else {
                    0
                },
        )
    }
}

impl Registry {
    fn additions(&self, value: &str) -> Vec<Pattern> {
        use std::fmt::Write;
        let mut percent = Zeroizing::new(String::with_capacity(3 * value.len()));
        for byte in value.bytes() {
            write!(percent, "%{byte:02X}").expect("write to string");
        }
        let mut candidates = vec![
            Pattern::new(value.to_owned(), Form::Literal),
            Pattern::new(general_purpose::STANDARD_NO_PAD.encode(value), Form::Base64),
            Pattern::new(general_purpose::URL_SAFE_NO_PAD.encode(value), Form::Base64),
            Pattern::new(hex::encode(value), Form::Hex),
            Pattern {
                text: percent,
                form: Form::Percent,
            },
        ];
        let url = urlencoding::encode(value);
        if url != value {
            candidates.push(Pattern::new(url.into_owned(), Form::Percent));
        }
        let mut additions = Vec::new();
        for pattern in candidates {
            if !self.patterns.contains(&pattern) && !additions.contains(&pattern) {
                additions.push(pattern);
            }
        }
        additions
    }

    fn register(&mut self, value: &str, limit: usize) -> Result<(), &'static str> {
        let additions = self.additions(value);
        let bytes = additions.iter().map(|pattern| pattern.text.len()).sum();
        if bytes > limit - self.bytes {
            return Err("scrub registry full");
        }
        self.insert(additions, bytes);
        Ok(())
    }

    fn insert(&mut self, additions: Vec<Pattern>, bytes: usize) {
        if additions.is_empty() {
            return;
        }
        self.bytes += bytes;
        for pattern in additions {
            self.longest = self.longest.max(pattern.text.len() + pattern.padding());
            self.patterns.push(pattern);
        }
        self.matcher.take();
    }

    fn record_matches(&self, value: &[u8], block: usize, lengths: &mut Vec<u16>) {
        if self.patterns.is_empty() {
            return;
        }
        let matcher = self.matcher.get_or_init(|| {
            AhoCorasick::builder()
                .kind(Some(AhoCorasickKind::ContiguousNFA))
                .ascii_case_insensitive(true)
                .build(self.patterns.iter().map(Pattern::prefix))
                .expect("bounded scrub prefixes fit in the automaton")
        });
        let search = &value[..value.len().min(block + INDEX_PREFIX_BYTES - 1)];
        for hit in matcher.find_overlapping_iter(search) {
            if hit.start() >= block {
                continue;
            }
            let pattern = &self.patterns[hit.pattern().as_usize()];
            if let Some(len) = pattern.match_len(&value[hit.start()..]) {
                if lengths.is_empty() {
                    lengths.resize(block, 0);
                }
                // Percent-encoding is the longest form at 3 * MAX_SECRET_BYTES.
                lengths[hit.start()] = lengths[hit.start()].max(u16::try_from(len).unwrap());
            }
        }
    }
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
        self.general
            .register(secret, OWNER_PATTERN_BYTES - self.reserved)
    }

    /// Register an explicitly node-injected credential (such as a saved login
    /// username, password, or 6-digit TOTP code, or a gateway token) without
    /// applying [`MIN_SECRET_BYTES`]. Rejects empty values, values over
    /// [`MAX_SECRET_BYTES`], and registry overflow.
    pub fn register_credential(&mut self, secret: &str) -> Result<(), &'static str> {
        if secret.is_empty() || secret.len() > MAX_SECRET_BYTES {
            return Err("invalid secret length");
        }
        self.credentials.register(secret, CREDENTIAL_PATTERN_BYTES)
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
        if bytes > OWNER_PATTERN_BYTES - self.general.bytes - self.reserved {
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
            self.general.additions(value)
        };
        let size = additions.iter().map(|pattern| pattern.text.len()).sum();
        if size > held.bytes {
            return Err("field reservation bound exceeded");
        }
        self.reserved -= held.bytes;
        self.general.insert(additions, size);
        *reservation = None;
        Ok(())
    }

    pub fn byte_len(&self) -> usize {
        self.general.bytes + self.credentials.bytes
    }

    pub fn is_empty(&self) -> bool {
        self.byte_len() == 0
    }

    pub fn clear(&mut self) {
        // A fresh identity prevents pre-clear handles from committing into new pools.
        *self = Self::default();
    }

    pub fn combined<'a>(&'a self, other: &'a Redactor) -> CombinedRedactor<'a> {
        CombinedRedactor {
            first: self,
            second: other,
        }
    }

    pub fn max_pattern_bytes(&self) -> usize {
        self.general.longest.max(self.credentials.longest)
    }

    /// Redact the requested byte window using context on both sides. Callers
    /// include max_pattern_bytes() of padding so paginated reads cannot recover
    /// a secret one byte at a time. Overlapping secrets form one hidden interval.
    pub fn redact_window(&self, value: &[u8], start: usize, end: usize) -> Vec<u8> {
        redact_window_sets(&[self], value, start, end)
    }

    pub fn stream(&self, pending: &mut Zeroizing<Vec<u8>>, eof: bool) -> Vec<u8> {
        stream_sets(&[self], self.max_pattern_bytes(), pending, eof)
    }

    pub fn redact(&self, value: &str) -> String {
        String::from_utf8_lossy(&self.redact_window(value.as_bytes(), 0, value.len())).into_owned()
    }
}

// Keep the longest match at each start in a bounded block. A match can end
// beyond the block or window. Stream cuts advance through overlapping matches.
fn redact_sets(
    sets: &[&Redactor],
    value: &[u8],
    start: usize,
    mut end: usize,
    extend_cut: bool,
) -> (Vec<u8>, usize) {
    let mut output = Vec::new();
    let mut cursor = start;
    let mut offset = 0;
    let mut lengths = Vec::new();
    while offset < end {
        let block = (end - offset).min(32 * 1024);
        lengths.clear();
        for set in sets {
            set.general
                .record_matches(&value[offset..], block, &mut lengths);
            set.credentials
                .record_matches(&value[offset..], block, &mut lengths);
        }
        for (i, &len) in lengths.iter().enumerate() {
            if len == 0 {
                continue;
            }
            let index = offset + i;
            let until = index + usize::from(len);
            if extend_cut {
                end = end.max(until);
            }
            if until <= cursor {
                continue;
            }
            if index >= cursor || output.is_empty() {
                output.extend_from_slice(&value[cursor..index.max(cursor)]);
                output.extend_from_slice(b"[redacted]");
            }
            cursor = until.min(end);
        }
        offset += block;
    }
    output.extend_from_slice(&value[cursor..end]);
    (output, end)
}

pub(super) fn redact_window_sets(
    sets: &[&Redactor],
    value: &[u8],
    start: usize,
    end: usize,
) -> Vec<u8> {
    let end = end.min(value.len());
    if start >= end {
        return Vec::new();
    }
    redact_sets(sets, value, start, end, false).0
}

pub(super) fn stream_sets(
    sets: &[&Redactor],
    max_pattern_bytes: usize,
    pending: &mut Zeroizing<Vec<u8>>,
    eof: bool,
) -> Vec<u8> {
    let cut = if eof {
        pending.len()
    } else {
        pending.len().saturating_sub(max_pattern_bytes)
    };
    let (output, consumed) = redact_sets(sets, pending, 0, cut, true);
    pending.drain(..consumed);
    output
}

#[cfg(test)]
mod tests;
