use super::*;

#[test]
fn reservation_bound_covers_stored_patterns() {
    let registry = Registry::default();
    assert_eq!(maximum_pattern_bytes(MAX_SECRET_BYTES), 191_148);
    for len in [8, 9, 10, 8_191, 8_192, 8_193, 16_382, 16_383, 16_384] {
        for pattern in ["aB0", "中文", "📦🙂", "Aa0中文🙂\n\"\u{0001}-%_"] {
            let repeated = pattern.repeat(len / pattern.len() + 1);
            let boundary = repeated.floor_char_boundary(len);
            let value = format!("{}{}", &repeated[..boundary], "a".repeat(len - boundary));
            let cost: usize = registry
                .additions(&value)
                .iter()
                .map(|p| p.text.len())
                .sum();
            assert!(cost <= maximum_pattern_bytes(len));
        }
    }
}

#[test]
fn competing_general_writers_leave_two_reservations_available_for_commit() {
    let mut redactor = Redactor::default();
    let mut first = Some(redactor.reserve_field(MAX_SECRET_BYTES).unwrap());
    let mut second = Some(redactor.reserve_field(MAX_SECRET_BYTES).unwrap());
    let filled = (0..128).any(|index| {
        let value = format!("{index:04}{}", "📦".repeat(4_000));
        redactor.register(&value) == Err("scrub registry full")
    });
    assert!(filled, "fill reached the unreserved general budget");
    let field = "field protected by reservation";
    redactor
        .register_credential("independent credential")
        .unwrap();
    redactor.finish_field(&mut first, field).unwrap();
    assert!(first.is_none());
    let committed = redactor.byte_len();
    redactor.finish_field(&mut second, field).unwrap();
    assert!(second.is_none());
    assert_eq!(redactor.byte_len(), committed);
    assert_eq!(redactor.reserved, 0);
    assert!(redactor.redact(field) == "[redacted]");
}

#[test]
fn exact_budget_counts_reservations_only_against_owner_text() {
    let cost = maximum_pattern_bytes(MAX_SECRET_BYTES);
    let mut redactor = Redactor::default();
    redactor.general.bytes = OWNER_PATTERN_BYTES - cost + 1;
    assert!(redactor.reserve_field(MAX_SECRET_BYTES).is_err());
    redactor.general.bytes -= 1;
    let mut reservation = Some(redactor.reserve_field(MAX_SECRET_BYTES).unwrap());
    assert_eq!(
        redactor.general.bytes + redactor.reserved,
        OWNER_PATTERN_BYTES
    );
    assert!(redactor.register("new general pattern").is_err());
    redactor
        .register_credential("independent credential")
        .unwrap();
    redactor.finish_field(&mut reservation, "small").unwrap();
    assert_eq!(redactor.general.bytes, OWNER_PATTERN_BYTES - cost);
    assert_eq!(redactor.reserved, 0);
    redactor.register("new general pattern").unwrap();
}

#[test]
fn rejected_commit_preserves_the_field_handle_and_accounting() {
    let mut owner = Redactor::default();
    let mut other = Redactor::default();
    let mut reservation = Some(owner.reserve_field(MIN_SECRET_BYTES).unwrap());
    let held = owner.reserved;
    assert!(other.finish_field(&mut reservation, "abcdefgh").is_err());
    assert!(
        owner
            .finish_field(&mut reservation, "too long for the handle")
            .is_err()
    );
    assert!(reservation.is_some());
    assert_eq!(owner.reserved, held);
    assert_eq!(owner.byte_len(), 0);
    assert_eq!(other.byte_len(), 0);
    owner.clear();
    let mut current = Some(owner.reserve_field(MIN_SECRET_BYTES).unwrap());
    assert!(owner.finish_field(&mut reservation, "abcdefgh").is_err());
    assert!(reservation.is_some());
    assert_eq!(owner.reserved, held);
    owner.finish_field(&mut current, "abcdefgh").unwrap();
    assert!(owner.redact("abcdefgh") == "[redacted]");
}
