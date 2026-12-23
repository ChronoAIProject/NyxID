#[test]
fn aes_cbc_event_with_pkcs7_padding() {
    let event = super::decrypt_event_body(
        "fixture",
        "CQkJCQkJCQkJCQkJCQkJCQU00lOB1WTnXFZWpV7Nsf44xFaGgDA33JUnNUFEY4mj",
    )
    .unwrap();
    assert_eq!(event, br#"{"event":"fixture"}"#);
}
