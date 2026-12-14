use super::*;
use crate::models::{
    billing_target::BillingTargetKind,
    usage_allowance::{AllowanceRecurrence, UsageAllowance},
};

const STATUS: &str = "/api/v1/billing/credit-status";

#[tokio::test]
async fn account_status_running_http_observes_money_and_allowances_without_writes() {
    let db = connect_test_database("account_credit_http").await.unwrap();
    let owner = insert_owner(&db).await;
    let stranger = insert_owner(&db).await;
    let lago = Arc::new(NoLago::default());
    let state = view_state(db.clone(), lago.clone());
    let token = route_access_token(&state, &owner);
    let app = mounted_app(&state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let url = format!("http://{address}{STATUS}");
    let response = client.get(&url).bearer_auth(&token).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["wallet_status"], "unconfigured");
    assert!(body["available"].is_null());
    assert_eq!(
        db.collection::<Document>(BILLING_WALLET)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );

    let wallet = insert_wallet(&db, &owner).await;
    let now = Utc::now();
    let allowance = UsageAllowance {
        id: Uuid::new_v4().to_string(),
        bundle_id: None,
        service_id: Uuid::new_v4().to_string(),
        service_slug: "model".into(),
        metric: BillingMetric::Tokens,
        quantity: 100,
        recurrence: AllowanceRecurrence::Daily,
        target_kind: BillingTargetKind::SelectedUsers,
        target_user_ids: vec![owner.clone()],
        target_org_ids: vec![],
        target_group_ids: vec![],
        is_active: true,
        created_by: owner.clone(),
        created_at: now,
        updated_at: now,
    };
    db.collection::<UsageAllowance>("usage_allowances")
        .insert_one(&allowance)
        .await
        .unwrap();
    let before = financial_state(&db).await;
    for _ in 0..2 {
        let response = client.get(&url).bearer_auth(&token).send().await.unwrap();
        assert_eq!(response.status(), 200);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["wallet_status"], "available");
        assert_eq!(body["freshness"], "current");
        assert_eq!(body["available"], "7.123456789006");
        assert_eq!(body["allowances"][0]["available_quantity"], 100);
        assert!(body["allowances"][0]["resets_at"].is_string());
    }
    assert_eq!(financial_state(&db).await, before);
    assert_eq!(
        db.collection::<Document>("usage_allowance_periods")
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    // The supported maximum mixes existing and absent periods without materializing rows.
    let mut definitions = vec![allowance.clone()];
    for _ in 1..128 {
        let mut definition = allowance.clone();
        definition.id = Uuid::new_v4().to_string();
        definitions.push(definition);
    }
    db.collection::<UsageAllowance>("usage_allowances")
        .insert_many(&definitions[1..])
        .await
        .unwrap();
    let window = crate::services::billing::allowances::allowance_window(
        allowance.recurrence,
        allowance.created_at,
        now,
    );
    for (definition, consumed, reserved) in [
        (&definitions[0], 25_i64, 15_i64),
        (&definitions[127], 120, 5),
    ] {
        db.collection::<Document>("usage_allowance_periods").insert_one(doc! {
            "_id": crate::services::billing::allowances::period_id(&definition.id, &owner, window.start),
            "allowance_id": &definition.id, "owner_user_id": &owner,
            // An older total must not override the current definition's floor.
            "total_quantity":500_i64, "consumed_quantity":consumed, "reserved_quantity":reserved,
            "period_start": bson::DateTime::from_chrono(window.start),
            "period_end": window.end.map(bson::DateTime::from_chrono),
            "created_at": bson::DateTime::from_chrono(now), "updated_at": bson::DateTime::from_chrono(now),
        }).await.unwrap();
    }
    let periods = || async {
        db.collection::<Document>("usage_allowance_periods")
            .find(doc! {})
            .sort(doc! {"_id":1})
            .await
            .unwrap()
            .try_collect::<Vec<Document>>()
            .await
            .unwrap()
    };
    let periods_before = periods().await;
    let money_before = financial_state(&db).await;
    let response = client.get(&url).bearer_auth(&token).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    let projected = body["allowances"].as_array().unwrap();
    assert_eq!(projected.len(), 128);
    for definition in &definitions {
        let item = projected
            .iter()
            .find(|item| item["id"] == definition.id)
            .unwrap();
        let expected = if definition.id == definitions[0].id {
            60
        } else if definition.id == definitions[127].id {
            0
        } else {
            100
        };
        assert_eq!(item["available_quantity"], expected);
    }
    assert_eq!(financial_state(&db).await, money_before);
    assert_eq!(periods().await, periods_before);
    let response = client
        .get(format!("{url}?owner_id={stranger}"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert!(!response.text().await.unwrap().contains("7.123456789006"));

    db.collection::<Document>(BILLING_WALLET).update_one(doc!{"_id":&wallet.id},
        doc!{"$set":{"balance_synced_at":bson::DateTime::from_chrono(now - Duration::minutes(6))}}).await.unwrap();
    let body: Value = client
        .get(&url)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["freshness"], "stale");
    db.collection::<Document>(BILLING_WALLET).update_one(doc!{"_id":&wallet.id},
        doc!{"$set":{"balance_credits":Credits::ZERO.decimal(), "balance_synced_at":bson::DateTime::now()}}).await.unwrap();
    let body: Value = client
        .get(&url)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["wallet_status"], "exhausted");
    assert_eq!(body["freshness"], "current");

    for scope in [
        "account:read",
        crate::services::account_credit_status::READ_SCOPE,
    ] {
        let delegated = crate::crypto::jwt::generate_delegated_access_token(
            &state.jwt_keys,
            &state.config,
            &Uuid::parse_str(&owner).unwrap(),
            scope,
            "cma-test",
            60,
            None,
        )
        .unwrap();
        let response = client
            .get(&url)
            .bearer_auth(delegated)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status().as_u16(),
            if scope == "account:read" { 403 } else { 200 }
        );
    }
    // The same account selector preserves organization wallet management ACLs.
    let org = Uuid::new_v4().to_string();
    db.collection::<User>(USERS)
        .insert_one(crate::test_utils::test_user(&org, UserType::Org))
        .await
        .unwrap();
    let membership = crate::test_utils::test_membership(
        &org,
        &owner,
        crate::models::org_membership::OrgRole::Admin,
        None,
    );
    db.collection::<crate::models::org_membership::OrgMembership>("org_memberships")
        .insert_one(&membership)
        .await
        .unwrap();
    let response = client
        .get(format!("{url}?owner_id={org}"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    db.collection::<Document>("org_memberships")
        .update_one(
            doc! {"_id": &membership.id},
            doc! {"$set":{"role":"member"}},
        )
        .await
        .unwrap();
    let response = client
        .get(format!("{url}?owner_id={org}"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    // Malformed stored money is unavailable, never a confirmed zero balance.
    db.collection::<Document>(BILLING_WALLET)
        .update_one(
            doc! {"_id": &wallet.id},
            doc! {"$set":{"balance_credits":"invalid-money"}},
        )
        .await
        .unwrap();
    let response = client.get(&url).bearer_auth(&token).send().await.unwrap();
    assert_eq!(response.status(), 503);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["freshness"], "unavailable");
    assert!(body["available"].is_null());
    lago.assert_unused();
    server.abort();
    db.drop().await.unwrap();
}
