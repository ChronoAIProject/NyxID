use std::collections::VecDeque;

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
/// contribute to the same hidden intervals, and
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
        redact_window_sets(&[self.first, self.second], value, start, end)
    }

    pub fn stream(&self, pending: &mut Zeroizing<Vec<u8>>, eof: bool) -> Vec<u8> {
        stream_sets(
            &[self.first, self.second],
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

mod redactor;
pub use redactor::{RedactionReservation, Redactor};
use redactor::{redact_window_sets, stream_sets};

#[cfg(test)]
mod registry_tests;
#[cfg(test)]
mod tests;
