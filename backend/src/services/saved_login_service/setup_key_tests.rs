use super::*;

const SHORT: &str = "GEZDGNBVGY3TQOJQ";
const GROUPED: &str = "gezd gnbv gy3t qojq";
const WHEN: u64 = 1_234_567_890;

// Computed independently with Python base64.b32decode, hmac.digest and
// RFC 4226 dynamic truncation, for the issue's synthetic 10-byte setup key.
#[test]
fn pasted_setup_keys_match_independent_codes_only_for_saved_logins() {
    for text in [
        SHORT,
        GROUPED,
        "  GeZd-GnbV gy3t-QOJQ==  ",
        "gezd\tgnbv\ngy3t qojq",
    ] {
        let (_, stored) = parse_totp(text).unwrap();
        assert!(stored.as_str() == SHORT);
        assert!(one_time_code(text, WHEN).unwrap().as_str() == "919219");
        assert!(one_time_code(&stored, WHEN).unwrap().as_str() == "919219");
    }
    assert!(crate::services::mfa_service::validate_factor_seed(SHORT.as_bytes(), "owner").is_err());
    for encoded in ["gezd+gnbv-gy3t%20qojq%3D%3D", GROUPED, SHORT] {
        let uri = format!(
            "otpauth://totp/My%20Site:user?period=60&secret={encoded}&issuer=My+Site&algorithm=SHA256&digits=8&extra=ok"
        );
        let (_, stored) = parse_totp(&uri).unwrap();
        assert!(stored.contains(&format!("secret={SHORT}&")));
        for value in [uri.as_str(), stored.as_str()] {
            assert!(one_time_code(value, WHEN).unwrap().as_str() == "15033529");
        }
    }
}

#[test]
fn padded_keys_and_legacy_values_preserve_the_same_codes() {
    let full = "GEZDGNBVGY3TQOJQGEZDGNBVGY";
    let padded = "gezd-gnbv gy3t qojq gezd gnbv gy======";
    for text in [full, padded] {
        let (_, stored) = parse_totp(text).unwrap();
        assert!(stored.as_str() == full);
        assert!(one_time_code(text, WHEN).unwrap().as_str() == "886215");
    }
    let uri = format!("otpauth://totp/test?secret={full}%3D%3D%3D%3D%3D%3D");
    let (_, stored) = parse_totp(&uri).unwrap();
    assert!(stored.ends_with(full));
    assert!(one_time_code(&uri, WHEN).unwrap().as_str() == "886215");
    // The original decoder ignored trailing bits in some already saved keys.
    let legacy = format!("{full}A");
    assert!(one_time_code(&legacy, WHEN).unwrap().as_str() == "886215");
}

#[test]
fn invalid_setup_text_never_reaches_errors_or_code_generation() {
    for text in [
        "",
        "----  ===",
        "123456",
        "this is not a key!",
        "GEZDGNBVGY3TQOJ",
        "GEZDGNBVGY3TQOJQA",
        "GEZDGNBV=GY3TQOJQ",
        "GEZDGNBVGY3TQOJ0",
        "otpauth://totp/test?other=GEZDGNBVGY3TQOJQ",
        "otpauth://hotp/test?secret=GEZDGNBVGY3TQOJQ",
        "otpauth://totp/test?secret=GEZDGNBVGY3TQOJQ&period=0",
        "otpauth://totp/test?secret=GEZDGNBVGY3TQOJQ&digits=10",
        "otpauth://totp/test?secret=GEZDGNBVGY3TQOJQ&algorithm=bogus",
        "otpauth://totp/A:test?secret=GEZDGNBVGY3TQOJQ&issuer=B",
        "otpauth://totp/test?secret=GEZDGNBVGY3TQOJQ&secret=GEZDGNBVGY3TQOJQ",
        &format!("{SHORT}{}", " ".repeat(MAX_TOTP_BYTES + 1 - SHORT.len())),
    ] {
        let Err(err) = one_time_code(text, WHEN) else {
            panic!("invalid setup key accepted");
        };
        assert!(matches!(err, AppError::ValidationError(_)));
        assert!(format!("{err:?}") == format!("{:?}", invalid_totp()));
        assert!(err.to_string() == invalid_totp().to_string());
    }
    assert!(one_time_code(&"A".repeat(MAX_TOTP_BYTES), WHEN).is_ok());
}

#[tokio::test]
async fn encrypted_replacement_stays_readable_by_the_previous_parser() {
    let db = crate::test_utils::connect_transaction_test_database("saved_login_setup_key").await;
    let keys = crate::test_utils::test_encryption_keys();
    let owner = uuid::Uuid::new_v4().to_string();
    db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
        .insert_one(crate::test_utils::test_user(
            &owner,
            crate::models::user::UserType::Person,
        ))
        .await
        .unwrap();
    let mut input = super::tests::input("owner");
    input.totp_secret = Some(Zeroizing::new(GROUPED.into()));
    let login = put(&db, &keys, &owner, &owner, None, input).await.unwrap();
    assert!(
        materialize(&keys, &login, "one_time_code", WHEN)
            .await
            .unwrap()
            .as_str()
            == "919219"
    );
    let grouped = format!("{GROUPED}-{GROUPED}=");
    for value in [
        grouped.clone(),
        format!("otpauth://totp/test?secret={grouped}&digits=8"),
    ] {
        let mut input = super::tests::input("owner");
        input.totp_secret = Some(Zeroizing::new(value));
        let saved = put(&db, &keys, &owner, &owner, Some(&login.id), input)
            .await
            .unwrap();
        let bytes = decrypt_field(
            &keys,
            &saved,
            "totp_secret_encrypted",
            saved.totp_secret_encrypted.as_ref().unwrap(),
        )
        .await
        .unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        let previous = if text.starts_with("otpauth://") {
            Totp::from_url(text).unwrap()
        } else {
            Builder::new()
                .with_secret(Secret::try_from_base32(text).unwrap())
                .build()
                .unwrap()
        };
        assert!(
            previous.generate(59).to_string()
                == *materialize(&keys, &saved, "one_time_code", 59)
                    .await
                    .unwrap()
        );
        assert!(text.contains(&SHORT.repeat(2)));
    }
    db.drop().await.unwrap();
}
