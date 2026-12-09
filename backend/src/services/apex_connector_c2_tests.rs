//! C2 regressions: deterministic writer races and imported signing identities.
use super::{apex_oauth_service, client_assertion_service, provider_service};
use crate::{
    errors::AppError,
    models::provider_config::{COLLECTION_NAME, ProviderConfig},
};
use mongodb::{
    Database,
    bson::{self, doc},
};
use p256::{
    SecretKey,
    pkcs8::{EncodePrivateKey, LineEnding},
};
use zeroize::Zeroizing;

async fn ordinary(db: &Database) -> ProviderConfig {
    let provider: ProviderConfig = bson::from_document(doc! {
        "_id":uuid::Uuid::new_v4().to_string(), "slug":"fake-apex-c2", "name":"Fake APEX C2",
        "provider_type":"oauth2", "credential_mode":"user", "is_active":false,
        "authorization_url":"https://fixture.example/authorize", "token_url":"https://fixture.example/token",
        "supports_pkce":true, "created_by":"fixture", "created_at":bson::DateTime::now(), "updated_at":bson::DateTime::now()
    }).unwrap();
    db.collection::<ProviderConfig>(COLLECTION_NAME)
        .insert_one(&provider)
        .await
        .unwrap();
    provider
}
fn activation() -> provider_service::ProviderUpdateInput {
    provider_service::ProviderUpdateInput {
        apex_profile: Some(
            serde_json::from_value(serde_json::json!({"environment":"sandbox","resources":[]}))
                .unwrap(),
        ),
        credential_mode: Some("admin".into()),
        token_endpoint_auth_method: Some("private_key_jwt".into()),
        rotate_apex_signing_key: Some(true),
        ..Default::default()
    }
}
async fn raw(db: &Database, id: &str) -> bson::Document {
    db.collection::<bson::Document>(COLLECTION_NAME)
        .find_one(doc! {"_id":id})
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn apex_activation_fences_both_write_orders_even_with_identical_timestamps() {
    let db = crate::test_utils::connect_transaction_test_database("apex_activation_c2").await;
    let keys = std::sync::Arc::new(crate::test_utils::test_encryption_keys());
    for clear in [false, true] {
        let provider = ordinary(&db).await;
        let gate = provider_service::apex_update_test_gate::hold(&provider.id);
        let (d, k, id) = (db.clone(), keys.clone(), provider.id.clone());
        let pending = tokio::spawn(async move {
            provider_service::update_provider(
                &d,
                &k,
                &id,
                provider_service::ProviderUpdateInput {
                    token_url: (!clear).then(|| "https://fixture.example/changed".into()),
                    clear_client_credentials: clear.then_some(true),
                    ..Default::default()
                },
            )
            .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), gate.entered.notified())
            .await
            .unwrap();
        provider_service::update_provider(&db, &keys, &provider.id, activation())
            .await
            .unwrap();
        let activated = raw(&db, &provider.id).await;
        gate.release.notify_one();
        assert!(matches!(pending.await.unwrap(), Err(AppError::Conflict(_))));
        assert_eq!(raw(&db, &provider.id).await, activated);
    }
    let provider = ordinary(&db).await;
    let before = raw(&db, &provider.id).await;
    let gate = provider_service::apex_update_test_gate::hold(&provider.id);
    let (d, k, id) = (db.clone(), keys.clone(), provider.id.clone());
    let pending =
        tokio::spawn(
            async move { provider_service::update_provider(&d, &k, &id, activation()).await },
        );
    tokio::time::timeout(std::time::Duration::from_secs(10), gate.entered.notified())
        .await
        .unwrap();
    provider_service::update_provider(
        &db,
        &keys,
        &provider.id,
        provider_service::ProviderUpdateInput {
            token_url: Some("https://fixture.example/changed".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // Force identical timestamps: the actual changed auth snapshot must fence activation.
    db.collection::<bson::Document>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":&provider.id},
            doc! {"$set":{"updated_at":before.get("updated_at").unwrap()}},
        )
        .await
        .unwrap();
    let changed = raw(&db, &provider.id).await;
    gate.release.notify_one();
    assert!(matches!(pending.await.unwrap(), Err(AppError::Conflict(_))));
    assert_eq!(raw(&db, &provider.id).await, changed);
    assert!(changed.get("apex_profile").is_none());
    assert!(
        changed
            .get("client_signing_key_encrypted")
            .is_none_or(|v| v == &bson::Bson::Null)
    );
    crate::test_utils::drop_test_database(&db).await;
}

#[tokio::test]
async fn apex_activation_invalidates_authorization_snapshot_in_the_same_timestamp() {
    let db = crate::test_utils::connect_transaction_test_database("apex_auth_snapshot_c2").await;
    let keys = crate::test_utils::test_encryption_keys();
    for clear in [false, true] {
        let provider = ordinary(&db).await;
        let (_, authorized) = provider_service::observe_provider(&db, &provider.id)
            .await
            .unwrap();
        provider_service::update_provider(&db, &keys, &provider.id, activation())
            .await
            .unwrap();
        db.collection::<bson::Document>(COLLECTION_NAME)
            .update_one(
                doc! {"_id":&provider.id},
                doc! {"$set":{"updated_at":authorized.get("updated_at").unwrap()}},
            )
            .await
            .unwrap();
        let activated = raw(&db, &provider.id).await;
        let stale = provider_service::update_provider_if_observed(
            &db,
            &keys,
            &provider.id,
            provider_service::ProviderUpdateInput {
                token_url: (!clear).then(|| "https://fixture.example/changed".into()),
                clear_client_credentials: clear.then_some(true),
                ..Default::default()
            },
            authorized,
        )
        .await;
        assert!(matches!(stale, Err(AppError::Conflict(_))));
        assert_eq!(raw(&db, &provider.id).await, activated);
    }
    crate::test_utils::drop_test_database(&db).await;
}

#[tokio::test]
async fn apex_effective_https_configuration_is_checked_at_bootstrap_and_edits() {
    let db = crate::test_utils::connect_transaction_test_database("apex_https_c2").await;
    let keys = crate::test_utils::test_encryption_keys();
    for field in ["authorization_url", "token_url"] {
        let provider = ordinary(&db).await;
        db.collection::<bson::Document>(COLLECTION_NAME)
            .update_one(
                doc! {"_id":&provider.id},
                doc! {"$set":{field:"http://fixture.example/plaintext"}},
            )
            .await
            .unwrap();
        let before = raw(&db, &provider.id).await;
        assert!(
            provider_service::update_provider(&db, &keys, &provider.id, activation())
                .await
                .is_err()
        );
        assert_eq!(raw(&db, &provider.id).await, before);
        db.collection::<bson::Document>(COLLECTION_NAME)
            .update_one(
                doc! {"_id":&provider.id},
                doc! {"$set":{field:"https://fixture.example/secure"}},
            )
            .await
            .unwrap();
        provider_service::update_provider(&db, &keys, &provider.id, activation())
            .await
            .unwrap();
        let before = raw(&db, &provider.id).await;
        let mut update = provider_service::ProviderUpdateInput::default();
        if field == "token_url" {
            update.token_url = Some("http://fixture.example/token".into());
        } else {
            update.authorization_url = Some("http://fixture.example/authorize".into());
        }
        assert!(
            provider_service::update_provider(&db, &keys, &provider.id, update)
                .await
                .is_err()
        );
        assert_eq!(raw(&db, &provider.id).await, before);
    }
    crate::test_utils::drop_test_database(&db).await;
}

#[tokio::test]
async fn apex_import_rejections_noop_rotation_and_private_canary() {
    let db = crate::test_utils::connect_transaction_test_database("apex_import_c2").await;
    let keys = crate::test_utils::test_encryption_keys();
    let provider = ordinary(&db).await;
    let key = SecretKey::random(&mut rand::rngs::OsRng);
    let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap();
    let kid = client_assertion_service::public_jwk(&key)["kid"]
        .as_str()
        .unwrap()
        .to_owned();
    let canary = pem.lines().nth(1).unwrap();
    let mut update = activation();
    update.rotate_apex_signing_key = None;
    update.client_signing_key_pem = Some(pem.to_string().into());
    update.expected_signing_kid = Some(kid.clone());
    use tracing::instrument::WithSubscriber;
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .without_time()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(log.reopen().unwrap())
            .finish(),
    );
    let imported = provider_service::update_provider(&db, &keys, &provider.id, update)
        .with_subscriber(subscriber.clone())
        .await
        .unwrap();
    assert!(!imported.is_active);
    assert_eq!(imported.client_assertion.as_ref().unwrap().signing_kid, kid);
    let before = raw(&db, &provider.id).await;
    provider_service::update_provider(
        &db,
        &keys,
        &provider.id,
        provider_service::ProviderUpdateInput {
            client_signing_key_pem: Some(pem.to_string().into()),
            expected_signing_kid: Some(kid.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        raw(&db, &provider.id).await,
        before,
        "same-key import is byte-for-byte no-op"
    );
    let second = SecretKey::random(&mut rand::rngs::OsRng);
    let second_pem = second.to_pkcs8_pem(LineEnding::LF).unwrap();
    let second_kid = client_assertion_service::public_jwk(&second)["kid"]
        .as_str()
        .unwrap()
        .to_owned();
    let rsa = rsa::RsaPrivateKey::new(&mut rand::rngs::OsRng, 1024)
        .unwrap()
        .to_pkcs8_pem(LineEnding::LF)
        .unwrap();
    let p384 = Zeroizing::new(
        rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384)
            .unwrap()
            .serialize_pem(),
    );
    let ed = Zeroizing::new(
        rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519)
            .unwrap()
            .serialize_pem(),
    );
    use p256::pkcs8::EncodePublicKey;
    let public = key.public_key().to_public_key_pem(LineEnding::LF).unwrap();
    let invalid = vec![
        (pem.to_string(), None),
        (pem.to_string(), Some("wrong-kid".into())),
        (rsa.to_string(), Some(kid.clone())),
        (p384.to_string(), Some(kid.clone())),
        (ed.to_string(), Some(kid.clone())),
        (public, Some(kid.clone())),
        (
            pem.replace("PRIVATE KEY", "ENCRYPTED PRIVATE KEY"),
            Some(kid.clone()),
        ),
        (
            format!("{}{}", pem.as_str(), pem.as_str()),
            Some(kid.clone()),
        ),
        (format!("{}trailing", pem.as_str()), Some(kid.clone())),
        ("x".repeat(8193), Some(kid.clone())),
        (second_pem.to_string(), Some(second_kid.clone())),
    ];
    for (invalid_pem, expected) in invalid {
        let request: crate::handlers::providers::UpdateProviderRequest = serde_json::from_value(
            serde_json::json!({"client_signing_key_pem":invalid_pem,"expected_signing_kid":expected})).unwrap();
        assert!(!format!("{request:?}").contains(canary));
        let error = provider_service::update_provider(
            &db,
            &keys,
            &provider.id,
            provider_service::ProviderUpdateInput {
                client_signing_key_pem: Some(invalid_pem.into()),
                expected_signing_kid: expected,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(!format!("{error:?}").contains(canary));
        assert_eq!(raw(&db, &provider.id).await, before);
    }
    let rotated = provider_service::update_provider(
        &db,
        &keys,
        &provider.id,
        provider_service::ProviderUpdateInput {
            client_signing_key_pem: Some(second_pem.to_string().into()),
            expected_signing_kid: Some(second_kid.clone()),
            rotate_apex_signing_key: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let config = rotated.client_assertion.as_ref().unwrap();
    assert_eq!(config.signing_kid, second_kid);
    assert_eq!(config.public_jwks.len(), 2);
    assert!(config.public_jwks.iter().any(|j| j["kid"] == kid));
    assert!(apex_oauth_service::revision(&rotated) > apex_oauth_service::revision(&imported));
    assert!(!format!("{rotated:?}").contains(canary));
    assert!(
        !serde_json::to_string(&apex_oauth_service::setup(&rotated))
            .unwrap()
            .contains(canary)
    );
    assert!(
        !std::fs::read_to_string(log.path())
            .unwrap()
            .contains(canary)
    );
    crate::test_utils::drop_test_database(&db).await;
}

#[tokio::test]
async fn oauth_resource_apex_rejects_value_and_preserves_noop_auth_revision() {
    let db = crate::test_utils::connect_transaction_test_database("apex_resource").await;
    let keys = crate::test_utils::test_encryption_keys();
    let provider = ordinary(&db).await;
    let managed = provider_service::update_provider(&db, &keys, &provider.id, activation())
        .await
        .unwrap();
    let revision = apex_oauth_service::revision(&managed);
    let original_key = managed.client_signing_key_encrypted.clone();
    for value in [None, Some("".into()), Some("  ".into())] {
        let updated = provider_service::update_provider(
            &db,
            &keys,
            &provider.id,
            provider_service::ProviderUpdateInput {
                oauth_resource: Some(value),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(apex_oauth_service::revision(&updated), revision);
        assert_eq!(updated.client_signing_key_encrypted, original_key);
    }
    let rejected = provider_service::update_provider(
        &db,
        &keys,
        &provider.id,
        provider_service::ProviderUpdateInput {
            oauth_resource: Some(Some("https://example.com/mcp".into())),
            ..Default::default()
        },
    )
    .await;
    assert!(matches!(rejected, Err(AppError::ValidationError(_))));
    assert_eq!(
        apex_oauth_service::revision(
            &provider_service::get_provider(&db, &provider.id)
                .await
                .unwrap()
        ),
        revision
    );
    db.drop().await.unwrap();
}
