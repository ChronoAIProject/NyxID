//! Reusable ES256 client identity primitives. Protocol eligibility belongs to the caller.
use crate::{
    errors::{AppError, AppResult},
    models::provider_config::ClientAssertionConfig,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use p256::{SecretKey, pkcs8::DecodePrivateKey};
use sha2::{Digest, Sha256};

fn invalid() -> AppError {
    AppError::ValidationError("Invalid client signing key or expected key ID".into())
}

pub(crate) fn https_url(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|url| {
        (url.scheme() == "https"
            || cfg!(test) && url.scheme() == "http" && url.host_str() == Some("127.0.0.1"))
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
    })
}

pub(crate) fn validate(config: &ClientAssertionConfig) -> AppResult<()> {
    if !(1..=300).contains(&config.lifetime_secs)
        || config.public_jwks.len() > 8
        || config
            .audience
            .as_deref()
            .is_some_and(|url| !https_url(url))
    {
        return Err(AppError::ValidationError(
            "Invalid client assertion settings".into(),
        ));
    }
    Ok(())
}

pub(crate) fn public_jwk(key: &SecretKey) -> serde_json::Value {
    use p256::elliptic_curve::sec1::ToEncodedPoint;
    let point = key.public_key().to_encoded_point(false);
    let bytes = point.as_bytes();
    let x = URL_SAFE_NO_PAD.encode(&bytes[1..33]);
    let y = URL_SAFE_NO_PAD.encode(&bytes[33..65]);
    let canonical = format!("{{\"crv\":\"P-256\",\"kty\":\"EC\",\"x\":\"{x}\",\"y\":\"{y}\"}}");
    let kid = URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes()));
    serde_json::json!({"kty":"EC","crv":"P-256","x":x,"y":y,"kid":kid,"use":"sig","alg":"ES256"})
}

/// Parse one unencrypted PKCS#8 P-256 PEM. Fixed errors never contain input bytes.
pub(crate) fn import(pem: &str, expected_kid: &str) -> AppResult<SecretKey> {
    const BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
    const END: &str = "-----END PRIVATE KEY-----";
    if pem.len() > 8192
        || !pem.starts_with(BEGIN)
        || !pem.trim_end().ends_with(END)
        || pem.matches("-----BEGIN ").count() != 1
        || pem.matches("-----END ").count() != 1
    {
        return Err(invalid());
    }
    let key = SecretKey::from_pkcs8_pem(pem).map_err(|_| invalid())?;
    if public_jwk(&key)["kid"].as_str() != Some(expected_kid) {
        return Err(invalid());
    }
    Ok(key)
}
