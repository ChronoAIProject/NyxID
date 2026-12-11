use base64::{Engine, engine::general_purpose};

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
