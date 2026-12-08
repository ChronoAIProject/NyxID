//! Real-Mongo coverage for the ordinary organization key's implicit default.
use super::*;
use crate::models::user::UserType;
use crate::services::operation_descriptor::build_http_descriptor;
use crate::test_utils::{connect_test_database, test_user};

struct Fixture {
    db: Database,
    org: String,
    service: String,
    key: String,
}

impl Fixture {
    async fn new() -> Self {
        let db = connect_test_database("org_key_approval_default")
            .await
            .expect("real MongoDB required");
        let org = uuid::Uuid::new_v4().to_string();
        let key = uuid::Uuid::new_v4().to_string();
        db.collection(USERS)
            .insert_one(test_user(&org, UserType::Org))
            .await
            .unwrap();
        db.collection::<Document>(crate::models::api_key::COLLECTION_NAME)
            .insert_one(doc! {
                "_id": &key, "user_id": &org, "name": "Deployment",
                "key_prefix": "fixture", "key_hash": "fixture-hash",
                "scopes": "proxy", "is_active": true,
                "created_at": bson::DateTime::now(),
            })
            .await
            .unwrap();
        Self {
            db,
            org,
            service: uuid::Uuid::new_v4().to_string(),
            key,
        }
    }

    async fn resolve(&self, method: &str) -> ApprovalResolution {
        resolve_org_aware_approval(
            &self.db,
            &self.org,
            &self.org,
            &self.service,
            &build_http_descriptor(method, "/projects/app", None),
            false,
            Some(&self.key),
        )
        .await
        .unwrap()
    }

    async fn update_key(&self, update: Document) {
        self.db
            .collection::<Document>(crate::models::api_key::COLLECTION_NAME)
            .update_one(doc! {"_id": &self.key}, update)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn ordinary_org_key_has_no_implicit_approval_but_explicit_settings_win() {
    let f = Fixture::new().await;
    for method in ["GET", "PUT", "DELETE"] {
        let resolution = f.resolve(method).await;
        assert!(!resolution.required, "{method}");
        assert_eq!(resolution.effect, ApprovalEffect::AutoAllow);
        assert_eq!(
            resolution.global_mode,
            Some(approval_policy::GlobalApprovalMode::Off)
        );
    }
    assert_eq!(
        f.db.collection::<Document>(REQUESTS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );

    let mut channel = super::notification_service::default_channel(&f.org);
    channel.approval_required = Some(true);
    f.db.collection(CHANNELS).insert_one(channel).await.unwrap();
    assert!(f.resolve("GET").await.required);
    assert!(f.resolve("PUT").await.required);
    f.db.collection::<Document>(CHANNELS)
        .update_one(
            doc! {"user_id": &f.org},
            doc! {"$set": {"approval_required": false}},
        )
        .await
        .unwrap();
    assert!(!f.resolve("PUT").await.required);

    let now = Utc::now();
    let mut policy = ServiceApprovalConfig {
        id: uuid::Uuid::new_v4().to_string(),
        user_id: f.org.clone(),
        service_id: f.service.clone(),
        service_name: "Deployment".into(),
        approval_required: true,
        approval_mode: ApprovalMode::PerRequest,
        rules: vec![],
        default_effect: None,
        disabled: false,
        grant_expiry_days: None,
        approvers: Default::default(),
        created_at: now,
        updated_at: now,
    };
    f.db.collection::<ServiceApprovalConfig>(SERVICE_APPROVAL_CONFIGS)
        .insert_one(&policy)
        .await
        .unwrap();
    let required = f.resolve("PUT").await;
    assert!(required.required && required.from_org_policy);
    policy.default_effect = Some(ApprovalEffect::Deny);
    f.db.collection::<ServiceApprovalConfig>(SERVICE_APPROVAL_CONFIGS)
        .replace_one(doc! {"_id": &policy.id}, &policy)
        .await
        .unwrap();
    assert_eq!(f.resolve("PUT").await.effect, ApprovalEffect::Deny);
}

#[tokio::test]
async fn org_default_does_not_extend_to_assistant_or_durable_credentials() {
    let f = Fixture::new().await;
    for fields in [
        doc! {"assistant_agent_owner_id": &f.org},
        doc! {"assistant_group_id": "group"},
        doc! {"platform": crate::services::assistant_agent_credential_service::ASSISTANT_PLATFORM},
        doc! {"purpose": "scheduled_invocation"},
        doc! {"purpose": "permission_bound"},
        doc! {"is_active": false},
        doc! {"expires_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(1))},
        doc! {"user_id": "another-owner"},
    ] {
        f.update_key(doc! {"$set": fields.clone()}).await;
        assert!(f.resolve("PUT").await.required, "{fields:?}");
        let unset: Document = fields
            .keys()
            .filter(|key| !matches!(key.as_str(), "user_id" | "is_active"))
            .map(|key| (key.clone(), bson::Bson::String(String::new())))
            .collect();
        f.update_key(doc! {"$unset": unset, "$set": {"user_id": &f.org, "is_active": true}})
            .await;
    }
    assert!(!f.resolve("PUT").await.required);
    f.db.collection::<Document>(crate::models::api_key::COLLECTION_NAME)
        .delete_one(doc! {"_id": &f.key})
        .await
        .unwrap();
    assert!(f.resolve("PUT").await.required);
}

#[tokio::test]
async fn personal_key_on_org_connection_retains_writes_only_default() {
    let f = Fixture::new().await;
    let actor = uuid::Uuid::new_v4().to_string();
    f.db.collection(USERS)
        .insert_one(test_user(&actor, UserType::Person))
        .await
        .unwrap();
    f.update_key(doc! {"$set": {"user_id": &actor}}).await;
    let resolution = resolve_org_aware_approval(
        &f.db,
        &actor,
        &f.org,
        &f.service,
        &build_http_descriptor("PUT", "/projects/app", None),
        false,
        Some(&f.key),
    )
    .await
    .unwrap();
    assert!(resolution.required);
    assert_eq!(
        resolution.global_mode,
        Some(approval_policy::GlobalApprovalMode::WritesOnly)
    );
}
