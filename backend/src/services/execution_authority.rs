//! Producer-owned execution-authority digest for exact-service approvals.
//!
//! The catalog/exact-view fences bind operation identity. This digest binds
//! the post-resolution execution inputs (`ProxyTarget` destination, auth,
//! credential identity+epoch, identity injection, default headers, proxy
//! operation policy, and the configured node-binding set) so an approved
//! effect cannot be silently retargeted while the approval is pending.

use crate::crypto::secret_json::SecretJson;
#[cfg(test)]
use crate::crypto::secret_json::clear_json_strings;
use serde::Serialize;

use crate::models::default_request_header::ResolvedDefaultRequestHeader as DefaultRequestHeader;
use crate::models::downstream_service::ProxyOperationPolicy;
use crate::services::mcp_service;
use crate::services::provider_token_exchange_service;
use crate::services::proxy_service::{CatalogHeaderBinding, UserServiceResolution};
use zeroize::Zeroizing;

pub const LEGACY_CONTRACT_VERSION: &str = "nyxid-exact-execution-authority.v1";
pub const CONTRACT_VERSION: &str = "nyxid-exact-execution-authority.v2";

#[derive(Clone, Debug, Serialize)]
pub struct CredentialProjection {
    pub api_key_id: Option<String>,
    pub credential_epoch: i64,
    pub master_credential: bool,
    pub override_api_key_id: Option<String>,
    pub override_epoch: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct IdentityInjectionProjection {
    pub identity_propagation_mode: String,
    pub identity_include_user_id: bool,
    pub identity_include_email: bool,
    pub identity_include_name: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub identity_include_principal: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub identity_include_client: bool,
    pub identity_jwt_audience: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity_token_issuer: Option<String>,
    pub forward_access_token: bool,
    pub inject_delegation_token: bool,
    pub delegation_token_scope: String,
    pub custom_user_agent: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct HeaderProjection {
    pub name: String,
    pub value: Zeroizing<String>,
    pub overridable: bool,
    pub sensitive: bool,
}

impl std::fmt::Debug for HeaderProjection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeaderProjection")
            .field("name", &self.name)
            .field("value", &"[REDACTED]")
            .field("overridable", &self.overridable)
            .field("sensitive", &self.sensitive)
            .finish()
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct DefaultHeadersProjection {
    catalog: CatalogHeaderBinding<Vec<HeaderProjection>>,
    pub user_service: Vec<HeaderProjection>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NodeRouteProjection {
    pub primary_node_id: Option<String>,
    pub configured_fallback_node_ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ExecutionAuthorityProjection {
    pub contract_version: &'static str,
    pub user_service_id: String,
    pub destination_base_url: String,
    pub auth_method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_scheme: Option<String>,
    pub auth_key_name: String,
    pub service_category: String,
    pub requires_user_credential: bool,
    /// Digest of the execution-relevant, server-side token-exchange config.
    /// The config itself may contain literal admin values, so only this digest
    /// is carried into the outer projection.
    pub token_exchange_config_digest: Option<String>,
    pub credential: CredentialProjection,
    pub identity_injection: IdentityInjectionProjection,
    pub default_headers: DefaultHeadersProjection,
    #[serde(serialize_with = "serialize_policy_projection")]
    pub proxy_operation_policy: Option<ProxyOperationPolicy>,
    pub node_route: NodeRouteProjection,
}

#[derive(Clone, Debug)]
pub struct OverrideCredentialIdentity {
    pub api_key_id: String,
    pub credential_epoch: i64,
}

pub fn build_projection(
    resolution: &UserServiceResolution,
    override_credential: Option<&OverrideCredentialIdentity>,
    configured_fallback_node_ids: Vec<String>,
) -> ExecutionAuthorityProjection {
    let target = &resolution.target;
    let service = &target.service;
    let mut fallbacks = configured_fallback_node_ids;
    if let Some(primary) = resolution.node_id.as_deref().filter(|id| !id.is_empty()) {
        fallbacks.retain(|id| id != primary);
    }
    fallbacks.sort();
    fallbacks.dedup();

    ExecutionAuthorityProjection {
        contract_version: CONTRACT_VERSION,
        user_service_id: resolution.user_service_id.clone(),
        destination_base_url: target.base_url.clone(),
        auth_method: target.auth_method.clone(),
        auth_scheme: service.auth_scheme.clone(),
        auth_key_name: target.auth_key_name.clone(),
        service_category: service.service_category.clone(),
        requires_user_credential: service.requires_user_credential,
        token_exchange_config_digest: (target.auth_method == "token_exchange")
            .then_some(service.token_exchange_config.as_ref())
            .flatten()
            .map(provider_token_exchange_service::execution_config_fingerprint),
        credential: CredentialProjection {
            api_key_id: resolution.api_key_id.clone(),
            credential_epoch: resolution.credential_epoch,
            master_credential: resolution.master_credential,
            override_api_key_id: override_credential.map(|value| value.api_key_id.clone()),
            override_epoch: override_credential.map(|value| value.credential_epoch),
        },
        identity_injection: IdentityInjectionProjection {
            identity_propagation_mode: service.identity_propagation_mode.clone(),
            identity_include_user_id: service.identity_include_user_id,
            identity_include_email: service.identity_include_email,
            identity_include_name: service.identity_include_name,
            identity_include_principal: service.identity_include_principal,
            identity_include_client: service.identity_include_client,
            identity_jwt_audience: service.identity_jwt_audience.clone(),
            identity_token_issuer: service.identity_token_issuer.clone(),
            forward_access_token: service.forward_access_token,
            inject_delegation_token: service.inject_delegation_token,
            delegation_token_scope: service.delegation_token_scope.clone(),
            custom_user_agent: service.custom_user_agent.clone(),
        },
        default_headers: DefaultHeadersProjection {
            catalog: target.catalog_header_binding(project_headers),
            user_service: project_headers(&target.user_service_default_headers),
        },
        proxy_operation_policy: service.proxy_operation_policy.clone(),
        node_route: NodeRouteProjection {
            primary_node_id: resolution
                .node_id
                .as_deref()
                .filter(|id| !id.is_empty())
                .map(str::to_string),
            configured_fallback_node_ids: fallbacks,
        },
    }
}

pub fn digest(projection: &ExecutionAuthorityProjection) -> String {
    secret_canonical_sha256(
        serde_json::to_value(projection).expect("execution authority projection is JSON"),
    )
}

/// Reproduce the exact v1 projection digest for rolling compatibility. New
/// approvals store this in the legacy slot while authorizing current replicas
/// through the explicit v2 binding.
pub fn legacy_digest(projection: &ExecutionAuthorityProjection) -> String {
    secret_canonical_sha256(serde_json::json!({
        "contract_version": LEGACY_CONTRACT_VERSION,
        "user_service_id": &projection.user_service_id,
        "destination_base_url": &projection.destination_base_url,
        "auth_method": &projection.auth_method,
        "auth_key_name": &projection.auth_key_name,
        "credential": &projection.credential,
        "identity_injection": &projection.identity_injection,
        "default_headers": &projection.default_headers,
        "proxy_operation_policy": policy_projection(projection.proxy_operation_policy.as_ref()),
        "node_route": &projection.node_route,
    }))
}

/// Header-bearing canonical hashing preserves the frozen public JSON contract
/// while clearing the owned JSON tree on every exit. Serialization streams
/// directly into SHA-256, without an owned plaintext serialization buffer.
/// Keep unrelated public canonical hashing unchanged.
fn secret_canonical_sha256(value: serde_json::Value) -> String {
    use sha2::{Digest, Sha256};
    let tree = SecretJson(mcp_service::canonical_json(value));
    struct DigestWriter(Sha256);
    impl std::io::Write for DigestWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = DigestWriter(Sha256::new());
    serde_json::to_writer(&mut writer, &tree.0).expect("serializing JSON values cannot fail");
    format!("sha256:{}", hex::encode(writer.0.finalize()))
}

// Freeze the real v1/v2 nested policy shape explicitly. New routing selectors
// are already bound by destination_base_url and the endpoint/catalog fences;
// serializing the extended model here would silently redefine old projections.
fn policy_projection(policy: Option<&ProxyOperationPolicy>) -> serde_json::Value {
    match policy {
        None => serde_json::Value::Null,
        Some(policy) => serde_json::json!({"rules": policy.rules.iter().map(|rule| {
            let mut value = serde_json::json!({"method": rule.method, "path_template": rule.path_template});
            if !rule.path_parameter_constraints.is_empty() {
                value["path_parameter_constraints"] = serde_json::json!(rule.path_parameter_constraints);
            }
            value
        }).collect::<Vec<_>>() }),
    }
}

fn serialize_policy_projection<S: serde::Serializer>(
    policy: &Option<ProxyOperationPolicy>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    policy_projection(policy.as_ref()).serialize(serializer)
}

fn project_headers(headers: &[DefaultRequestHeader]) -> Vec<HeaderProjection> {
    headers
        .iter()
        .map(|header| HeaderProjection {
            name: header.name.clone(),
            value: header.value.clone(),
            overridable: header.overridable,
            sensitive: header.sensitive,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_projection() -> ExecutionAuthorityProjection {
        ExecutionAuthorityProjection {
            contract_version: CONTRACT_VERSION,
            user_service_id: "us-alpha".to_string(),
            destination_base_url: "https://api.example.test".to_string(),
            auth_method: "bearer".to_string(),
            auth_scheme: None,
            auth_key_name: "Authorization".to_string(),
            service_category: "connection".to_string(),
            requires_user_credential: true,
            token_exchange_config_digest: None,
            credential: CredentialProjection {
                api_key_id: Some("key-1".to_string()),
                credential_epoch: 1,
                master_credential: false,
                override_api_key_id: None,
                override_epoch: None,
            },
            identity_injection: IdentityInjectionProjection {
                identity_propagation_mode: "none".to_string(),
                identity_include_user_id: false,
                identity_include_email: false,
                identity_include_name: false,
                identity_include_principal: false,
                identity_include_client: false,
                identity_jwt_audience: None,
                identity_token_issuer: None,
                forward_access_token: false,
                inject_delegation_token: false,
                delegation_token_scope: "llm:proxy".to_string(),
                custom_user_agent: None,
            },
            default_headers: DefaultHeadersProjection {
                catalog: CatalogHeaderBinding::Applied(vec![HeaderProjection {
                    name: "X-Example".to_string(),
                    value: "one".to_string().into(),
                    overridable: false,
                    sensitive: false,
                }]),
                user_service: Vec::new(),
            },
            proxy_operation_policy: None,
            node_route: NodeRouteProjection {
                primary_node_id: None,
                configured_fallback_node_ids: vec!["node-b".to_string(), "node-a".to_string()],
            },
        }
    }

    fn sample_header(projection: &mut ExecutionAuthorityProjection) -> &mut HeaderProjection {
        let CatalogHeaderBinding::Applied(headers) = &mut projection.default_headers.catalog else {
            panic!("sample projection applies its catalog headers");
        };
        &mut headers[0]
    }

    #[test]
    fn two_issuers_preserve_unset_digests_and_bind_explicit_issuer() {
        let mut projection = sample_projection();
        let value = serde_json::to_value(&projection).unwrap();
        assert!(
            value["identity_injection"]
                .get("identity_token_issuer")
                .is_none()
        );
        let previous = (legacy_digest(&projection), digest(&projection));
        projection.identity_injection.identity_token_issuer = Some("https://new.example".into());
        assert_ne!(legacy_digest(&projection), previous.0);
        assert_ne!(digest(&projection), previous.1);
        projection.identity_injection.identity_token_issuer = None;
        assert_eq!((legacy_digest(&projection), digest(&projection)), previous);
    }

    #[test]
    fn catalog_auth_scheme_binds_only_present_configuration() {
        let mut projection = sample_projection();
        let original = digest(&projection);
        let value = serde_json::to_value(&projection).unwrap();
        assert!(value.get("auth_scheme").is_none());
        assert_eq!(original, mcp_service::canonical_sha256(value));
        let v1 = legacy_digest(&projection);
        projection.auth_scheme = Some("Zoho-oauthtoken".into());
        assert_ne!(digest(&projection), original);
        assert_eq!(legacy_digest(&projection), v1);
        projection.auth_scheme = None;
        assert_eq!(digest(&projection), original);
    }

    #[test]
    fn header_debug_redacts_nested_values_without_changing_approval_serialization() {
        let mut projection = sample_projection();
        let secret = "distinctive-sensitive-header-secret-7c9e";
        sample_header(&mut projection).value = secret.to_owned().into();
        // Redact every value, including a mislabelled sensitive header.
        sample_header(&mut projection).sensitive = false;
        assert!(!format!("{projection:?}").contains(secret));
        assert!(serde_json::to_string(&projection).unwrap().contains(secret));
        let original_v1 = legacy_digest(&projection);
        let original_v2 = digest(&projection);
        sample_header(&mut projection).value = "changed".to_owned().into();
        assert_ne!(original_v1, legacy_digest(&projection));
        assert_ne!(original_v2, digest(&projection));
    }

    #[test]
    fn streamed_secret_hash_matches_frozen_canonical_bytes_and_clears_tree() {
        let mut projection = sample_projection();
        sample_header(&mut projection).value = "distinctive-header-α-\"\n".to_owned().into();
        assert_eq!(
            digest(&projection),
            mcp_service::canonical_sha256(serde_json::to_value(&projection).unwrap())
        );
        let legacy = serde_json::json!({
            "contract_version": LEGACY_CONTRACT_VERSION,
            "user_service_id": &projection.user_service_id,
            "destination_base_url": &projection.destination_base_url,
            "auth_method": &projection.auth_method,
            "auth_key_name": &projection.auth_key_name,
            "credential": &projection.credential,
            "identity_injection": &projection.identity_injection,
            "default_headers": &projection.default_headers,
            "proxy_operation_policy": policy_projection(projection.proxy_operation_policy.as_ref()),
            "node_route": &projection.node_route,
        });
        assert_eq!(
            legacy_digest(&projection),
            mcp_service::canonical_sha256(legacy)
        );
        let mut tree = serde_json::json!({"distinctive-key":["distinctive-value", {"nested-key":"nested-value"}], "number":7});
        clear_json_strings(&mut tree);
        assert_eq!(tree, serde_json::json!({}));
        let mut array = serde_json::json!(["value", ["nested"], 7]);
        clear_json_strings(&mut array);
        assert_eq!(array, serde_json::json!(["", [""], 7]));
    }

    #[test]
    fn digest_is_deterministic_for_a_fixed_projection() {
        let first = digest(&sample_projection());
        let second = digest(&sample_projection());
        assert_eq!(first, second);
        assert!(first.starts_with("sha256:"));
        assert_eq!(first.len(), 7 + 64);
    }

    #[test]
    fn legacy_digest_reproduces_v1_without_silently_accepting_v2_only_fields() {
        let original = sample_projection();
        let original_v1 = legacy_digest(&original);
        let original_v2 = digest(&original);
        assert_ne!(original_v1, original_v2);

        let mut changed = original;
        changed.service_category = "internal".to_string();
        changed.requires_user_credential = false;
        assert_eq!(
            original_v1,
            legacy_digest(&changed),
            "v1 intentionally did not project the v2-only authority fields"
        );
        assert_ne!(
            original_v2,
            digest(&changed),
            "v2 must reject authority changes that v1 cannot observe"
        );
    }

    #[test]
    fn workspace_preserves_v1_v2_policy_shape_and_binds_the_selected_origin() {
        use crate::models::downstream_service::{ProxyOperationRule, ProxyPathConstraint};
        let mut projection = sample_projection();
        projection.proxy_operation_policy = Some(ProxyOperationPolicy {
            rules: vec![ProxyOperationRule {
                method: "GET".into(),
                path_template: "/v4/spreadsheets/{id}/values/{range}".into(),
                target_id: None,
                path_parameter_constraints: [("range".into(), ProxyPathConstraint::SheetsA1Range)]
                    .into(),
            }],
        });
        // This literal is the pre-B nested policy, including A's path grammar.
        let expected = serde_json::json!({"rules":[{
            "method":"GET", "path_template":"/v4/spreadsheets/{id}/values/{range}",
            "path_parameter_constraints":{"range":"sheets_a1_range"}
        }]});
        assert_eq!(
            serde_json::to_value(&projection).unwrap()["proxy_operation_policy"],
            expected
        );
        let v1 = legacy_digest(&projection);
        let v2 = digest(&projection);
        projection.proxy_operation_policy.as_mut().unwrap().rules[0].target_id =
            Some("sheets".into());
        assert_eq!(
            serde_json::to_value(&projection).unwrap()["proxy_operation_policy"],
            expected
        );
        assert_eq!(legacy_digest(&projection), v1);
        assert_eq!(digest(&projection), v2);
        projection.destination_base_url = "https://sheets.googleapis.com".into();
        assert_ne!(legacy_digest(&projection), v1);
        assert_ne!(digest(&projection), v2);
    }

    #[test]
    fn digest_is_insensitive_to_object_key_order() {
        let projection = sample_projection();
        let value = serde_json::to_value(&projection).unwrap();
        let canonical = mcp_service::canonical_json(value.clone());
        assert_ne!(
            serde_json::to_string(&value).unwrap(),
            serde_json::to_string(&canonical).unwrap()
        );
        assert_eq!(
            mcp_service::canonical_sha256(value),
            mcp_service::canonical_sha256(canonical)
        );
    }

    #[test]
    fn principal_disclosure_binds_approval_without_changing_legacy_defaults() {
        let mut p = sample_projection();
        let before = digest(&p);
        let identity = serde_json::to_value(&p.identity_injection).unwrap();
        assert!(identity.get("identity_include_principal").is_none());
        p.identity_injection.identity_include_principal = true;
        let principal = (legacy_digest(&p), digest(&p));
        assert_ne!(principal.1, before);
        assert_eq!(
            serde_json::to_string(&p.identity_injection).unwrap(),
            r#"{"identity_propagation_mode":"none","identity_include_user_id":false,"identity_include_email":false,"identity_include_name":false,"identity_include_principal":true,"identity_jwt_audience":null,"forward_access_token":false,"inject_delegation_token":false,"delegation_token_scope":"llm:proxy","custom_user_agent":null}"#
        );
        p.identity_injection.identity_include_client = true;
        assert_ne!(legacy_digest(&p), principal.0);
        assert_ne!(digest(&p), principal.1);
        p.identity_injection.identity_include_client = false;
        assert_eq!((legacy_digest(&p), digest(&p)), principal);
    }

    #[test]
    fn header_value_participates_in_the_digest() {
        let mut changed = sample_projection();
        sample_header(&mut changed).value = "two".to_string().into();
        assert_ne!(digest(&sample_projection()), digest(&changed));
    }

    #[test]
    fn service_category_participates_in_the_digest() {
        let mut changed = sample_projection();
        changed.service_category = "internal".to_string();
        assert_ne!(digest(&sample_projection()), digest(&changed));
    }

    #[test]
    fn requires_user_credential_participates_in_the_digest() {
        let mut changed = sample_projection();
        changed.requires_user_credential = false;
        assert_ne!(digest(&sample_projection()), digest(&changed));
    }

    #[test]
    fn token_exchange_config_participates_without_exposing_literals() {
        use crate::models::downstream_service::{CredentialFieldSpec, TokenExchangeConfig};

        let config = TokenExchangeConfig {
            endpoint: "{base_url}/token".to_string(),
            request_encoding: "json".to_string(),
            request_template: serde_json::json!({
                "client_id": "$client_id",
                "private_literal": "do-not-expose",
            }),
            token_response_path: "access_token".to_string(),
            ttl_response_path: Some("expires_in".to_string()),
            default_ttl_secs: 3600,
            injection: "bearer".to_string(),
            error_code_path: None,
            error_message_path: None,
            credential_fields: vec![CredentialFieldSpec {
                name: "client_id".to_string(),
                label: "Client ID".to_string(),
                placeholder: None,
                secret: false,
            }],
        };
        let projected = provider_token_exchange_service::execution_config_fingerprint(&config);
        let mut changed = config.clone();
        changed.default_ttl_secs += 1;
        assert_ne!(
            projected,
            provider_token_exchange_service::execution_config_fingerprint(&changed)
        );

        let mut outer = sample_projection();
        outer.token_exchange_config_digest = Some(projected);
        let serialized = serde_json::to_string(&outer).unwrap();
        assert!(!serialized.contains("do-not-expose"));
        assert_ne!(digest(&sample_projection()), digest(&outer));
    }
}
