use crate::models::security_effect_intent::SecurityEffectIntent;

use super::{
    AppResult, AuditActor, EncryptionKeys, Input, SavedLogin, TextField, Utc, encrypt_field,
    required,
};

pub(super) async fn prepare_login(
    keys: &EncryptionKeys,
    record_id: String,
    owner: &str,
    existing: Option<&SavedLogin>,
    input: Input,
) -> AppResult<SavedLogin> {
    let secret_context_version = keys.contextual_record_writes().then_some(3);
    let username_encrypted = encrypt_field(
        keys,
        &record_id,
        owner,
        "username_encrypted",
        input.username.as_bytes(),
    )
    .await?;
    let password_encrypted = match &input.password {
        Some(value) => Some(
            encrypt_field(
                keys,
                &record_id,
                owner,
                "password_encrypted",
                value.as_bytes(),
            )
            .await?,
        ),
        None => None,
    };
    let totp_secret_encrypted = match &input.totp_secret {
        Some(value) => Some(
            encrypt_field(
                keys,
                &record_id,
                owner,
                "totp_secret_encrypted",
                value.as_bytes(),
            )
            .await?,
        ),
        None => None,
    };
    let now = Utc::now();
    Ok(SavedLogin {
        id: record_id,
        secret_context_version,
        user_id: owner.into(),
        label: input.label.trim().into(),
        allowed_origins: input.allowed_origins,
        username_encrypted,
        password_encrypted,
        totp_secret_encrypted,
        username_hint: "••••••".into(),
        confirm_each_sign_in: input.confirm_each_sign_in,
        created_at: existing.map(|row| row.created_at).unwrap_or(now),
        updated_at: now,
        last_used_at: existing.and_then(|row| row.last_used_at),
    })
}

pub(super) fn write_intent(
    actor: &AuditActor,
    login: &SavedLogin,
    replacing: bool,
) -> AppResult<SecurityEffectIntent> {
    if replacing {
        required::intent_preserving_actor(
            actor,
            "saved_login_replaced",
            Some(serde_json::json!({
                "login_id": required::text(TextField::Identifier, &login.id),
            })),
        )
    } else {
        required::intent_preserving_actor(
            actor,
            "saved_login_created",
            Some(serde_json::json!({
                "login_id": required::text(TextField::Identifier, &login.id),
                "owner_id": required::text(TextField::Identifier, &login.user_id),
            })),
        )
    }
}
