use super::{redactor::INDEX_PREFIX_BYTES, *};
use std::time::Instant;

fn handover(field: usize) -> String {
    (0..405)
        .map(|line| format!("{field:03}/{line:03} 交接记录已核对\n"))
        .collect()
}

#[test]
fn handover_footprint_and_repeat() {
    let mut registry = Redactor::default();
    let value = handover(1);
    registry.register(&value).unwrap();
    let bytes = registry.byte_len();
    eprintln!("{} input bytes, {bytes} pattern bytes", value.len());
    assert!((10_000..13_000).contains(&value.len()));
    assert!(bytes < 12 * value.len());
    registry.register(&value).unwrap();
    assert_eq!(registry.byte_len(), bytes);
}

#[test]
fn credential_and_owner_budgets_are_independent() {
    for fill_credentials in [false, true] {
        let mut registry = Redactor::default();
        let mut field = 0;
        let refused = loop {
            let candidate = handover(field);
            let registration = if fill_credentials {
                registry.register_credential(&candidate)
            } else {
                registry.register(&candidate)
            };
            if registration == Err("scrub registry full") {
                break candidate;
            }
            registration.unwrap();
            field += 1;
        };
        if fill_credentials {
            registry.register(&refused).unwrap();
        } else {
            registry.register_credential(&refused).unwrap();
        }
        assert_eq!(registry.redact(&refused), "[redacted]");
        assert_eq!(registry.redact(&handover(0)), "[redacted]");
    }
}

#[test]
#[ignore = "release-mode full-registry scan measurement"]
fn full_registry_scan() {
    // MAX_MCP_LINE in the node's cua reader bounds the largest computer response.
    const WINDOW: usize = 12 * 1024 * 1024;
    let mut registry = Redactor::default();
    let mut fields = 0;
    while registry.register(&handover(fields)).is_ok() {
        fields += 1;
    }
    // Fill the last partial field's space down to the minimum registration size.
    for len in [1024, 64, 8] {
        for index in 0.. {
            let value = format!("{index:08x}{}", "x".repeat(len - 8));
            if registry.register(&value).is_err() {
                break;
            }
        }
    }
    let owner_bytes = registry.byte_len();
    // Also exercise a full credential lane in the same scan.
    for len in [8192, 256, 8] {
        for index in 0.. {
            let value = format!("C{index:07x}{}", "Y".repeat(len - 8));
            if registry.register_credential(&value).is_err() {
                break;
            }
        }
    }
    let value = handover(0);
    let line = b"row 001: status available, view updated\n";
    let mut input = line.repeat(WINDOW.div_ceil(line.len()));
    input.truncate(WINDOW);
    let mid = WINDOW / 2;
    input[mid..mid + value.len()].copy_from_slice(value.as_bytes());
    let mut expected = input.clone();
    expected.splice(mid..mid + value.len(), *b"[redacted]");
    eprintln!(
        "{fields} fields, {owner_bytes} owner bytes, {} total pattern bytes, {WINDOW} scan bytes",
        registry.byte_len()
    );
    for _ in 0..5 {
        let start = Instant::now();
        let output = registry.redact_window(std::hint::black_box(&input), 0, WINDOW);
        let elapsed = start.elapsed();
        assert_eq!(output.as_slice(), expected.as_slice());
        eprintln!("scan {elapsed:?}");
    }
}

#[test]
fn exact_and_encoded_forms_preserve_literal_case_and_base64_padding() {
    let value = "Zz>\u{ffff}/Hi?";
    let mut registry = Redactor::default();
    registry.register_credential(value).unwrap();
    for spelling in [
        value,
        "Wno+77+/L0hpPw==",
        "Wno+77+/L0hpPw",
        "Wno-77-_L0hpPw==",
        "Wno-77-_L0hpPw",
        "5a7a3eefbfbf2f48693f",
        "5A7A3EEFBFBF2F48693F",
        "%5A%7A%3E%EF%BF%BF%2F%48%69%3F",
        "%5a%7a%3e%ef%bf%bf%2f%48%69%3f",
        "%5a%7A%3E%eF%Bf%bf%2F%48%69%3F",
        "Zz%3E%EF%BF%BF%2FHi%3F",
        "Zz%3e%ef%bf%bf%2fHi%3f",
        "Zz%3e%EF%bF%bf%2FHi%3f",
    ] {
        assert_eq!(registry.redact(spelling), "[redacted]");
    }
    for different in [
        "zz>\u{ffff}/Hi?",
        "wno+77+/L0hpPw==",
        "zz%3E%EF%BF%BF%2FHi%3F",
    ] {
        assert_eq!(registry.redact(different), different);
    }

    let mut one = Redactor::default();
    one.register_credential("A").unwrap();
    assert_eq!(one.max_pattern_bytes(), 4);
    assert_eq!(one.redact("QQ==QQ=="), "[redacted][redacted]");
}

#[test]
fn long_encoded_patterns_span_page_and_stream_boundaries() {
    let secret = "界".repeat(MAX_SECRET_BYTES / 3);
    let mut registry = Redactor::default();
    registry.register(&secret).unwrap();
    let encoded = urlencoding::encode(&secret);
    let padding = registry.max_pattern_bytes();
    assert_eq!(padding, encoded.len());
    let text = format!("{}{}{}", ".".repeat(padding), encoded, "!".repeat(padding));
    let expected = format!("{}[redacted]{}", ".".repeat(padding), "!".repeat(padding));
    for split in [padding - 1, padding + 1, 2 * padding - 1, 2 * padding + 1] {
        let mut pending = Zeroizing::new(text.as_bytes()[..split].to_vec());
        let mut output = registry.stream(&mut pending, false);
        pending.extend_from_slice(&text.as_bytes()[split..]);
        output.extend(registry.stream(&mut pending, true));
        assert_eq!(output, expected.as_bytes());
    }
    let mut ring = OutputRing::new(text.len());
    ring.push(text.as_bytes());
    assert_eq!(
        ring.read_redacted(padding as u64 - 1, 2, &registry).1,
        b".[redacted]"
    );
    assert_eq!(
        ring.read_redacted((2 * padding - 1) as u64, 2, &registry).1,
        b"[redacted]!"
    );
}

#[test]
fn same_prefix_and_overlaps_across_a_scan_block() {
    let prefix = "p".repeat(INDEX_PREFIX_BYTES);
    let first = format!("{prefix}FirstField");
    let second = format!("{prefix}OtherField");
    let similar = format!("{prefix}ThirdField");
    let mut registry = Redactor::default();
    registry.register(&first).unwrap();
    registry.register(&second).unwrap();
    registry.register_credential("Field After").unwrap();
    let lead = ".".repeat(32 * 1024 - 5);
    let input = format!("{lead}{first} After{second}|{similar}");
    assert_eq!(
        registry.redact(&input),
        format!("{lead}[redacted][redacted]|{similar}")
    );
}
