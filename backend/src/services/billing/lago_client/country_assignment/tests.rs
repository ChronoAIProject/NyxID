use super::*;
use crate::services::billing::lago_client::LagoApi;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

// The same assertions run against Wiremock in ordinary suites and against the
// pinned real Rails/PostgreSQL fixture in the mandatory provider bridge lane.
// Neither mode skips a case. The bridge driver requires the real-mode marker.
#[tokio::test]
async fn country_assignment_http_contract() {
    let fixture = std::env::var("NYXID_COUNTRY_TAX_BRIDGE_FIXTURE").ok();
    let mock;
    let (url, input, key, secret, real) = if let Some(file) = fixture {
        let value: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let url = std::env::var("NYXID_COUNTRY_TAX_BRIDGE_URL").unwrap();
        let parsed = url::Url::parse(&url).unwrap();
        assert_eq!(parsed.scheme(), "http");
        assert_eq!(parsed.host_str(), Some("127.0.0.1"));
        assert!(parsed.port().is_some());
        assert!(parsed.username().is_empty() && parsed.password().is_none());
        (
            url,
            serde_json::from_value::<CountryTaxOperation>(value["request"].clone()).unwrap(),
            value["api_key"].as_str().unwrap().to_owned(),
            value["secret"].as_str().unwrap().to_owned(),
            true,
        )
    } else {
        mock = MockServer::start().await;
        let input = CountryTaxOperation {
            operation_id: uuid::Uuid::new_v4().to_string(),
            customer_external_id: "customer+with/query?marker=1".into(),
            expected_customer_id: uuid::Uuid::new_v4().to_string(),
            expected_billing_entity_code: "seller_sg".into(),
            expected_customer_country: "SG".into(),
            expected_currency: Some("USD".into()),
            expected_timezone: Some("UTC".into()),
            tax_code: "sg_gst_9".into(),
            expected_rate_percent: "9".into(),
        };
        let receipts = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::<
            String,
            Value,
        >::new()));
        let captured = receipts.clone();
        Mock::given(any()).respond_with(move |r: &wiremock::Request| {
            assert_eq!(r.headers.get_all("authorization").iter().count(),1);
            assert_eq!(r.headers.get("authorization").unwrap(), "Bearer fixture-key");
            if r.headers.get("x-nyxid-customer-tax-assignment-key").unwrap() != "fixture-secret-at-least-thirty-two-bytes" {
                return ResponseTemplate::new(403);
            }
            let path = r.url.path();
            if path.ends_with("/capabilities") {return ResponseTemplate::new(200).set_body_json(json!({"supported":true,"protocol_version":1,"apply_taxes_locked":true,"receipt_table_ready":true,"upstream_commit":"32efd35931cca340050c2623d811b14e75d78de9"}));}
            let mut receipts = captured.lock().unwrap();
            if r.method == "POST" {
                let raw: Value = serde_json::from_slice(&r.body).unwrap();
                let request = raw["customer_tax_assignment"].clone();
                let id = request["operation_id"].as_str().unwrap().to_owned();
                if let Some(receipt) = receipts.get(&id) {return ResponseTemplate::new(200).set_body_json(json!({"customer_tax_assignment":receipt}));}
                let mut receipt = request;
                let applied = receipt["expected_currency"] == "USD";
                receipt["outcome"] = json!(if applied {"applied"} else {"conflict_context"});
                receipt["observed_tax_codes"] = json!(["sg_gst_9"]);
                receipt["created_at"] = json!("2026-12-04T00:00:00Z");
                receipts.insert(id,receipt.clone());
                return ResponseTemplate::new(if applied {200} else {409}).set_body_json(json!({"customer_tax_assignment":receipt}));
            }
            receipts.get(path.rsplit('/').next().unwrap()).filter(|receipt|r.url.query_pairs().any(|(key,value)| key=="customer_external_id" && Some(value.as_ref())==receipt["customer_external_id"].as_str()))
                .map_or(ResponseTemplate::new(404), |receipt|ResponseTemplate::new(200).set_body_json(json!({"customer_tax_assignment":receipt,"draft_refresh_pending":false})))
        }).mount(&mock).await;
        (
            mock.uri(),
            input,
            "fixture-key".into(),
            "fixture-secret-at-least-thirty-two-bytes".into(),
            false,
        )
    };
    let client = LagoClient::new(
        url,
        if real {
            key.clone()
        } else {
            "ordinary-profile-key".into()
        },
    )
    .unwrap();
    let policy = CountryTaxPolicy {
        api_key: zeroize::Zeroizing::new(key),
        secret: zeroize::Zeroizing::new(secret),
        ..Default::default()
    };
    assert!(client.country_tax_capability(&policy).await.unwrap());
    assert!(
        client
            .country_tax_receipt(&input.operation_id, &input.customer_external_id, &policy)
            .await
            .unwrap()
            .is_none()
    );
    let receipt = client.assign_country_tax(&input, &policy).await.unwrap();
    assert_eq!(receipt.request, input);
    assert_eq!(receipt.outcome, "applied");
    assert_eq!(receipt.observed_tax_codes, vec![input.tax_code.clone()]);
    assert!(!receipt.draft_refresh_pending);
    let replay = client.assign_country_tax(&input, &policy).await.unwrap();
    assert_eq!(
        serde_json::to_value(&receipt).unwrap(),
        serde_json::to_value(replay).unwrap()
    );
    let fetched = client
        .country_tax_receipt(&input.operation_id, &input.customer_external_id, &policy)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::to_value(&receipt).unwrap(),
        serde_json::to_value(fetched).unwrap()
    );
    assert!(
        client
            .country_tax_receipt(&input.operation_id, "mismatched-customer", &policy)
            .await
            .unwrap()
            .is_none(),
        "provider receipt GET must refuse the wrong customer in both mock and real Rails modes"
    );
    let mut conflict = input.clone();
    conflict.operation_id = uuid::Uuid::new_v4().to_string();
    conflict.expected_currency = Some("SGD".into());
    let refused = client.assign_country_tax(&conflict, &policy).await.unwrap();
    assert_eq!(refused.request, conflict);
    assert_eq!(refused.outcome, "conflict_context");
    let mut bad_auth = policy.clone();
    bad_auth.secret = zeroize::Zeroizing::new("wrong-secret-at-least-thirty-two-bytes".into());
    assert_eq!(
        client.country_tax_capability(&bad_auth).await,
        Err(Error::Unsupported)
    );
    if real {
        let customer: Value = client
            .request(
                reqwest::Method::GET,
                &format!(
                    "customers/{}",
                    urlencoding::encode(&input.customer_external_id)
                ),
            )
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let taxes = customer["customer"]["taxes"].as_array().unwrap();
        assert_eq!(taxes.len(), 1);
        assert_eq!(taxes[0]["code"], input.tax_code);
        println!(
            "NYXID_COUNTRY_TAX_RUST_HTTP_BRIDGE_PASS mode=rails_pg protocol=1 apply=1 replay=1 receipt=1 receipt_scope=1 conflict=1 auth_refusal=1 customer_tax_count=1"
        );
    }
}
