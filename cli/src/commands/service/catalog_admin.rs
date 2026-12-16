use crate::{
    api::ApiClient,
    cli::{CatalogServiceArgs, OutputFormat},
    org_resolver::resolve_org_id,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

impl CatalogServiceArgs {
    fn has_inference_capabilities(&self) -> bool {
        self.inference_model_list.is_some()
            || self.inference_realtime.is_some()
            || self.inference_accepts_own_keys.is_some()
    }

    pub fn is_requested(&self) -> bool {
        self.catalog_admin
            || self.service_category.is_some()
            || self.offering_kind.is_some()
            || !self.topics.is_empty()
            || self.clear_topics
            || self.supplier.is_some()
            || self.clear_supplier
            || self.inference_protocol.is_some()
            || self.has_inference_capabilities()
            || self.platform_key_enabled.is_some()
            || self.platform_key_audience.is_some()
            || !self.platform_key_allow.is_empty()
            || !self.platform_key_deny.is_empty()
            || self.byok_metric.is_some()
            || self.byok_price.is_some()
            || self.byok_free
            || !self.byok_component.is_empty()
            || self.byok_clear_components
            || !self.platform_key_component.is_empty()
            || self.platform_key_clear_components
            || self.platform_key_metric.is_some()
            || self.platform_key_price.is_some()
            || self.platform_key_free
            || !self.byok_operation.is_empty()
            || self.byok_clear_operations
            || !self.platform_key_operation.is_empty()
            || self.platform_key_clear_operations
    }
    pub fn apply_tool_fields(&self, body: &mut Value) {
        if let Some(value) = &self.service_category {
            body["service_category"] = value.clone().into();
        }
        if let Some(value) = &self.offering_kind {
            body["offering_kind"] = value.clone().into();
        }
        if self.clear_topics || !self.topics.is_empty() {
            body["topics"] = json!(self.topics);
        }
        if self.clear_supplier {
            body["supplier"] = Value::Null;
        }
        if let Some(value) = &self.supplier {
            body["supplier"] = value.clone().into();
        }
    }
    pub async fn apply(&self, api: &mut ApiClient, body: &mut Value) -> Result<()> {
        self.apply_update(api, &json!({}), body).await
    }
    pub async fn apply_update(
        &self,
        api: &mut ApiClient,
        current: &Value,
        body: &mut Value,
    ) -> Result<()> {
        self.apply_tool_fields(body);
        if self.inference_protocol.as_deref() == Some("none") {
            if self.has_inference_capabilities() {
                bail!("Cannot clear inference and set its capabilities together");
            }
            body["inference"] = Value::Null;
        } else if self.inference_protocol.is_some() || self.has_inference_capabilities() {
            let mut block = current["inference"].clone();
            if !block.is_object() {
                block = json!({"model_list": false, "realtime": false});
            }
            if let Some(protocol) = &self.inference_protocol {
                block["wire_protocol"] = protocol.clone().into();
            }
            if !block["wire_protocol"].is_string() {
                bail!("--inference-protocol is required when adding inference");
            }
            if let Some(value) = self.inference_model_list {
                block["model_list"] = value.into();
            }
            if let Some(value) = self.inference_realtime {
                block["realtime"] = value.into();
            }
            if let Some(value) = self.inference_accepts_own_keys {
                block["accepts_own_keys"] = value.into();
            }
            body["inference"] = block;
        }
        if self.platform_key_enabled.is_some()
            || self.platform_key_audience.is_some()
            || !self.platform_key_allow.is_empty()
            || !self.platform_key_deny.is_empty()
        {
            let mut block = current["platform_key"].clone();
            if !block.is_object() {
                block = json!({ "enabled": current["legacy_public_master"] == true, "audience": if current["legacy_public_master"] == true { "public" } else { "restricted" }, "allowed_owner_ids": [] });
            }
            if let Some(value) = self.platform_key_enabled {
                block["enabled"] = value.into();
            }
            if let Some(value) = &self.platform_key_audience {
                block["audience"] = value.clone().into();
            }
            let mut owners: Vec<String> = block["allowed_owner_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            for owner in &self.platform_key_allow {
                owners.push(resolve_org_id(api, owner).await?);
            }
            for owner in &self.platform_key_deny {
                let id = resolve_org_id(api, owner).await?;
                owners.retain(|owner| owner != &id);
            }
            owners.sort();
            owners.dedup();
            block["allowed_owner_ids"] = json!(owners);
            body["platform_key"] = block;
        }
        let mut billing = current["billing"].clone();
        if !billing.is_object() {
            billing = json!({});
        }
        let mut changed = false;
        for (
            field,
            flag,
            metric,
            price,
            free,
            components,
            clear_components,
            operations,
            clear_operations,
        ) in [
            (
                "byok_pricing",
                "byok",
                &self.byok_metric,
                &self.byok_price,
                self.byok_free,
                &self.byok_component,
                self.byok_clear_components,
                &self.byok_operation,
                self.byok_clear_operations,
            ),
            (
                "platform_key_pricing",
                "platform-key",
                &self.platform_key_metric,
                &self.platform_key_price,
                self.platform_key_free,
                &self.platform_key_component,
                self.platform_key_clear_components,
                &self.platform_key_operation,
                self.platform_key_clear_operations,
            ),
        ] {
            if free {
                billing[field] = Value::Null;
                changed = true;
            } else if metric.is_some()
                || price.is_some()
                || !components.is_empty()
                || clear_components
                || !operations.is_empty()
                || clear_operations
            {
                let mut lane = billing[field].clone();
                if !lane.is_object() {
                    lane = json!({"metric":"requests"});
                }
                if let Some(metric) = metric {
                    lane["metric"] = metric.clone().into();
                }
                if let Some(price) = price {
                    lane["credits_per_unit"] = price.clone().into();
                }
                if !lane["credits_per_unit"].is_string() {
                    bail!("A lane price is required when enabling charging");
                }
                if clear_components {
                    lane["components"] = json!([]);
                }
                if !components.is_empty() {
                    let mut values = lane["components"].as_array().cloned().unwrap_or_default();
                    let mut seen = std::collections::HashSet::new();
                    for component in components {
                        let (unit, amount) = component
                            .split_once('=')
                            .ok_or_else(|| anyhow::anyhow!("Use <metric>=<price>"))?;
                        if !seen.insert(unit) || lane["metric"] == unit {
                            bail!("Billing metrics must be unique within each lane");
                        }
                        let price = json!({"metric":unit, "credits_per_unit":amount});
                        if let Some(existing) = values.iter_mut().find(|v| v["metric"] == unit) {
                            *existing = price;
                        } else {
                            values.push(price);
                        }
                    }
                    lane["components"] = json!(values);
                }
                if clear_operations {
                    lane["operations"] = json!([]);
                }
                if !operations.is_empty() {
                    let mut values = lane["operations"].as_array().cloned().unwrap_or_default();
                    let mut seen = std::collections::HashSet::new();
                    for entry in operations {
                        let (operation, amount) = entry
                            .split_once('=')
                            .ok_or_else(|| anyhow::anyhow!("Use <operation>=<price>"))?;
                        if !seen.insert(operation) {
                            bail!("Operation prices must be unique within each lane");
                        }
                        let price = json!({"operation": operation, "credits_per_unit": amount});
                        if let Some(existing) =
                            values.iter_mut().find(|v| v["operation"] == operation)
                        {
                            *existing = price;
                        } else {
                            values.push(price);
                        }
                    }
                    lane["operations"] = json!(values);
                }
                if lane["metric"] != "requests"
                    && lane["operations"]
                        .as_array()
                        .is_some_and(|operations| !operations.is_empty())
                {
                    bail!(
                        "Operation prices require a requests lane; use --{flag}-clear-operations to remove them"
                    );
                }
                // Only editable price fields are sent; all sync state is server-owned.
                for key in ["lago_metric_code", "sync_status", "sync_error"] {
                    lane.as_object_mut().unwrap().remove(key);
                }
                for (array, fields) in [
                    ("components", ["metric", "credits_per_unit"]),
                    ("operations", ["operation", "credits_per_unit"]),
                ] {
                    if let Some(rows) = lane[array].as_array_mut() {
                        for row in rows {
                            if let Some(object) = row.as_object_mut() {
                                object.retain(|key, _| fields.contains(&key.as_str()));
                            }
                        }
                    }
                }
                billing[field] = lane;
                changed = true;
            }
        }
        if changed {
            body["billing"] = billing;
        }
        Ok(())
    }
}

pub fn credential_from_env(name: Option<&str>) -> Result<Option<String>> {
    name.map(|name| {
        let value = std::env::var(name)
            .with_context(|| format!("Credential environment variable {name} is not set"))?;
        if value.trim().is_empty() {
            bail!("Credential environment variable must not be empty");
        }
        Ok(value)
    })
    .transpose()
}
pub fn print_result(value: &Value, output: OutputFormat) -> Result<()> {
    match output {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(value)?),
        OutputFormat::Table => eprintln!(
            "Service saved: {} ({})",
            value["slug"].as_str().unwrap_or("-"),
            super::credential_binding(value)
        ),
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub async fn connect_platform(
    api: &mut ApiClient,
    slug: &str,
    label: Option<&str>,
    custom_slug: Option<&str>,
    org: Option<&str>,
    admin_only: bool,
    output: OutputFormat,
) -> Result<()> {
    let mut body = json!({ "service_slug": slug, "label": label.unwrap_or(slug), "use_platform_key": true, "admin_only": admin_only });
    if let Some(slug) = custom_slug {
        body["slug"] = slug.into();
    }
    if let Some(org) = org {
        body["target_org_id"] = resolve_org_id(api, org).await?.into();
    }
    let result: Value = api.post("/keys", &body).await?;
    print_result(&result, output)
}

pub(crate) fn inference_summary(value: &Value) -> String {
    let block = &value["inference"];
    let Some(protocol) = block["wire_protocol"].as_str() else {
        return "-".into();
    };
    format!(
        "{} / {}{}{}{}{}",
        protocol,
        block["binding"].as_str().unwrap_or("user"),
        if block["model_list"] == true {
            " / models"
        } else {
            ""
        },
        if block["realtime"] == true {
            " / realtime"
        } else {
            ""
        },
        if block["accepts_own_keys"] == false {
            " / personal model keys disabled"
        } else {
            ""
        },
        block["status_slug"]
            .as_str()
            .map(|s| format!(" / status: {s}"))
            .unwrap_or_default()
    )
}

pub(crate) fn binding_prompt(entry: &Value) -> String {
    if entry["platform_key"]["pricing"].is_null()
        && entry["byok_pricing"].is_null()
        && entry["billing"]["platform_billable"] == true
    {
        return "Use NyxID's key? Current service/plan pricing applies [Y/n]".into();
    }
    format!(
        "Use NyxID's key ({}) instead of your own key ({})? [Y/n]",
        lane_price_label(Some(&entry["platform_key"]["pricing"])),
        lane_price_label(Some(&entry["byok_pricing"]))
    )
}

pub(crate) fn lane_price_label(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return "not configured".into();
    };
    let Some(amount) = value["credits_per_unit"].as_str() else {
        return "free".into();
    };
    let rate = crate::commands::billing_units::display_price(
        value["metric"].as_str().unwrap_or("unit"),
        amount,
    );
    let status = match value["sync_status"].as_str() {
        Some("synced") | None => "",
        _ => " (price pending; current billing applies)",
    };
    let mut prices = vec![format!("{rate}{status}")];
    if let Some(components) = value["components"].as_array() {
        prices.extend(
            components
                .iter()
                .map(|component| lane_price_label(Some(component))),
        );
    }
    let mut label = prices.join(" + ");
    // Operation prices replace the base request price; they are not additive.
    if let Some(operations) = value["operations"]
        .as_array()
        .filter(|operations| !operations.is_empty())
    {
        let operations: Vec<String> = operations
            .iter()
            .map(|operation| {
                format!(
                    "{} {}{}",
                    operation["operation"].as_str().unwrap_or("?"),
                    operation["credits_per_unit"].as_str().unwrap_or("?"),
                    match operation["sync_status"].as_str() {
                        Some("synced") | None => "",
                        _ => " (pending)",
                    }
                )
            })
            .collect();
        label.push_str(&format!("; operations: {}", operations.join(", ")));
    }
    label
}

pub(crate) fn platform_config_label(value: &Value) -> String {
    if value["platform_key"].is_null() {
        return if value["legacy_public_master"] == true {
            "enabled, public (implicit)"
        } else {
            "not configured"
        }
        .into();
    }
    format!(
        "{}, {}",
        if value["platform_key"]["enabled"] == true {
            "enabled"
        } else {
            "disabled"
        },
        value["platform_key"]["audience"]
            .as_str()
            .unwrap_or("restricted")
    )
}

pub(crate) fn catalog_error(error: anyhow::Error) -> anyhow::Error {
    if error
        .downcast_ref::<crate::api::ApiError>()
        .is_some_and(|e| e.status() == reqwest::StatusCode::NOT_FOUND)
    {
        error.context("--catalog-admin requires a catalog service ID or catalog slug; a connection ID cannot identify the admin catalog row")
    } else {
        error
    }
}

pub(crate) async fn fetch_catalog_service(api: &mut ApiClient, reference: &str) -> Result<Value> {
    match api.get(&format!("/services/{reference}")).await {
        Ok(service) => Ok(service),
        Err(error)
            if uuid::Uuid::parse_str(reference).is_err()
                && error
                    .downcast_ref::<crate::api::ApiError>()
                    .is_some_and(|e| e.status() == reqwest::StatusCode::NOT_FOUND) =>
        {
            // Discovery entries intentionally omit catalog IDs. Resolve a
            // listed slug from admin service responses, which carry the ID
            // required for catalog updates. Unlisted rows can still use IDs.
            let listing: Value = api
                .get("/services?include_inactive=true")
                .await
                .map_err(catalog_error)?;
            let rows = listing["services"].as_array().cloned().unwrap_or_default();
            super::super::admin_catalog::unambiguous_row(&rows, reference)?
                .cloned()
                .ok_or_else(|| catalog_error(error))
        }
        Err(error) => Err(catalog_error(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Commands, ServiceCommands};
    use clap::Parser;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, method, path},
    };
    #[test]
    fn platform_and_admin_flags_parse_and_conflict() {
        let cli =
            Cli::try_parse_from(["nyxid", "service", "add", "llm-xai", "--platform-key"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Service {
                command: ServiceCommands::Add {
                    platform_key: true,
                    ..
                }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["nyxid", "keys"]).unwrap().command,
            Commands::Keys(_)
        ));
        for flag in [
            "--oauth",
            "--device-code",
            "--custom",
            "--ws-frame-clear",
            "--no-wait",
        ] {
            assert!(
                Cli::try_parse_from(["nyxid", "service", "add", "llm-xai", "--platform-key", flag])
                    .is_err()
            );
        }
        assert!(
            Cli::try_parse_from([
                "nyxid",
                "service",
                "update",
                "id",
                "--use-platform-key",
                "--use-own-key"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "nyxid",
                "service",
                "update",
                "id",
                "--inference-protocol",
                "unknown"
            ])
            .is_err()
        );
        let cli = Cli::try_parse_from([
            "nyxid",
            "service",
            "update",
            "id",
            "--platform-key-enabled",
            "true",
            "--platform-key-audience",
            "restricted",
            "--byok-free",
            "--platform-key-price",
            "0.125",
            "--platform-key-metric",
            "tokens",
        ])
        .unwrap();
        assert!(
            matches!(cli.command, Commands::Service { command: ServiceCommands::Update { catalog, .. } } if catalog.is_requested() && catalog.byok_free)
        );
    }
    fn parse_update(flags: &[&str]) -> CatalogServiceArgs {
        let mut argv = vec!["nyxid", "service", "update", "id"];
        argv.extend_from_slice(flags);
        let cli = Cli::try_parse_from(argv).unwrap();
        let Commands::Service {
            command: ServiceCommands::Update { catalog, .. },
        } = cli.command
        else {
            panic!("update expected")
        };
        catalog
    }

    #[tokio::test]
    async fn personal_model_key_flag_preserves_inference_and_conflicts_with_clear() {
        let mut api = ApiClient::new("http://127.0.0.1:1", "test".into()).unwrap();
        let current = json!({"inference":{"wire_protocol":"openai_responses","model_list":true}});
        let args = parse_update(&["--inference-accepts-own-keys", "false"]);
        assert!(args.is_requested());
        let mut body = json!({});
        args.apply_update(&mut api, &current, &mut body)
            .await
            .unwrap();
        let mut expected = current.clone();
        expected["inference"]["accepts_own_keys"] = false.into();
        assert_eq!(body, expected);
        assert!(inference_summary(&body).contains("personal model keys disabled"));
        let clear = parse_update(&[
            "--inference-protocol",
            "none",
            "--inference-accepts-own-keys",
            "true",
        ]);
        assert!(
            clear
                .apply_update(&mut api, &current, &mut body)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn component_flags_update_preserve_and_clear_prices() {
        let args = parse_update(&[
            "--byok-component",
            "output_tokens=0.000000250001",
            "--byok-component",
            "images=2",
        ]);
        assert!(args.is_requested());
        let mut api = ApiClient::new("http://127.0.0.1:1", "test".into()).unwrap();
        let current = json!({"billing": {"resale_billable": true, "byok_pricing": {
            "metric": "input_tokens", "credits_per_unit": "0.000000000001", "sync_status": "synced", "lago_metric_code": "primary",
            "components": [{"metric": "cache_read_tokens", "credits_per_unit": "0.000000000002", "sync_status": "synced", "lago_metric_code": "cache"}]
        }}});
        let mut body = json!({});
        args.apply_update(&mut api, &current, &mut body)
            .await
            .unwrap();
        let lane = &body["billing"]["byok_pricing"];
        assert_eq!(lane["components"].as_array().unwrap().len(), 3);
        assert_eq!(lane["components"][1]["credits_per_unit"], "0.000000250001");
        assert_eq!(
            lane["components"][0],
            json!({"metric": "cache_read_tokens", "credits_per_unit": "0.000000000002"})
        );
        assert!(lane.get("sync_status").is_none());
        assert!(lane_price_label(Some(lane)).contains("output: 0.250001 credits / 1M tokens"));
        assert_eq!(body["billing"]["resale_billable"], true);
        let mut cleared = json!({});
        parse_update(&["--byok-clear-components"])
            .apply_update(&mut api, &body, &mut cleared)
            .await
            .unwrap();
        assert_eq!(cleared["billing"]["byok_pricing"]["components"], json!([]));
        assert_eq!(
            cleared["billing"]["byok_pricing"]["credits_per_unit"],
            "0.000000000001"
        );
        let duplicate = parse_update(&[
            "--byok-component",
            "images=1",
            "--byok-component",
            "images=2",
        ]);
        assert!(
            duplicate
                .apply_update(&mut api, &current, &mut json!({}))
                .await
                .is_err()
        );
        for value in [
            "images=0.0000000000001",
            "unknown=1",
            "images=1000000.000000000001",
        ] {
            assert!(
                Cli::try_parse_from([
                    "nyxid",
                    "service",
                    "update",
                    "id",
                    "--byok-component",
                    value
                ])
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn operation_flags_set_replace_clear_and_require_a_requests_lane() {
        let parse = |flags: &[&str]| {
            let mut argv = vec!["nyxid", "service", "update", "id"];
            argv.extend_from_slice(flags);
            let cli = Cli::try_parse_from(argv).unwrap();
            let Commands::Service {
                command: ServiceCommands::Update { catalog, .. },
            } = cli.command
            else {
                panic!("update expected")
            };
            catalog
        };
        let mut api = ApiClient::new("http://127.0.0.1:1", "test".into()).unwrap();
        let current = json!({"billing": {"byok_pricing": {
            "metric": "requests", "credits_per_unit": "1", "sync_status": "synced", "lago_metric_code": "primary",
            "operations": [{"operation": "get_me", "credits_per_unit": "2", "sync_status": "synced",
                "lago_metric_code": "platform_svc_api-twitter_byok_op_get_me"}]
        }}});
        let args = parse(&[
            "--byok-operation",
            "get_me=3",
            "--byok-operation",
            "channel_dm_send=0.015",
        ]);
        assert!(args.is_requested());
        let mut body = json!({});
        args.apply_update(&mut api, &current, &mut body)
            .await
            .unwrap();
        let lane = &body["billing"]["byok_pricing"];
        assert_eq!(
            lane["operations"],
            json!([
                {"operation": "get_me", "credits_per_unit": "3"},
                {"operation": "channel_dm_send", "credits_per_unit": "0.015"},
            ])
        );
        assert_eq!(lane["credits_per_unit"], "1");
        let mut cleared = json!({});
        parse(&["--byok-clear-operations"])
            .apply_update(&mut api, &current, &mut cleared)
            .await
            .unwrap();
        assert_eq!(cleared["billing"]["byok_pricing"]["operations"], json!([]));
        // Operation prices exist only on Requests lanes.
        let error = parse(&["--byok-metric", "tokens"])
            .apply_update(&mut api, &current, &mut json!({}))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("--byok-clear-operations"));
        let mut switched = json!({});
        parse(&["--byok-metric", "tokens", "--byok-clear-operations"])
            .apply_update(&mut api, &current, &mut switched)
            .await
            .unwrap();
        assert_eq!(switched["billing"]["byok_pricing"]["metric"], "tokens");
        for value in ["=1", "get_me", "get_me=-1", "get_me=0.0000000000001"] {
            assert!(
                Cli::try_parse_from([
                    "nyxid",
                    "service",
                    "update",
                    "id",
                    "--platform-key-operation",
                    value
                ])
                .is_err()
            );
        }
        assert_eq!(
            lane_price_label(Some(&json!({"metric": "requests", "credits_per_unit": "1",
            "operations": [
                {"operation": "get_me", "credits_per_unit": "3", "sync_status": "synced"},
                {"operation": "channel_dm_send", "credits_per_unit": "5", "sync_status": "pending"},
            ]}))),
            "1 credits / request; operations: get_me 3, channel_dm_send 5 (pending)"
        );
    }

    #[tokio::test]
    async fn platform_connection_uses_only_unified_provisioning() {
        let server = MockServer::start().await;
        Mock::given(method("POST")).and(path("/api/v1/keys"))
            .and(body_json(json!({ "service_slug":"llm-xai", "label":"llm-xai", "use_platform_key":true, "admin_only":false })))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"slug":"llm-xai", "credential_binding":"platform"})))
            .expect(1).mount(&server).await;
        let auth = crate::test_support::mock_auth(server.uri());
        let mut api = ApiClient::from_auth_checked(&auth).await.unwrap();
        connect_platform(&mut api, "llm-xai", None, None, None, false, auth.output)
            .await
            .unwrap();
    }
    #[tokio::test]
    async fn admin_lane_update_preserves_other_charges_and_restricted_owners() {
        let server = MockServer::start().await;
        let auth = crate::test_support::mock_auth(server.uri());
        let mut api = ApiClient::from_auth_checked(&auth).await.unwrap();
        let owner = uuid::Uuid::new_v4().to_string();
        let current = json!({"platform_key":{"enabled":true,"audience":"restricted","allowed_owner_ids":[owner]},
            "billing":{"resale_billable":true,"platform_billable":true,"platform_key_pricing":{"metric":"tokens","credits_per_unit":"2"}}});
        let args = CatalogServiceArgs {
            byok_price: Some("0.1".into()),
            platform_key_deny: vec![owner],
            ..Default::default()
        };
        let mut body = json!({});
        args.apply_update(&mut api, &current, &mut body)
            .await
            .unwrap();
        assert_eq!(body["billing"]["resale_billable"], true);
        assert_eq!(
            body["billing"]["platform_key_pricing"],
            current["billing"]["platform_key_pricing"]
        );
        assert_eq!(body["platform_key"]["allowed_owner_ids"], json!([]));
        assert_eq!(body["billing"]["byok_pricing"]["credits_per_unit"], "0.1");
    }
    #[test]
    fn renders_inference_and_old_binding_fallback() {
        assert_eq!(inference_summary(&json!({})), "-");
        let summary = inference_summary(
            &json!({"inference":{"wire_protocol":"openai_completions","binding":"user","status_slug":"xai","model_list":true,"realtime":true}}),
        );
        assert_eq!(
            summary,
            "openai_completions / user / models / realtime / status: xai"
        );
        assert_eq!(
            super::super::credential_binding(
                &json!({"credential_binding":"platform","api_key_id":"retained"})
            ),
            "platform"
        );
        assert_eq!(super::super::credential_binding(&json!({})), "user");
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;
    use crate::cli::{Cli, Commands, ServiceCommands};
    use clap::Parser;
    #[tokio::test]
    async fn catalog_slug_resolves_admin_service_list_without_discovery_ids() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/services/chrono-llm-public"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let row =
            json!({"id":"catalog-id", "slug":"chrono-llm-public", "legacy_public_master":true});
        Mock::given(method("GET"))
            .and(path("/api/v1/services"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"services":[row.clone()]})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let mut api = ApiClient::new(&server.uri(), "token".into()).unwrap();
        assert_eq!(
            fetch_catalog_service(&mut api, "chrono-llm-public")
                .await
                .unwrap(),
            row
        );
    }
    #[test]
    fn price_labels_cover_free_missing_pending_and_synced() {
        assert_eq!(lane_price_label(None), "not configured");
        assert_eq!(lane_price_label(Some(&Value::Null)), "free");
        assert_eq!(
            lane_price_label(Some(
                &json!({"metric":"tokens","credits_per_unit":"0.01","sync_status":"synced"})
            )),
            "10,000 credits / 1M tokens"
        );
        for status in ["pending", "failed"] {
            assert_eq!(
                lane_price_label(Some(
                    &json!({"metric":"requests","credits_per_unit":"2","sync_status":status})
                )),
                "2 credits / request (price pending; current billing applies)"
            );
        }
    }
    #[test]
    fn admin_show_parses_and_labels_implicit_public_config() {
        let cli = Cli::try_parse_from([
            "nyxid",
            "service",
            "show",
            "chrono-llm-public",
            "--catalog-admin",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::Service {
                command: ServiceCommands::Show {
                    catalog_admin: true,
                    ..
                }
            }
        ));
        assert_eq!(
            platform_config_label(&json!({"legacy_public_master":true,"platform_key":null})),
            "enabled, public (implicit)"
        );
        assert_eq!(
            platform_config_label(&json!({"platform_key":{"enabled":false,"audience":"public"}})),
            "disabled, public"
        );
    }
    #[tokio::test]
    async fn catalog_404_explains_catalog_identity_and_implicit_updates_preserve_public() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let server = MockServer::start().await;
        let id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/services/{id}")))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let mut api = ApiClient::new(&server.uri(), "token".into()).unwrap();
        let error = fetch_catalog_service(&mut api, id).await.unwrap_err();
        assert!(error.to_string().contains("catalog service ID"));
        let args = CatalogServiceArgs {
            platform_key_enabled: Some(true),
            ..Default::default()
        };
        let mut body = json!({});
        args.apply_update(&mut api, &json!({"legacy_public_master":true}), &mut body)
            .await
            .unwrap();
        assert_eq!(body["platform_key"]["audience"], "public");
    }
}

pub fn validate_creation_source(endpoint_url: Option<&str>, twin_of: Option<&str>) -> Result<()> {
    if endpoint_url.is_none() && twin_of.is_none() {
        bail!("Catalog creation requires --endpoint-url or --twin-of");
    }
    Ok(())
}

#[cfg(test)]
mod creation_source_tests {
    use super::*;
    #[test]
    fn catalog_creation_requires_transport_or_twin_before_authentication() {
        assert_eq!(
            validate_creation_source(None, None)
                .unwrap_err()
                .to_string(),
            "Catalog creation requires --endpoint-url or --twin-of"
        );
        assert!(validate_creation_source(Some("https://example.com"), None).is_ok());
        assert!(validate_creation_source(None, Some("api-twitter")).is_ok());
    }
}
