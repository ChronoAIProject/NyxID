//! Owner-agnostic, persisted specialist operation authority.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::downstream_service::ProxyOperationRule;

pub type OperationScopes = BTreeMap<String, AgentOperationScope>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentOperationScope {
    pub revision: i64,
    /// Catalog identity for equivalent catalog/provider routes.
    pub catalog_service_id: Option<String>,
    pub operations: Vec<ScopedOperation>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedOperation {
    /// None only for an explicit rule on a service without endpoint rows.
    pub endpoint_id: Option<String>,
    pub rule: ProxyOperationRule,
    #[serde(default)]
    pub risk: Option<super::service_endpoint::EndpointRisk>,
    #[serde(default)]
    pub destructive: bool,
    #[serde(default)]
    pub changes_existing: Option<bool>,
    /// Optional value limits on this operation's path variables, query and
    /// JSON body, evaluated by the shared permissions engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<nyxid_permissions::values::InputRules>,
}

/// Closed management input; compiled rules are always resolved by the server.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OperationSelection {
    pub expected_revision: i64,
    #[serde(default)]
    pub all_operations: bool,
    #[serde(default)]
    pub endpoint_ids: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_strict_rules")]
    pub rules: Vec<ProxyOperationRule>,
    /// Server-computed digest of the compiled selection an owner reviewed. When
    /// present, applying a selection whose endpoints have since changed fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_digest: Option<String>,
    /// Optional value limits per selected endpoint ID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, nyxid_permissions::values::InputRules>,
}

/// Closed rule input used by `OperationSelection.rules`. `ProxyOperationRule`
/// itself stays additive for persisted MongoDB records, while management input
/// must never silently drop unknown fields such as rule-level `inputs`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictProxyOperationRule {
    method: String,
    path_template: String,
    #[serde(default)]
    target_id: Option<String>,
    #[serde(default)]
    path_parameter_constraints: BTreeMap<String, super::downstream_service::ProxyPathConstraint>,
}

fn deserialize_strict_rules<'de, D>(deserializer: D) -> Result<Vec<ProxyOperationRule>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let strict = Vec::<StrictProxyOperationRule>::deserialize(deserializer)?;
    Ok(strict
        .into_iter()
        .map(|rule| ProxyOperationRule {
            method: rule.method,
            path_template: rule.path_template,
            target_id: rule.target_id,
            path_parameter_constraints: rule.path_parameter_constraints,
        })
        .collect())
}
