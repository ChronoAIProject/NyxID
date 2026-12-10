use super::*;

#[test]
fn bound_covers_all_existing_encodings() {
    let registry = Redactor::default();
    let alphabet = "Aa0中文🙂\n\"\u{0001}-%_";
    assert_eq!(maximum_pattern_bytes(MAX_SECRET_BYTES), 365_920);
    for len in [0, 7, 8, 8_192, 16_384] {
        for pattern in ["aB0", "中文", "📦🙂", alphabet] {
            let repeated = pattern.repeat(len / pattern.len() + 1);
            let boundary = repeated.floor_char_boundary(len);
            let value = format!("{}{}", &repeated[..boundary], "a".repeat(len - boundary));
            let cost: usize = registry.additions(&value).iter().map(|v| v.len()).sum();
            assert!(cost <= maximum_pattern_bytes(len));
        }
    }
}

#[test]
fn field_reservations_exclude_other_writers_and_commit_atomically() {
    let mut registry = Redactor::default();
    let mut first = Some(registry.reserve_field(MAX_SECRET_BYTES).unwrap());
    let mut second = Some(registry.reserve_field(MAX_SECRET_BYTES).unwrap());
    assert!(registry.reserve_field(MAX_SECRET_BYTES).is_err());
    let field = "箱🙂".repeat(2_000);
    let other = format!("D{}", "箱📦".repeat(2_000));
    registry.register_credential(&other).unwrap();
    let committed = registry.byte_len();
    let extra = format!("R{}", "箱🎁".repeat(2_000));
    assert!(registry.register(&extra).is_err());
    assert!(registry.register_credential(&extra).is_err());
    assert_eq!(registry.byte_len(), committed);
    registry.finish_field(&mut first, &field).unwrap();
    assert!(first.is_none());
    let before = registry.byte_len();
    registry.finish_field(&mut second, &field).unwrap();
    assert_eq!(registry.byte_len(), before);
    assert_eq!(registry.redact(&field), "[redacted]");
    assert_eq!(registry.redact(&other), "[redacted]");
}

#[test]
fn exact_capacity_and_overflow_are_distinct() {
    let reservation_cost = maximum_pattern_bytes(MAX_SECRET_BYTES);
    let mut registry = Redactor {
        bytes: REGISTRY_CAPACITY - reservation_cost + 1,
        ..Default::default()
    };
    assert!(registry.reserve_field(MAX_SECRET_BYTES).is_err());
    registry.bytes -= 1;
    let mut reservation = Some(registry.reserve_field(MAX_SECRET_BYTES).unwrap());
    assert_eq!(registry.byte_len() + registry.reserved, REGISTRY_CAPACITY);
    assert!(registry.register_credential("small").is_err());
    registry.finish_field(&mut reservation, "").unwrap();
    assert_eq!(registry.reserved, 0);
    assert!(registry.register_credential("small").is_ok());
}

#[test]
fn foreign_registry_cannot_take_the_reservation() {
    let mut owner = Redactor::default();
    let mut other = Redactor::default();
    let mut reservation = Some(owner.reserve_field(MAX_SECRET_BYTES).unwrap());
    let mut foreign = Some(other.reserve_field(MAX_SECRET_BYTES).unwrap());
    assert!(
        other
            .finish_field(&mut reservation, "field-example")
            .is_err()
    );
    assert!(reservation.is_some());
    assert_eq!(other.byte_len(), 0);
    owner
        .finish_field(&mut reservation, "field-example")
        .unwrap();
    other.finish_field(&mut foreign, "").unwrap();
    assert_eq!(owner.redact("field-example"), "[redacted]");
    assert_eq!(other.reserved, 0);
}
