use std::collections::VecDeque;

use base64::{Engine, engine::general_purpose};
use zeroize::Zeroizing;

/// Choose the byte length (relative to `start`) for a UTF-8 text page in `bytes`.
///
/// Callers must populate `bytes` with at least 3 bytes of lookahead past
/// `start + limit` (and at least 4 bytes from `start` when `0 < limit < 4`)
/// whenever more source bytes already exist.
///
/// - If the raw page `[start..start + raw_len]` ends inside a multi-byte UTF-8
///   character (or a multi-byte maximal ill-formed prefix whose remaining bytes
///   follow in the source), back off to its leading byte (at most 3 bytes) when
///   that leaves at least one byte.
/// - If backing off would leave zero bytes because `limit` is smaller than the
///   single valid UTF-8 character at `start` (e.g. `limit` is 1..=3 for a 2..=4
///   byte character), consume that complete single character so paging makes
///   progress without corrupting valid UTF-8.
/// - If `stream_open` is true and `bytes` ends at the live tail of an unfinished
///   stream with an incomplete valid UTF-8 prefix, back off (even to 0) so the
///   in-flight bytes stay buffered until they complete or the stream closes.
/// - Genuinely invalid UTF-8 bytes keep normal lossy decoding behavior and are
///   never expanded past `limit`.
pub fn utf8_page_len(bytes: &[u8], start: usize, limit: usize, stream_open: bool) -> usize {
    let available = bytes.len().saturating_sub(start);
    if limit == 0 || available == 0 {
        return 0;
    }
    let raw_len = limit.min(available);
    let window = &bytes[start..start + raw_len];

    let mut cont = 0;
    while cont < raw_len && cont < 3 && (window[raw_len - 1 - cont] & 0xC0) == 0x80 {
        cont += 1;
    }
    if cont == raw_len || cont == 3 {
        return raw_len;
    }

    let lead_pos = raw_len - 1 - cont;
    let tail = &window[lead_pos..raw_len];
    match std::str::from_utf8(tail) {
        Ok(_) => return raw_len,
        Err(err) if err.error_len().is_some() => return raw_len,
        Err(_) => {}
    }

    let remaining_after_raw = available - raw_len;
    if remaining_after_raw == 0 {
        return if stream_open { lead_pos } else { raw_len };
    }

    let candidate_len = (available - lead_pos).min(4);
    let candidate = &bytes[start + lead_pos..start + lead_pos + candidate_len];
    match std::str::from_utf8(candidate) {
        Ok(text) => {
            if lead_pos > 0 {
                lead_pos
            } else {
                text.chars().next().map_or(raw_len, char::len_utf8)
            }
        }
        Err(err) if err.valid_up_to() > 0 => {
            if lead_pos > 0 {
                lead_pos
            } else {
                let valid = &candidate[..err.valid_up_to()];
                std::str::from_utf8(valid)
                    .ok()
                    .and_then(|text| text.chars().next())
                    .map_or(raw_len, char::len_utf8)
            }
        }
        Err(err) => match err.error_len() {
            None => {
                if stream_open || lead_pos > 0 {
                    lead_pos
                } else {
                    raw_len
                }
            }
            Some(err_len) => {
                if lead_pos > 0 && err_len > tail.len() {
                    lead_pos
                } else {
                    raw_len
                }
            }
        },
    }
}

/// Bounded output with absolute offsets, including bytes lost to truncation.
pub struct OutputRing {
    head: Vec<u8>,
    head_capacity: usize,
    bytes: VecDeque<u8>,
    capacity: usize,
    end: u64,
}

impl OutputRing {
    pub fn new(capacity: usize) -> Self {
        Self {
            head: Vec::new(),
            head_capacity: 0,
            bytes: VecDeque::with_capacity(capacity),
            capacity,
            end: 0,
        }
    }

    /// Reserve a small initial segment within the same total memory budget.
    pub fn with_head(capacity: usize) -> Self {
        let head_capacity = (capacity / 4).min(4096);
        Self {
            head: Vec::with_capacity(head_capacity),
            head_capacity,
            ..Self::new(capacity - head_capacity)
        }
    }

    pub fn total_bytes(&self) -> u64 {
        self.end
    }

    /// Drop retained raw bytes while preserving offsets for an expired index.
    pub fn discard(&mut self) {
        self.head.fill(0);
        self.bytes.iter_mut().for_each(|value| *value = 0);
        self.head = Vec::new();
        self.bytes = VecDeque::new();
        self.head_capacity = 0;
        self.capacity = 0;
    }

    pub fn push(&mut self, bytes: &[u8]) {
        let initial = bytes.len().min(self.head_capacity - self.head.len());
        self.head.extend_from_slice(&bytes[..initial]);
        self.end = self.end.saturating_add(bytes.len() as u64);
        let kept = &bytes[bytes.len().saturating_sub(self.capacity)..];
        let excess = self
            .bytes
            .len()
            .saturating_add(kept.len())
            .saturating_sub(self.capacity);
        self.bytes.drain(..excess);
        self.bytes.extend(kept);
    }

    /// Foreground commands summarize both ends; job reads keep absolute-offset
    /// pagination. A later registered secret may straddle the retained head's
    /// boundary, so omit that uncertain suffix before returning the summary.
    pub fn summary_redacted(
        &self,
        limit: usize,
        redactor: &(impl TextRedactor + ?Sized),
    ) -> (Vec<u8>, bool) {
        if self.end <= limit as u64 && self.end <= self.bytes.len() as u64 {
            let (_, bytes, truncated) = self.read_redacted(0, limit, redactor);
            return (bytes, truncated);
        }
        let requested_head = (limit / 2).min(self.head.len());
        let safe_head = if self.end > self.head.len() as u64 {
            self.head.len().saturating_sub(redactor.max_pattern_bytes())
        } else {
            self.head.len()
        };
        let head_cap = requested_head.min(safe_head);
        let head_end = {
            let len = utf8_page_len(&self.head, 0, head_cap, self.end > self.head.len() as u64);
            if len > head_cap { 0 } else { len }
        };
        let mut output = redactor.redact_window(&self.head, 0, head_end);
        if safe_head < requested_head {
            output.extend_from_slice(b"[redacted]");
        }
        output.extend_from_slice(b"\n[truncated]\n");
        let tail_limit = limit.saturating_sub(requested_head);
        let raw_tail_start = self.end.saturating_sub(tail_limit as u64);
        let tail_start = self.align_tail_start(raw_tail_start);
        let adjusted_tail_limit = self.end.saturating_sub(tail_start) as usize;
        let (_, tail, _) = self.read_redacted(tail_start, adjusted_tail_limit, redactor);
        output.extend(tail);
        (output, true)
    }

    fn align_tail_start(&self, raw_start: u64) -> u64 {
        let ring_start = self.end.saturating_sub(self.bytes.len() as u64);
        let pos = raw_start.max(ring_start).min(self.end);
        let idx = (pos - ring_start) as usize;
        if idx == 0 || idx >= self.bytes.len() || (self.bytes[idx] & 0xC0) != 0x80 {
            return pos;
        }
        for back in 1..=3.min(idx) {
            let lead = idx - back;
            if (self.bytes[lead] & 0xC0) != 0x80 {
                let len = (self.bytes.len() - lead).min(4);
                let mut candidate = [0u8; 4];
                for (slot, byte) in candidate[..len].iter_mut().enumerate() {
                    *byte = self.bytes[lead + slot];
                }
                let valid_prefix = match std::str::from_utf8(&candidate[..len]) {
                    Ok(text) => text,
                    Err(err) => std::str::from_utf8(&candidate[..err.valid_up_to()]).unwrap_or(""),
                };
                if let Some(char_len) = valid_prefix.chars().next().map(char::len_utf8)
                    && lead + char_len > idx
                {
                    return ring_start + (lead + char_len) as u64;
                }
                break;
            }
        }
        pos
    }

    pub fn read(&self, offset: u64, limit: usize) -> (u64, Vec<u8>, bool) {
        let start = self.end.saturating_sub(self.bytes.len() as u64);
        let offset = offset.max(start).min(self.end);
        let bytes: Vec<_> = self
            .bytes
            .iter()
            .skip((offset - start) as usize)
            .take(limit)
            .copied()
            .collect();
        (offset + bytes.len() as u64, bytes, start > 0)
    }

    /// Re-apply the live scrub registry, including patterns registered after
    /// the output was captured. Read context around both pagination boundaries
    /// and align the page end to a UTF-8 character boundary.
    pub fn read_redacted(
        &self,
        offset: u64,
        limit: usize,
        redactor: &(impl TextRedactor + ?Sized),
    ) -> (u64, Vec<u8>, bool) {
        self.read_redacted_text(offset, limit, false, redactor)
    }

    /// Like `read_redacted`, with `stream_open` indicating that the backing
    /// process is still running so an incomplete UTF-8 prefix at the live ring
    /// tail should wait for its remaining bytes or stream EOF.
    pub fn read_redacted_text(
        &self,
        offset: u64,
        limit: usize,
        stream_open: bool,
        redactor: &(impl TextRedactor + ?Sized),
    ) -> (u64, Vec<u8>, bool) {
        let start = self.end.saturating_sub(self.bytes.len() as u64);
        let offset = offset.max(start).min(self.end);
        if limit == 0 || offset == self.end {
            return (offset, Vec::new(), start > 0);
        }
        let max_end = offset.saturating_add(limit.max(4) as u64).min(self.end);
        let padding = redactor.max_pattern_bytes() as u64;
        let context_start = offset.saturating_sub(padding).max(start);
        let context_end = max_end.saturating_add(padding.max(3)).min(self.end);
        let bytes = Zeroizing::new(
            self.bytes
                .iter()
                .skip((context_start - start) as usize)
                .take((context_end - context_start) as usize)
                .copied()
                .collect::<Vec<_>>(),
        );
        let skip = (offset - context_start) as usize;
        let at_ring_tail = context_end == self.end;
        let page_len = utf8_page_len(&bytes, skip, limit, stream_open && at_ring_tail);
        let end = offset + page_len as u64;
        // A discarded prefix can contain the beginning of a newly registered
        // secret. Hide the uncertain boundary rather than expose its suffix.
        let uncertain_end = if start > 0 {
            (start + padding).min(end)
        } else {
            offset
        };
        let mut output = if uncertain_end > offset {
            b"[redacted]".to_vec()
        } else {
            Vec::new()
        };
        output.extend(redactor.redact_window(
            &bytes,
            (offset.max(uncertain_end) - context_start) as usize,
            (end - context_start) as usize,
        ));
        (end, output, start > 0)
    }
}

/// Minimum UTF-8 byte length for general secret registration. Shorter values
/// (flags like `1`, `true`, ports, short words) and their derived encodings
/// collide heavily with ordinary command output and are never registered
/// through [`Redactor::register`].
pub const MIN_SECRET_BYTES: usize = 8;

/// Maximum UTF-8 byte length for any registered secret value.
pub const MAX_SECRET_BYTES: usize = 16_384;

pub trait TextRedactor {
    fn max_pattern_bytes(&self) -> usize;
    fn redact_window(&self, value: &[u8], start: usize, end: usize) -> Vec<u8>;
}

/// Borrowed composite view over two redactors (for example, the process-wide
/// session redactor and a job-scoped env redactor). Patterns from both sets
/// are matched in a single pass so overlapping secrets collapse cleanly and
/// lookahead covers the longest pattern in either set.
pub struct CombinedRedactor<'a> {
    first: &'a Redactor,
    second: &'a Redactor,
}

impl CombinedRedactor<'_> {
    pub fn max_pattern_bytes(&self) -> usize {
        self.first
            .max_pattern_bytes()
            .max(self.second.max_pattern_bytes())
    }

    pub fn redact_window(&self, value: &[u8], start: usize, end: usize) -> Vec<u8> {
        redact_window_sets(
            &[&self.first.patterns, &self.second.patterns],
            value,
            start,
            end,
        )
    }

    pub fn stream(&self, pending: &mut Zeroizing<Vec<u8>>, eof: bool) -> Vec<u8> {
        stream_sets(
            &[&self.first.patterns, &self.second.patterns],
            self.max_pattern_bytes(),
            pending,
            eof,
        )
    }

    pub fn redact(&self, value: &str) -> String {
        String::from_utf8_lossy(&self.redact_window(value.as_bytes(), 0, value.len())).into_owned()
    }
}

impl TextRedactor for Redactor {
    fn max_pattern_bytes(&self) -> usize {
        Redactor::max_pattern_bytes(self)
    }

    fn redact_window(&self, value: &[u8], start: usize, end: usize) -> Vec<u8> {
        Redactor::redact_window(self, value, start, end)
    }
}

impl TextRedactor for CombinedRedactor<'_> {
    fn max_pattern_bytes(&self) -> usize {
        CombinedRedactor::max_pattern_bytes(self)
    }

    fn redact_window(&self, value: &[u8], start: usize, end: usize) -> Vec<u8> {
        CombinedRedactor::redact_window(self, value, start, end)
    }
}

#[derive(Default)]
pub struct Redactor {
    patterns: Vec<Zeroizing<String>>,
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

fn redact_window_sets(
    sets: &[&[Zeroizing<String>]],
    value: &[u8],
    start: usize,
    end: usize,
) -> Vec<u8> {
    let start = start.min(value.len());
    let end = end.min(value.len()).max(start);
    if sets.iter().all(|patterns| patterns.is_empty()) {
        return value[start..end].to_vec();
    }
    let mut output = Vec::new();
    let mut covered_until = 0;
    let mut emitted = false;
    for index in 0..end {
        if index >= covered_until {
            emitted = false;
        }
        for patterns in sets {
            for pattern in *patterns {
                if value[index..].starts_with(pattern.as_bytes()) {
                    covered_until = covered_until.max(index + pattern.len());
                }
            }
        }
        if index >= start {
            if index < covered_until {
                if !emitted {
                    output.extend_from_slice(b"[redacted]");
                    emitted = true;
                }
            } else {
                output.push(value[index]);
            }
        }
    }
    output
}

fn stream_sets(
    sets: &[&[Zeroizing<String>]],
    max_pattern_bytes: usize,
    pending: &mut Zeroizing<Vec<u8>>,
    eof: bool,
) -> Vec<u8> {
    let mut cut = if eof {
        pending.len()
    } else {
        pending.len().saturating_sub(max_pattern_bytes)
    };
    let mut index = 0;
    while index < cut {
        for patterns in sets {
            for pattern in *patterns {
                if pending[index..].starts_with(pattern.as_bytes()) {
                    cut = cut.max(index + pattern.len());
                }
            }
        }
        index += 1;
    }
    let output = redact_window_sets(sets, pending, 0, cut);
    pending.drain(..cut);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_is_bounded_and_offsets_survive_truncation() {
        let mut ring = OutputRing::new(4);
        ring.push(b"0123456789");
        assert_eq!(ring.read(0, 2), (8, b"67".to_vec(), true));
        ring.push(b"ab");
        assert_eq!(ring.read(8, 4), (12, b"89ab".to_vec(), true));
        assert_eq!(ring.read(100, 4), (12, Vec::new(), true));
    }

    #[test]
    fn foreground_preserves_both_ends_within_budget_and_hides_uncertain_secret_edges() {
        let mut ring = OutputRing::with_head(64);
        ring.push(b"BEGIN");
        ring.push(&[b'x'; 200]);
        ring.push(b"END");
        assert!(ring.head.len() + ring.bytes.len() <= 64);
        assert_eq!(ring.total_bytes(), 208);
        let (summary, truncated) = ring.summary_redacted(20, &Redactor::default());
        assert!(truncated);
        assert!(summary.starts_with(b"BEGIN"));
        assert!(summary.ends_with(b"END"));
        assert_eq!(ring.read(198, 10).0, 208);

        let secret = "a-secret-longer-than-the-retained-head";
        let mut ring = OutputRing::with_head(64);
        ring.push(secret.as_bytes());
        ring.push(&[b'x'; 100]);
        // The fill may register after a command has already emitted the value.
        let mut redactor = Redactor::default();
        redactor.register(secret).unwrap();
        let (summary, _) = ring.summary_redacted(20, &redactor);
        assert!(summary.starts_with(b"[redacted]"));
        assert!(!String::from_utf8(summary).unwrap().contains("a-secret"));
    }

    #[test]
    fn streams_redact_values_split_at_every_chunk_boundary() {
        let mut redactor = Redactor::default();
        redactor.register("secret12").unwrap();
        let input = b"before secret12 after";
        for split in 0..=input.len() {
            let mut pending = Zeroizing::new(input[..split].to_vec());
            let mut output = redactor.stream(&mut pending, false);
            pending.extend_from_slice(&input[split..]);
            output.extend(redactor.stream(&mut pending, true));
            assert_eq!(output, b"before [redacted] after");
        }
    }

    #[test]
    fn pagination_and_overlapping_patterns_cannot_recover_a_login() {
        let mut redactor = Redactor::default();
        redactor.register("secret12").unwrap();
        redactor.register("redact12").unwrap();
        let bytes = b"prefix secret12 suffix";
        for start in 7..15 {
            assert_eq!(
                redactor.redact_window(bytes, start, start + 1),
                b"[redacted]"
            );
        }
        assert_eq!(redactor.redact("secret12"), "[redacted]");
    }

    #[test]
    fn previously_captured_job_output_is_scrubbed_across_page_and_ring_boundaries() {
        let mut ring = OutputRing::new(24);
        ring.push(b"prefix secret12 suffix");
        let mut redactor = Redactor::default();
        redactor.register("secret12").unwrap();
        for offset in 7..15 {
            assert_eq!(ring.read_redacted(offset, 1, &redactor).1, b"[redacted]");
        }
        let mut ring = OutputRing::new(4);
        ring.push(b"secret12");
        assert_eq!(ring.read_redacted(0, 4, &redactor).1, b"[redacted]");
    }

    #[test]
    fn login_values_and_common_encodings_are_scrubbed() {
        let mut redactor = Redactor::default();
        let secret = "synthetic/password+with spaces";
        redactor.register(secret).unwrap();
        for value in [
            secret.to_owned(),
            general_purpose::STANDARD.encode(secret),
            general_purpose::URL_SAFE_NO_PAD.encode(secret),
            hex::encode(secret),
            hex::encode_upper(secret),
            urlencoding::encode(secret).into_owned(),
        ] {
            assert_eq!(redactor.redact(&value), "[redacted]");
        }
        assert_eq!(redactor.redact("ordinary output"), "ordinary output");
    }

    #[test]
    fn utf8_page_len_keeps_multibyte_chars_intact_across_limits_and_preserves_invalid_bytes() {
        // Every 2-, 3-, and 4-byte UTF-8 character across every small and normal limit.
        let sample = "aé中🌿b班c";
        for limit in 1..=sample.len() + 2 {
            let mut offset = 0usize;
            let mut joined = String::new();
            let mut pages = 0;
            while offset < sample.len() {
                let len = utf8_page_len(sample.as_bytes(), offset, limit, false);
                assert!(len > 0, "limit={limit} offset={offset} stalled");
                let page = sample
                    .get(offset..offset + len)
                    .expect("valid UTF-8 char boundary");
                if limit >= 4 {
                    assert!(len <= limit, "limit={limit} offset={offset} len={len}");
                } else {
                    assert!(
                        len <= limit || page.chars().count() == 1,
                        "limit={limit} offset={offset} len={len} page={page:?}"
                    );
                }
                joined.push_str(page);
                offset += len;
                pages += 1;
                assert!(pages <= sample.len() + 1);
            }
            assert_eq!(joined, sample, "limit={limit}");
            assert_eq!(offset, sample.len(), "limit={limit}");
        }

        // Genuinely invalid UTF-8 preserves whole-buffer lossy decoding and never
        // turns invalid bytes into valid characters or hides them.
        let invalid_cases: &[&[u8]] = &[
            b"aaa\xFFtail",
            b"aaa\xC3tail",
            b"aaa\x80tail",
            b"aaa\xED\xA0\x80tail",
            b"aaa\xE4\xB8tail",
            b"aaa\xF0\x9F\x8Ctail",
            b"aaa\xE4",
            b"aaa\xF0\x9F",
            b"\xFFaaa\xE4\xB8\xADtail",
        ];
        for raw in invalid_cases {
            let expected = String::from_utf8_lossy(raw).into_owned();
            for limit in [4usize, 5, 6] {
                let mut offset = 0usize;
                let mut joined = String::new();
                while offset < raw.len() {
                    let len = utf8_page_len(raw, offset, limit, false);
                    assert!(len > 0 && len <= limit);
                    joined.push_str(&String::from_utf8_lossy(&raw[offset..offset + len]));
                    offset += len;
                }
                assert_eq!(joined, expected, "raw={raw:?} limit={limit}");
            }
            // Limit 1 must still make progress and never expand invalid bytes past limit.
            let mut offset = 0usize;
            while offset < raw.len() {
                let len = utf8_page_len(raw, offset, 1, false);
                assert!(len > 0);
                if std::str::from_utf8(&raw[offset..offset + len]).is_err() {
                    assert_eq!(len, 1, "invalid sequence must not expand past limit=1");
                }
                offset += len;
            }
            assert_eq!(offset, raw.len());
        }

        // Unfinished live stream holds back trailing incomplete UTF-8 until completion or EOF.
        let partial = b"hello\xF0\x9F";
        assert_eq!(utf8_page_len(partial, 0, 100, true), 5);
        assert_eq!(utf8_page_len(partial, 5, 100, true), 0);
        assert_eq!(utf8_page_len(partial, 5, 100, false), 2);
        assert_eq!(utf8_page_len(partial, 0, 0, false), 0);
    }

    #[test]
    fn output_ring_paging_and_summary_keep_utf8_and_redaction_boundaries_intact() {
        let mut ring = OutputRing::with_head(8192);
        let payload = format!("{}班{}🌿tail", "x".repeat(2999), "y".repeat(2998));
        ring.push(payload.as_bytes());
        let redactor = Redactor::default();
        let mut offset = 0u64;
        let mut collected = String::new();
        let mut offsets = Vec::new();
        while offset < ring.total_bytes() {
            let (next, chunk, truncated) = ring.read_redacted(offset, 3000, &redactor);
            assert!(!truncated);
            assert!(next > offset);
            offsets.push(next);
            collected.push_str(std::str::from_utf8(&chunk).expect("valid utf8 page"));
            offset = next;
        }
        assert_eq!(collected, payload);
        assert_eq!(offsets[0], 2999);

        // Limit smaller than one character makes progress with the full character
        // while still redacting a secret immediately following it.
        let mut small = OutputRing::with_head(1024);
        small.push("🌿SECRET_TAIL".as_bytes());
        let mut secret_redactor = Redactor::default();
        secret_redactor.register("SECRET_TAIL").unwrap();
        let (next, first, _) = small.read_redacted(0, 1, &secret_redactor);
        assert_eq!(next, 4);
        assert_eq!(std::str::from_utf8(&first).unwrap(), "🌿");
        let (next2, second, _) = small.read_redacted(next, 1, &secret_redactor);
        assert_eq!(next2, 5);
        assert_eq!(second, b"[redacted]");

        // Truncated foreground summary never splits UTF-8 at head or tail and never
        // expands head past redaction's safe_head bound.
        let mut long = OutputRing::with_head(8192);
        let text = format!(
            "{}班{}🌿{}",
            "h".repeat(1499),
            "m".repeat(2000),
            "t".repeat(1498)
        );
        long.push(text.as_bytes());
        let (summary, truncated) = long.summary_redacted(3000, &Redactor::default());
        assert!(truncated);
        let summary_text = std::str::from_utf8(&summary).expect("summary must be valid UTF-8");
        assert!(summary_text.starts_with(&"h".repeat(1499)));
        assert!(summary_text.contains("\n[truncated]\n"));
        assert!(summary_text.ends_with(&"t".repeat(1498)));

        let mut guarded = OutputRing::with_head(100);
        let secret = "12345678"; // percent-encoded form is 24 bytes -> safe_head = 25 - 24 = 1
        guarded.push("🌿".as_bytes());
        guarded.push(secret.as_bytes());
        guarded.push(&[b'z'; 100]);
        let mut r = Redactor::default();
        r.register(secret).unwrap();
        assert_eq!(r.max_pattern_bytes(), 24);
        let (summary, _) = guarded.summary_redacted(20, &r);
        let summary_text = std::str::from_utf8(&summary).unwrap();
        assert!(summary_text.starts_with("[redacted]"));
        assert!(!summary_text.contains(secret));
    }

    #[test]
    fn short_values_and_their_encodings_are_not_registered() {
        let mut redactor = Redactor::default();
        for short in ["", "1", "0", "true", "false", "staging", "1234567"] {
            redactor.register(short).unwrap();
        }
        assert!(redactor.is_empty());
        assert_eq!(redactor.byte_len(), 0);
        assert_eq!(redactor.max_pattern_bytes(), 0);
        let sample = "2026-12-11 total 1100 item 31 MQ %31 true false staging 1234567";
        assert_eq!(redactor.redact(sample), sample);

        assert!(
            redactor
                .register(&"x".repeat(MAX_SECRET_BYTES + 1))
                .is_err()
        );

        let min_secret = "12345678";
        redactor.register(min_secret).unwrap();
        assert!(!redactor.is_empty());
        assert_eq!(redactor.redact(min_secret), "[redacted]");
        assert_eq!(
            redactor.redact(&general_purpose::STANDARD.encode(min_secret)),
            "[redacted]"
        );
        assert_eq!(redactor.redact(&hex::encode(min_secret)), "[redacted]");
        assert_eq!(redactor.redact(sample), sample);

        // Node-injected credentials such as 6-digit TOTP codes still register.
        let mut cred = Redactor::default();
        assert!(cred.register_credential("").is_err());
        cred.register_credential("287082").unwrap();
        assert_eq!(cred.redact("code 287082 done"), "code [redacted] done");
        assert_eq!(
            cred.redact(&general_purpose::STANDARD.encode("287082")),
            "[redacted]"
        );
        assert_eq!(cred.redact(&hex::encode("287082")), "[redacted]");
    }

    #[test]
    fn combined_redactor_scrubs_overlapping_and_split_patterns_from_both_sets() {
        let mut session = Redactor::default();
        session.register("alpha_shared").unwrap();
        let mut job_env = Redactor::default();
        job_env.register("shared_omega").unwrap();
        let combined = session.combined(&job_env);

        // Overlapping patterns across both redactors collapse into one [redacted].
        assert_eq!(
            combined.redact("pre alpha_shared_omega post"),
            "pre [redacted] post"
        );

        // Chunk splits hold back lookahead for patterns in either redactor.
        let input = b"a alpha_shared b shared_omega c";
        for split in 0..=input.len() {
            let mut pending = Zeroizing::new(input[..split].to_vec());
            let mut output = combined.stream(&mut pending, false);
            pending.extend_from_slice(&input[split..]);
            output.extend(combined.stream(&mut pending, true));
            assert_eq!(output, b"a [redacted] b [redacted] c");
        }

        // OutputRing redacts using both sets without mutating the session redactor.
        let mut ring = OutputRing::with_head(128);
        ring.push(b"x alpha_shared y shared_omega z");
        let (_, page, _) = ring.read_redacted(0, 128, &combined);
        assert_eq!(page, b"x [redacted] y [redacted] z");
        assert_eq!(session.redact("shared_omega"), "shared_omega");
    }
}
