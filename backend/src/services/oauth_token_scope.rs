//! Explicit token-body scope support. Disabled providers retain their wire contract.
use crate::{
    errors::{AppError, AppResult},
    models::provider_config::ProviderConfig,
};

fn required(scope: Option<&str>) -> AppResult<&str> {
    scope.filter(|value| !value.trim().is_empty() && value.len() <= 8192
        && !value.chars().any(char::is_control)).ok_or_else(|| AppError::ValidationError(
            "Reconnect this provider with explicit permission scopes before exchanging or refreshing tokens".into()))
}

pub fn validate_config(
    enabled: bool,
    provider_type: &str,
    supports_scopes: bool,
    client_id_param: Option<&str>,
) -> AppResult<()> {
    if enabled
        && (provider_type != "oauth2"
            || !supports_scopes
            || client_id_param.is_some_and(|name| name.trim() == "scope"))
    {
        return Err(AppError::ValidationError(
            "Explicit token scopes require an OAuth2 provider with OAuth scopes and a client-ID parameter distinct from scope".into(),
        ));
    }
    Ok(())
}

fn validate_provider(provider: &ProviderConfig) -> AppResult<()> {
    validate_config(
        provider.token_scope_required,
        &provider.provider_type,
        provider.supports_oauth_scopes,
        provider.client_id_param_name.as_deref(),
    )
}

pub fn snapshot(provider: &ProviderConfig, selected: Option<&str>) -> AppResult<Option<String>> {
    validate_provider(provider)?;
    if !provider.token_scope_required {
        return Ok(None);
    }
    Ok(Some(required(selected)?.to_owned()))
}

pub fn callback_scope<'a>(
    provider: &ProviderConfig,
    saved: Option<&'a str>,
) -> AppResult<Option<&'a str>> {
    validate_provider(provider)?;
    if provider.token_scope_required != saved.is_some() {
        return Err(AppError::ValidationError(
            "OAuth scope configuration changed; reconnect this provider".into(),
        ));
    }
    if provider.token_scope_required {
        Ok(Some(required(saved)?))
    } else {
        Ok(None)
    }
}

pub fn refresh_scope<'a>(
    provider: &ProviderConfig,
    recorded: Option<&'a str>,
) -> AppResult<Option<&'a str>> {
    validate_provider(provider)?;
    if provider.token_scope_required {
        Ok(Some(required(recorded)?))
    } else {
        Ok(None)
    }
}

pub fn validate_returned(
    provider: &ProviderConfig,
    requested: Option<&str>,
    payload: &serde_json::Value,
) -> AppResult<()> {
    if !provider.token_scope_required {
        return Ok(());
    }
    let requested = required(requested)?;
    let Some(value) = payload.get("scope") else {
        return Err(AppError::ValidationError("Provider omitted permission scope evidence; review its OAuth configuration before reconnecting".into()));
    };
    let returned = value.as_str().ok_or_else(scope_mismatch)?;
    if returned.len() > 8192
        || returned.chars().any(char::is_control)
        || returned
            .split_whitespace()
            .any(|scope| !requested.split_whitespace().any(|allowed| allowed == scope))
    {
        return Err(scope_mismatch());
    }
    Ok(())
}

pub fn validate_refreshed(
    provider: &ProviderConfig,
    requested: Option<&str>,
    payload: &serde_json::Value,
) -> AppResult<()> {
    if provider.token_scope_required {
        required(requested)?;
    }
    if payload.get("scope").is_none() {
        return Ok(());
    }
    validate_returned(provider, requested, payload)
}

fn scope_mismatch() -> AppError {
    AppError::ValidationError("Provider returned unrecognized permission scopes; review its OAuth configuration before reconnecting".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn opted_in_scope_provenance_and_response_policy() {
        let mut provider: ProviderConfig = mongodb::bson::from_document(mongodb::bson::doc! {
            "_id":"scope-provider", "slug":"scope-provider", "name":"Scope fixture",
            "provider_type":"oauth2", "is_active":true, "created_by":"test",
            "created_at":mongodb::bson::DateTime::now(), "updated_at":mongodb::bson::DateTime::now()
        })
        .unwrap();
        provider.token_scope_required = true;
        assert_eq!(
            snapshot(&provider, Some("GET/user")).unwrap().as_deref(),
            Some("GET/user")
        );
        assert!(callback_scope(&provider, None).is_err());
        assert!(refresh_scope(&provider, None).is_err());
        for scope in [json!("GET/user *"), json!("*"), json!(false), json!(null)] {
            assert!(
                validate_returned(&provider, Some("GET/user"), &json!({"scope":scope})).is_err()
            );
        }
        for payload in [json!({"scope":"GET/user"}), json!({"scope":""})] {
            validate_returned(&provider, Some("GET/user"), &payload).unwrap();
        }
        assert!(validate_returned(&provider, Some("GET/user"), &json!({})).is_err());
        validate_refreshed(&provider, Some("GET/user"), &json!({})).unwrap();
        provider.client_id_param_name = Some("scope".into());
        assert!(snapshot(&provider, Some("GET/user")).is_err());
        assert!(callback_scope(&provider, Some("GET/user")).is_err());
        assert!(refresh_scope(&provider, Some("GET/user")).is_err());
        for name in ["scope", " scope ", "\tscope\n"] {
            assert!(validate_config(true, "oauth2", true, Some(name)).is_err());
        }
        validate_config(false, "oauth2", true, Some("scope")).unwrap();
        provider.token_scope_required = false;
        assert!(callback_scope(&provider, Some("GET/user")).is_err());
        assert_eq!(snapshot(&provider, Some("GET/user")).unwrap(), None);
        validate_returned(&provider, None, &json!({"scope":"*"})).unwrap();
    }
}
