use super::*;
use crate::models::{
    audit_log::{AuditLog, COLLECTION_NAME as AUDIT},
    service_approval_config::COLLECTION_NAME as POLICIES,
    user::UserType,
    user_service::{COLLECTION_NAME as SERVICES, UserService},
};
use crate::test_utils::{
    connect_transaction_test_database, init_test_audit_chain_hmac_key, test_encryption_keys,
    test_user, test_user_service,
};

pub(crate) struct Fixture {
    pub db: Database,
    pub user: String,
    pub client: OauthClient,
    pub secret: String,
    pub service: String,
    pub old: CreatedApiKey,
}

async fn test_client(db: &Database, user: &str, services: Vec<String>) -> (OauthClient, String) {
    let (mut client, secret) = crate::services::oauth_client_service::create_client(
        db,
        "Test app",
        &[],
        "confidential",
        user,
        "",
        "openid proxy",
        Default::default(),
        false,
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    client.client_key_renewal_enabled = true;
    db.collection::<OauthClient>(CLIENTS)
        .replace_one(doc! {"_id":&client.id}, &client)
        .await
        .unwrap();
    consent_service::grant_consent_with_services(
        db,
        user,
        &client.id,
        "openid proxy",
        Some(services),
    )
    .await
    .unwrap();
    (client, secret.unwrap())
}

pub(crate) async fn issue_for_service(
    db: &Database,
    user: &str,
    service: &str,
    renew: bool,
) -> (String, String) {
    let services = vec![service.to_owned()];
    let (client, _) = test_client(db, user, services.clone()).await;
    let create = Operation::Create(Box::new(Creation {
        auth: crate::test_utils::test_auth_user(user),
        selection: Selection {
            name: "Tools".into(),
            description: None,
            scopes: "proxy read".into(),
            services,
            nodes: vec![],
            platform: None,
            rate_limit_per_second: None,
            rate_limit_burst: None,
        },
        attempt: 1,
        hash: hash_token("create"),
    }));
    let created = issued(execute(db, &client, create).await.unwrap());
    if !renew {
        return created;
    }
    let op = Operation::Renew {
        id: created.0,
        attempt: 1,
        hash: hash_token("renew"),
    };
    issued(execute(db, &client, op).await.unwrap())
}

async fn attach_client(db: &Database, key: &str, client: &OauthClient) {
    let ownership = ClientOwnership {
        client_id: client.id.clone(),
        slot: Uuid::new_v4().to_string(),
        attempt: 1,
        predecessor_id: None,
        idempotency_hash: hash_token("initial"),
        confirmed_at: Some(now()),
        issued_at: None,
        retire_at: None,
        ended_at: None,
    };
    key_mutations::update_one(
        db,
        doc! {"_id":key},
        doc! {"$set":{"client_ownership":bson::to_document(&ownership).unwrap()}},
        None,
    )
    .await
    .unwrap();
}

pub(crate) async fn bind_client(
    db: &Database,
    user: &str,
    key: &str,
    services: Vec<String>,
) -> String {
    let (client, _) = test_client(db, user, services.clone()).await;
    key_mutations::update_one(
        db,
        doc! {"_id":key,"user_id":user},
        doc! {"$set":{
            "scopes":"proxy read","allow_all_services":false,"allowed_service_ids":services,
            "allow_all_nodes":false,"expires_at":bson::DateTime::from_chrono(now()+LIFETIME)
        }},
        None,
    )
    .await
    .unwrap();
    attach_client(db, key, &client).await;
    client.id
}

impl Fixture {
    pub async fn new() -> Self {
        init_test_audit_chain_hmac_key();
        let db = connect_transaction_test_database("client_keys").await;
        let user = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user, UserType::Person))
            .await
            .unwrap();
        let service = Uuid::new_v4().to_string();
        db.collection::<UserService>(SERVICES)
            .insert_one(test_user_service(
                &service, &user, "demo", "endpoint", None, None,
            ))
            .await
            .unwrap();
        let (client, secret) = test_client(&db, &user, vec![service.clone()]).await;
        let old = create_api_key(
            &db,
            &user,
            "Demo",
            "proxy read",
            Some(now() + LIFETIME),
            Some("Tools"),
            Some(std::slice::from_ref(&service)),
            Some(&[]),
            Some(false),
            Some(false),
            Some(false),
            Some(4),
            Some(8),
            None,
            None,
        )
        .await
        .unwrap();
        attach_client(&db, &old.id, &client).await;
        Self {
            db,
            user,
            client,
            service,
            old,
            secret,
        }
    }

    async fn call(&self, op: Operation) -> Reply {
        execute(&self.db, &self.client, op).await.unwrap()
    }
    async fn renew(&self, attempt: i64) -> Reply {
        self.call(Operation::Renew {
            id: self.old.id.clone(),
            attempt,
            hash: hash_token("same"),
        })
        .await
    }
    pub(crate) async fn row(&self, id: &str) -> ApiKey {
        self.db
            .collection::<ApiKey>(API_KEYS)
            .find_one(doc! {"_id":id})
            .await
            .unwrap()
            .unwrap()
    }
    async fn active(&self, n: u64) {
        assert_eq!(self.db.collection::<ApiKey>(API_KEYS).count_documents(doc!{"user_id":&self.user,"is_active":true,"client_ownership.client_id":&self.client.id}).await.unwrap(),n);
    }
    pub(crate) async fn expire(&self, days: i64) {
        let expiry = now() - Duration::days(days);
        key_mutations::update_one(&self.db,doc!{"_id":&self.old.id},doc!{"$set":{"expires_at":bson::DateTime::from_chrono(expiry),"created_at":bson::DateTime::from_chrono(expiry-LIFETIME)}},None).await.unwrap();
    }
    async fn events(&self, id: &str, event: &str) -> u64 {
        self.db
            .collection::<AuditLog>(AUDIT)
            .count_documents(doc! {"event_type":event, "event_data.key_id":id})
            .await
            .unwrap()
    }
    async fn policy(&self) -> bson::Document {
        self.db
            .collection::<bson::Document>(POLICIES)
            .find_one(doc! {"_id":"policy"})
            .await
            .unwrap()
            .unwrap()
    }
}

fn issued(reply: Reply) -> (String, String) {
    let Reply::Issued { id, secret, .. } = reply else {
        panic!("expected issuance")
    };
    (id, secret)
}

async fn add_rule_and_binding(f: &Fixture) -> mongodb::Collection<AgentServiceBinding> {
    f.db.collection::<bson::Document>(POLICIES).insert_one(doc!{"_id":"policy","user_id":&f.user,"service_id":&f.service,"rules":[{"api_key_ids":[&f.old.id]}]}).await.unwrap();
    let bindings = f.db.collection::<AgentServiceBinding>(AGENT_BINDINGS);
    bindings
        .insert_one(AgentServiceBinding {
            id: "binding".into(),
            api_key_id: f.old.id.clone(),
            user_id: f.user.clone(),
            user_service_id: f.service.clone(),
            user_api_key_id: "credential".into(),
            created_at: now(),
            updated_at: now(),
        })
        .await
        .unwrap();
    bindings
}

#[tokio::test]
async fn renewed_201_carries_scopes_bindings_and_both_rule_members_until_confirm() {
    let f = Fixture::new().await;
    let bindings = add_rule_and_binding(&f).await;
    let before = f.row(&f.old.id).await;
    let (id, secret) = issued(f.renew(1).await);
    let next = f.row(&id).await;
    assert!(next.key_hash == hash_token(&secret));
    assert_eq!(next.scopes, "proxy read");
    assert_eq!(next.allowed_service_ids, before.allowed_service_ids);
    assert_eq!(next.allowed_node_ids, before.allowed_node_ids);
    assert_eq!(
        next.assistant_operation_scopes,
        before.assistant_operation_scopes
    );
    assert_eq!(next.rate_limit_burst, before.rate_limit_burst);
    assert_eq!(next.description, before.description);
    assert_eq!(
        next.expires_at.unwrap() - next.created_at,
        before.expires_at.unwrap() - before.created_at
    );
    assert_eq!(f.row(&f.old.id).await.expires_at, before.expires_at);
    assert_eq!(
        bindings
            .count_documents(doc! {"user_api_key_id":"credential"})
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        f.policy().await["rules"],
        bson::bson!([{"api_key_ids":[&f.old.id,&id]}])
    );
    for _ in 0..2 {
        assert!(matches!(
            f.call(Operation::Confirm(id.clone())).await,
            Reply::Confirmed
        ));
    }
    assert_eq!(f.events(&id, "client_key_confirmed").await, 1);
    assert!(!f.row(&f.old.id).await.is_active);
    assert_eq!(
        f.policy().await["rules"],
        bson::bson!([{"api_key_ids":[&id]}])
    );
    assert_eq!(bindings.count_documents(doc! {}).await.unwrap(), 1);
    f.call(Operation::End(id)).await;
    assert!(f.policy().await.get_bool("disabled").unwrap());
    assert_eq!(bindings.count_documents(doc! {}).await.unwrap(), 0);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn attempt_used_409_lost_answer_and_idempotency_mismatch() {
    let f = Fixture::new().await;
    let (id, _) = issued(f.renew(1).await);
    assert!(matches!(f.renew(1).await, Reply::Used));
    assert!(matches!(
        f.call(Operation::Renew {
            id: f.old.id.clone(),
            attempt: 2,
            hash: hash_token("other")
        })
        .await,
        Reply::Mismatch
    ));
    issued(f.renew(2).await);
    assert!(!f.row(&id).await.is_active);
    f.active(2).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn attempt_superseded_409_for_renew_and_confirm() {
    let f = Fixture::new().await;
    let (id, _) = issued(f.renew(1).await);
    issued(f.renew(2).await);
    assert!(matches!(f.renew(1).await, Reply::Superseded(2)));
    assert!(matches!(
        f.call(Operation::Confirm(id)).await,
        Reply::Superseded(2)
    ));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn renewal_confirmed_409_returns_only_metadata_even_after_old_key_ends() {
    let f = Fixture::new().await;
    let (id, _) = issued(f.renew(1).await);
    assert!(matches!(
        f.call(Operation::Confirm(id.clone())).await,
        Reply::Confirmed
    ));
    let expiry = f.row(&id).await.expires_at.unwrap();
    assert!(
        matches!(f.renew(2).await,Reply::AlreadyConfirmed{id:actual,expiry:t,attempt:1} if actual==id && t==expiry)
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn consent_required_409_lists_uncovered_services() {
    let f = Fixture::new().await;
    consent_service::grant_consent_with_services(
        &f.db,
        &f.user,
        &f.client.id,
        "openid",
        Some(vec![]),
    )
    .await
    .unwrap();
    assert!(matches!(f.renew(1).await,Reply::Consent(ids) if ids==[f.service.clone()]));
    f.active(1).await;
    f.db.drop().await.unwrap();
}

async fn lose_membership_after_renewal(f: &Fixture) -> String {
    use crate::models::org_membership::{COLLECTION_NAME as MEMBERS, OrgMembership, OrgRole};
    let org = Uuid::new_v4().to_string();
    f.db.collection::<User>(USERS)
        .insert_one(test_user(&org, UserType::Org))
        .await
        .unwrap();
    f.db.collection::<UserService>(SERVICES)
        .update_one(doc! {"_id":&f.service}, doc! {"$set":{"user_id":&org}})
        .await
        .unwrap();
    let membership = crate::test_utils::test_membership(&org, &f.user, OrgRole::Admin, None);
    f.db.collection::<OrgMembership>(MEMBERS)
        .insert_one(&membership)
        .await
        .unwrap();
    let (id, _) = issued(f.renew(1).await);
    f.db.collection::<OrgMembership>(MEMBERS)
        .update_one(
            doc! {"_id":&membership.id},
            doc! {"$set":{"revoked_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn lost_membership_409_before_inactive_account_for_renew_and_confirm() {
    let f = Fixture::new().await;
    let id = lose_membership_after_renewal(&f).await;
    f.db.collection::<User>(USERS)
        .update_one(doc! {"_id":&f.user}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert!(matches!(f.renew(1).await, Reply::Used));
    assert!(matches!(f.renew(2).await, Reply::KeyEnded));
    assert!(matches!(
        f.call(Operation::Confirm(id.clone())).await,
        Reply::KeyEnded
    ));
    assert!(ownership(&f.row(&id).await).unwrap().confirmed_at.is_none());
    f.active(2).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn key_ended_409_after_loss_of_service_access_or_owner_delete() {
    let f = Fixture::new().await;
    let id = lose_membership_after_renewal(&f).await;
    assert!(matches!(
        f.call(Operation::Confirm(id)).await,
        Reply::KeyEnded
    ));
    let before = f.row(&f.old.id).await.state_version;
    assert!(matches!(f.renew(2).await, Reply::KeyEnded));
    assert_eq!(f.row(&f.old.id).await.state_version, before);
    f.active(2).await;
    delete_api_key(&f.db, &f.user, &f.old.id).await.unwrap();
    f.active(0).await;
    assert!(matches!(f.renew(1).await, Reply::KeyEnded));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn account_inactive_409_before_consent() {
    let f = Fixture::new().await;
    f.db.collection::<Consent>(CONSENTS)
        .delete_many(doc! {})
        .await
        .unwrap();
    f.db.collection::<User>(USERS)
        .update_one(doc! {"_id":&f.user}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert!(matches!(f.renew(1).await, Reply::Inactive));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn renewal_window_over_410_and_expired_end_is_repeatable_without_consent() {
    let f = Fixture::new().await;
    f.expire(91).await;
    assert!(matches!(f.renew(1).await, Reply::WindowOver));
    f.db.collection::<Consent>(CONSENTS)
        .delete_many(doc! {})
        .await
        .unwrap();
    let op = || Operation::End(f.old.id.clone());
    let Reply::Ended(t) = f.call(op()).await else {
        panic!("end")
    };
    assert!(matches!(f.call(op()).await,Reply::Ended(t2) if t2==t));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn renewal_not_allowed_403_switch_off_between_attempts_still_allows_end() {
    let f = Fixture::new().await;
    f.expire(89).await;
    issued(f.renew(1).await);
    f.db.collection::<OauthClient>(CLIENTS)
        .update_one(
            doc! {"_id":&f.client.id},
            doc! {"$set":{"client_key_renewal_enabled":false}},
        )
        .await
        .unwrap();
    assert!(matches!(f.renew(2).await, Reply::Forbidden));
    assert!(matches!(
        f.call(Operation::End(f.old.id.clone())).await,
        Reply::Ended(_)
    ));
    f.active(0).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn key_not_found_404_for_missing_foreign_and_personally_rotated_keys() {
    let f = Fixture::new().await;
    assert!(matches!(
        f.call(Operation::End("unknown".into())).await,
        Reply::Missing
    ));
    let mut other = f.client.clone();
    other.id = Uuid::new_v4().to_string();
    f.db.collection::<OauthClient>(CLIENTS)
        .insert_one(&other)
        .await
        .unwrap();
    assert!(matches!(
        execute(&f.db, &other, Operation::End(f.old.id.clone()))
            .await
            .unwrap(),
        Reply::Missing
    ));
    issued(f.renew(1).await);
    let keys = Arc::new(test_encryption_keys());
    let rotated = rotate_api_key(&f.db, &keys, &f.user, &f.old.id)
        .await
        .unwrap();
    f.active(0).await;
    assert!(matches!(f.renew(2).await, Reply::KeyEnded));
    assert!(matches!(
        f.call(Operation::End(rotated.id.clone())).await,
        Reply::Missing
    ));
    let again = rotate_api_key(&f.db, &keys, &f.user, &rotated.id)
        .await
        .unwrap();
    assert!(f.row(&again.id).await.client_ownership.is_none());
    assert!(!f.row(&rotated.id).await.is_active);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn workers_with_same_attempt_then_two_and_three_serialize() {
    let f = Fixture::new().await;
    crate::db::ensure_indexes(&f.db).await.unwrap();
    let pair = tokio::join!(f.renew(1), f.renew(1));
    assert!(matches!(
        pair,
        (Reply::Issued { .. }, Reply::Used) | (Reply::Used, Reply::Issued { .. })
    ));
    let (second, third) = tokio::join!(f.renew(2), f.renew(3));
    assert!(matches!(
        second,
        Reply::Issued { .. } | Reply::Superseded(3)
    ));
    assert!(matches!(third, Reply::Issued { attempt: 3, .. }));
    f.active(2).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn observe_does_not_confirm_and_first_use_keeps_old_for_nine_but_not_eleven_minutes() {
    let f = Fixture::new().await;
    let (id, secret) = issued(f.renew(1).await);
    observe_api_key(&f.db, &secret).await.unwrap();
    assert!(ownership(&f.row(&id).await).unwrap().confirmed_at.is_none());
    validate_api_key(&f.db, &secret).await.unwrap();
    let at = ownership(&f.row(&id).await).unwrap().confirmed_at.unwrap();
    let expiry = f.row(&f.old.id).await.expires_at.unwrap();
    assert_eq!(expiry, at + Duration::minutes(10));
    assert_eq!(
        ownership(&f.row(&f.old.id).await).unwrap().retire_at,
        Some(expiry)
    );
    validate_api_key(&f.db, &secret).await.unwrap();
    assert_eq!(f.row(&f.old.id).await.expires_at, Some(expiry));
    assert!(matches!(f.renew(2).await, Reply::AlreadyConfirmed { .. }));
    // Shift the stored deadline relative to the real validation clock.
    for elapsed in [9, 11] {
        let remaining = expiry - (at + Duration::minutes(elapsed));
        let shifted = bson::DateTime::from_chrono(now() + remaining);
        key_mutations::update_one(
            &f.db,
            doc! {"_id":&f.old.id},
            doc! {"$set":{"expires_at":shifted, "client_ownership.retire_at":shifted}},
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            validate_api_key(&f.db, &f.old.full_key).await.is_ok(),
            elapsed == 9
        );
        expire_overlaps(&f.db).await.unwrap();
        let old = f.row(&f.old.id).await;
        assert_eq!(old.is_active, elapsed == 9);
        assert_eq!(ownership(&old).unwrap().retire_at.is_some(), elapsed == 9);
    }
    f.active(1).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn first_use_never_extends_expiry_and_explicit_confirmation_ends_overlap() {
    let f = Fixture::new().await;
    let (id, secret) = issued(f.renew(1).await);
    let expiry = now() + Duration::minutes(2);
    key_mutations::update_one(
        &f.db,
        doc! {"_id":&f.old.id},
        doc! {"$set":{"expires_at":bson::DateTime::from_chrono(expiry)}},
        None,
    )
    .await
    .unwrap();
    validate_api_key(&f.db, &secret).await.unwrap();
    assert_eq!(f.row(&f.old.id).await.expires_at, Some(expiry));
    assert_eq!(
        ownership(&f.row(&f.old.id).await).unwrap().retire_at,
        Some(expiry)
    );
    assert!(matches!(
        f.call(Operation::Confirm(id)).await,
        Reply::Confirmed
    ));
    assert!(validate_api_key(&f.db, &f.old.full_key).await.is_err());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn first_use_and_replacement_cannot_both_win() {
    let f = Fixture::new().await;
    let (id, secret) = issued(f.renew(1).await);
    let (used, renewed) = tokio::join!(validate_api_key(&f.db, &secret), f.renew(2));
    match renewed {
        Reply::AlreadyConfirmed { id: actual, .. } => {
            assert!(used.is_ok());
            assert_eq!(id, actual);
        }
        Reply::Issued { .. } => {
            assert!(matches!(used, Err(AppError::Unauthorized(_))));
            assert!(!f.row(&id).await.is_active);
        }
        _ => panic!("expected confirmation or replacement"),
    }
    f.db.drop().await.unwrap();
}

async fn issue_child(f: &Fixture) -> (String, Zeroizing<String>) {
    let child_id = Uuid::new_v4().to_string();
    let secret = api_key_credential_service::generate_secret();
    let mut tx = transaction_service::begin_journaled(&f.db).await.unwrap();
    api_key_credential_service::issue(
        &f.db,
        &f.row(&f.old.id).await,
        &child_id,
        &Uuid::new_v4().to_string(),
        "child",
        now() + Duration::days(1),
        &secret,
        &mut tx,
    )
    .await
    .unwrap();
    transaction_service::commit(&mut tx).await.unwrap();
    (child_id, secret)
}

#[tokio::test]
async fn withdrawal_and_renewal_leave_no_client_or_child_key() {
    let f = Fixture::new().await;
    let (child_id, _) = issue_child(&f).await;
    let (renewed, revoked) = tokio::join!(
        f.renew(1),
        consent_service::revoke_consent(&f.db, &f.user, &f.client.id)
    );
    revoked.unwrap();
    assert!(matches!(renewed, Reply::Issued { .. } | Reply::KeyEnded));
    assert!(observe_api_key(&f.db, &f.old.full_key).await.is_err());
    assert!(matches!(f.renew(2).await, Reply::KeyEnded));
    clean_withdrawn(&f.db, &mut String::new()).await.unwrap();
    f.active(0).await;
    let child =
        f.db.collection::<ApiKeyCredential>(API_KEY_CREDENTIALS)
            .find_one(doc! {"_id":child_id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        child.revoked_reason,
        Some(CredentialRevokedReason::ParentRevoked)
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn bulk_withdrawal_does_not_depend_on_an_event_receiver() {
    let f = Fixture::new().await;
    issued(f.renew(1).await);
    let mut tx = transaction_service::begin_journaled(&f.db).await.unwrap();
    crate::services::identity_event_service::revoke_consents(&f.db, &mut tx, &f.client.id)
        .await
        .unwrap();
    transaction_service::commit(&mut tx).await.unwrap();
    f.active(2).await;
    assert!(validate_api_key(&f.db, &f.old.full_key).await.is_err());
    assert!(matches!(f.renew(2).await, Reply::KeyEnded));
    f.db.collection::<OauthClient>(CLIENTS)
        .delete_one(doc! {"_id":&f.client.id})
        .await
        .unwrap();
    assert!(observe_api_key(&f.db, &f.old.full_key).await.is_err());
    clean_withdrawn(&f.db, &mut String::new()).await.unwrap();
    f.active(0).await;
    f.db.drop().await.unwrap();
}

async fn overlapping_keys() -> (Fixture, String) {
    let f = Fixture::new().await;
    let (id, secret) = issued(f.renew(1).await);
    validate_api_key(&f.db, &secret).await.unwrap();
    f.active(2).await;
    (f, id)
}

async fn assert_overlap_ended(f: &Fixture, id: &str) {
    f.active(0).await;
    for key in [f.old.id.as_str(), id] {
        let row = f.row(key).await;
        assert!(!row.is_active);
        assert!(ownership(&row).unwrap().ended_at.is_some());
    }
}

#[tokio::test]
async fn client_end_stops_confirmed_key_and_predecessor_in_grace() {
    let (f, id) = overlapping_keys().await;
    assert!(matches!(
        f.call(Operation::End(id.clone())).await,
        Reply::Ended(_)
    ));
    assert_overlap_ended(&f, &id).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn personal_delete_stops_confirmed_key_and_predecessor_in_grace() {
    let (f, id) = overlapping_keys().await;
    delete_api_key(&f.db, &f.user, &id).await.unwrap();
    assert_overlap_ended(&f, &id).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn personal_rotation_ends_overlap_and_keeps_only_the_personal_key() {
    let (f, id) = overlapping_keys().await;
    let personal = rotate_api_key(&f.db, &Arc::new(test_encryption_keys()), &f.user, &id)
        .await
        .unwrap();
    assert_overlap_ended(&f, &id).await;
    let row = f.row(&personal.id).await;
    assert!(row.is_active && row.client_ownership.is_none());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn consent_withdrawal_stops_both_keys_in_grace() {
    let (f, id) = overlapping_keys().await;
    consent_service::revoke_consent(&f.db, &f.user, &f.client.id)
        .await
        .unwrap();
    assert!(matches!(f.renew(2).await, Reply::KeyEnded));
    assert!(matches!(
        f.call(Operation::Confirm(id.clone())).await,
        Reply::KeyEnded
    ));
    clean_withdrawn(&f.db, &mut String::new()).await.unwrap();
    assert_overlap_ended(&f, &id).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn ending_unconfirmed_successor_preserves_predecessor_and_its_expiry() {
    let f = Fixture::new().await;
    let expiry = f.row(&f.old.id).await.expires_at;
    let (id, _) = issued(f.renew(1).await);
    assert!(matches!(f.call(Operation::End(id)).await, Reply::Ended(_)));
    let old = f.row(&f.old.id).await;
    assert!(old.is_active);
    assert_eq!(old.expires_at, expiry);
    issued(f.renew(2).await);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn renewing_an_unused_successor_confirms_it_and_starts_one_overlap() {
    let f = Fixture::new().await;
    let (second, _) = issued(f.renew(1).await);
    let renew_second = |attempt| Operation::Renew {
        id: second.clone(),
        attempt,
        hash: hash_token("next"),
    };
    let original = f.row(&f.old.id).await.expires_at;
    let people = f.db.collection::<User>(USERS);
    people
        .update_one(doc! {"_id":&f.user}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert!(matches!(f.call(renew_second(1)).await, Reply::Inactive));
    assert!(
        ownership(&f.row(&second).await)
            .unwrap()
            .confirmed_at
            .is_none()
    );
    assert_eq!(f.row(&f.old.id).await.expires_at, original);
    people
        .update_one(doc! {"_id":&f.user}, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();

    let (third, _) = issued(f.call(renew_second(1)).await);
    let at = ownership(&f.row(&second).await)
        .unwrap()
        .confirmed_at
        .unwrap();
    let deadline = Some(at + Duration::minutes(10));
    assert_eq!(
        ownership(&f.row(&f.old.id).await).unwrap().retire_at,
        deadline
    );
    assert!(ownership(&f.row(&third).await).unwrap().retire_at.is_none());
    assert_eq!(f.row(&f.old.id).await.expires_at, deadline);
    assert!(
        ownership(&f.row(&third).await)
            .unwrap()
            .confirmed_at
            .is_none()
    );
    assert!(
        matches!(f.renew(2).await, Reply::AlreadyConfirmed { id, attempt:1, .. } if id == second)
    );

    issued(f.call(renew_second(2)).await);
    assert!(!f.row(&third).await.is_active);
    assert_eq!(f.row(&f.old.id).await.expires_at, deadline);
    assert_eq!(
        ownership(&f.row(&second).await).unwrap().confirmed_at,
        Some(at)
    );
    assert!(matches!(
        f.call(Operation::End(second)).await,
        Reply::Ended(_)
    ));
    f.active(0).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn retirement_skips_sleeping_keys_and_only_sweeps_confirmed_predecessors() {
    let f = Fixture::new().await;
    f.expire(30).await;
    let sleeping = f.row(&f.old.id).await;
    let (id, secret) = issued(f.renew(1).await);
    expire_overlaps(&f.db).await.unwrap();
    let old = f.row(&f.old.id).await;
    assert!(old.is_active);
    assert!(ownership(&old).unwrap().retire_at.is_none());
    assert_eq!(old.expires_at, sleeping.expires_at);
    assert!(ownership(&old).unwrap().ended_at.is_none());

    validate_api_key(&f.db, &secret).await.unwrap();
    assert_eq!(
        ownership(&f.row(&f.old.id).await).unwrap().retire_at,
        sleeping.expires_at
    );
    expire_overlaps(&f.db).await.unwrap();
    let old = f.row(&f.old.id).await;
    assert!(!old.is_active);
    assert!(ownership(&old).unwrap().ended_at.is_some());
    assert!(f.row(&id).await.is_active);
    assert_eq!(
        f.db.collection::<ApiKey>(API_KEYS)
            .count_documents(doc! {"client_ownership.retire_at":{"$exists":true}})
            .await
            .unwrap(),
        0
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn confirm_after_first_use_and_end_audit_each_change_once() {
    let (f, id) = overlapping_keys().await;
    assert_eq!(f.events(&id, "client_key_first_used").await, 1);
    assert_eq!(f.events(&id, "client_key_confirmed").await, 0);
    for _ in 0..2 {
        assert!(matches!(
            f.call(Operation::Confirm(id.clone())).await,
            Reply::Confirmed
        ));
        assert_eq!(f.events(&id, "client_key_confirmed").await, 1);
    }
    assert!(!f.row(&f.old.id).await.is_active);
    let Reply::Ended(at) = f.call(Operation::End(id.clone())).await else {
        panic!("expected end")
    };
    assert!(matches!(f.call(Operation::End(id.clone())).await, Reply::Ended(t) if t == at));
    assert_eq!(f.events(&id, "client_key_ended").await, 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn end_completes_bulk_deactivation_and_returns_one_stable_timestamp() {
    let f = Fixture::new().await;
    let bindings = add_rule_and_binding(&f).await;
    let (child_id, _) = issue_child(&f).await;
    let (pending, _) = issued(f.renew(1).await);
    key_mutations::update_many(
        &f.db,
        doc! {"_id":{"$in":[&f.old.id]}},
        doc! {"$set":{"is_active":false}},
        None,
    )
    .await
    .unwrap();
    let off = f.row(&f.old.id).await;
    assert!(!off.is_active);
    assert!(ownership(&off).unwrap().ended_at.is_none());

    let op = || Operation::End(f.old.id.clone());
    let Reply::Ended(at) = f.call(op()).await else {
        panic!("expected end after a bulk revocation")
    };
    let ended = f.row(&f.old.id).await;
    assert_eq!(ownership(&ended).unwrap().ended_at, Some(at));
    assert!(matches!(f.call(op()).await, Reply::Ended(t) if t == at));
    assert_eq!(f.row(&f.old.id).await.state_version, ended.state_version);
    assert_eq!(f.events(&f.old.id, "client_key_ended").await, 1);
    assert_eq!(
        ownership(&f.row(&pending).await).unwrap().ended_at,
        Some(at)
    );
    f.active(0).await;
    assert!(f.policy().await.get_bool("disabled").unwrap());
    assert_eq!(bindings.count_documents(doc! {}).await.unwrap(), 0);
    let child =
        f.db.collection::<ApiKeyCredential>(API_KEY_CREDENTIALS)
            .find_one(doc! {"_id":child_id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        child.revoked_reason,
        Some(CredentialRevokedReason::ParentRevoked)
    );
    f.db.drop().await.unwrap();
}

#[test]
fn attempt_table() {
    use Attempt::*;
    for (confirmed, ended, expected) in [
        (None, false, [Superseded, Used, Replace]),
        (None, true, [Superseded, Ended, Ended]),
        (Some(2), false, [Superseded, Confirmed, Confirmed]),
        (Some(2), true, [Superseded, Ended, Ended]),
    ] {
        for (asked, answer) in (1..=3).zip(expected) {
            assert_eq!(decide_attempt(asked, 2, confirmed, ended), answer);
        }
    }
}

#[tokio::test]
async fn expired_app_key_can_be_revoked_but_not_rotated() {
    let f = Fixture::new().await;
    f.expire(1).await;
    let keys = Arc::new(test_encryption_keys());
    assert!(matches!(
        rotate_api_key(&f.db, &keys, &f.user, &f.old.id).await,
        Err(AppError::Conflict(_))
    ));
    f.active(1).await;
    delete_api_key(&f.db, &f.user, &f.old.id).await.unwrap();
    f.active(0).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn regrant_cannot_revive_parent_child_or_pending_attempt_before_cleanup() {
    let f = Fixture::new().await;
    let (child, raw) = issue_child(&f).await;
    f.db.collection::<ApiKeyCredential>(API_KEY_CREDENTIALS)
        .update_one(doc! {"_id":&child}, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();
    observe_api_key(&f.db, &raw).await.unwrap();
    let (id, secret) = issued(f.renew(1).await);
    let ahead = bson::DateTime::from_chrono(now() + Duration::days(1));
    key_mutations::update_one(
        &f.db,
        doc! {"_id":&id},
        doc! {"$set":{"created_at":ahead}},
        None,
    )
    .await
    .unwrap();
    consent_service::revoke_consent(&f.db, &f.user, &f.client.id)
        .await
        .unwrap();
    consent_service::grant_consent_with_services(
        &f.db,
        &f.user,
        &f.client.id,
        "openid proxy",
        Some(vec![f.service.clone()]),
    )
    .await
    .unwrap();
    let fence =
        f.db.collection::<bson::Document>(consent_service::REVOCATION_FENCES)
            .find_one(doc! {"_id":format!("{}:{}",f.user,f.client.id)})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        fence.get_datetime("client_keys_revoked_at").unwrap(),
        &ahead
    );
    assert!(fence.get_datetime("revoked_at").unwrap() < &ahead);
    f.active(2).await;
    let parent = f.row(&f.old.id).await;
    assert!(
        crate::mw::auth::api_key_auth_user(&f.db, &parent, None, None, None)
            .await
            .is_err()
    );
    for key in [&f.old.full_key, &*raw, &secret] {
        assert!(observe_api_key(&f.db, key).await.is_err());
        assert!(
            validate_api_key_for_channel(&f.db, key, true)
                .await
                .is_err()
        );
        assert!(validate_api_key(&f.db, key).await.is_err());
    }
    assert!(list_api_keys(&f.db, &f.user).await.unwrap().is_empty());
    assert!(get_api_key(&f.db, &f.user, &id).await.is_err());
    assert!(matches!(
        f.call(Operation::Confirm(id.clone())).await,
        Reply::KeyEnded
    ));
    assert!(matches!(f.renew(2).await, Reply::KeyEnded));
    let keys = Arc::new(test_encryption_keys());
    assert!(rotate_api_key(&f.db, &keys, &f.user, &id).await.is_err());
    assert!(ownership(&f.row(&id).await).unwrap().confirmed_at.is_none());
    clean_withdrawn(&f.db, &mut String::new()).await.unwrap();
    assert_overlap_ended(&f, &id).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cleanup_restarts_and_revisits_a_failed_transaction_after_a_full_live_page() {
    let f = Fixture::new().await;
    let (next, _) = issued(f.renew(1).await);
    let mut ids = [f.old.id.clone(), next];
    ids.sort();
    consent_service::revoke_consent(&f.db, &f.user, &f.client.id)
        .await
        .unwrap();
    consent_service::grant_consent_with_services(
        &f.db,
        &f.user,
        &f.client.id,
        "openid proxy",
        Some(vec![f.service.clone()]),
    )
    .await
    .unwrap();
    let mut key = f.row(&f.old.id).await;
    key.created_at = now() + Duration::minutes(1);
    let mut batch = Vec::new();
    for i in 0..64 {
        key.id = format!("!{i:02}");
        key.key_hash = hash_token(&key.id);
        key.client_ownership.as_mut().unwrap().slot = Uuid::new_v4().to_string();
        batch.push(key.clone());
    }
    f.db.collection::<ApiKey>(API_KEYS)
        .insert_many(batch)
        .await
        .unwrap();
    let mut after = String::new();
    clean_withdrawn(&f.db, &mut after).await.unwrap();
    assert_eq!(after, "!63");
    f.active(66).await;

    let mut restarted = String::new();
    clean_withdrawn(&f.db, &mut restarted).await.unwrap();
    assert_eq!(restarted, after);
    f.db.run_command(doc! {"collMod":API_KEYS,"validator":{"$or":[
        {"_id":{"$ne":&ids[0]}},{"client_ownership.ended_at":null}
    ]}})
    .await
    .unwrap();
    assert!(clean_withdrawn(&f.db, &mut restarted).await.is_err());
    assert_eq!(restarted, ids[0]);
    f.active(66).await;
    clean_withdrawn(&f.db, &mut restarted).await.unwrap();
    assert!(restarted.is_empty());
    assert!(!f.row(&ids[1]).await.is_active);
    let pending = f.row(&ids[0]).await;
    assert!(pending.is_active);
    assert!(!allowed(&f.db, &pending, None).await.unwrap());

    f.db.run_command(doc! {"collMod":API_KEYS,"validator":{}})
        .await
        .unwrap();
    clean_withdrawn(&f.db, &mut restarted).await.unwrap();
    clean_withdrawn(&f.db, &mut restarted).await.unwrap();
    assert!(!f.row(&ids[0]).await.is_active);
    assert!(restarted.is_empty());
    f.active(64).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn app_cutoff_includes_equal_timestamp_across_reactivation_and_cleanup_pages() {
    let f = Fixture::new().await;
    let mut key = f.row(&f.old.id).await;
    key.created_at = now() + Duration::minutes(1);
    let mut batch = Vec::new();
    for _ in 0..64 {
        key.id = Uuid::new_v4().to_string();
        key.key_hash = hash_token(&Uuid::new_v4().to_string());
        key.client_ownership.as_mut().unwrap().slot = Uuid::new_v4().to_string();
        batch.push(key.clone());
    }
    f.db.collection::<ApiKey>(API_KEYS)
        .insert_many(batch)
        .await
        .unwrap();
    let clients = f.db.collection::<bson::Document>(CLIENTS);
    let mut tx = transaction_service::begin_journaled(&f.db).await.unwrap();
    clients
        .update_one(doc! {"_id":&f.client.id}, doc! {"$set":{"is_active":false}})
        .session(&mut tx)
        .await
        .unwrap();
    crate::services::identity_event_service::revoke_consents(&f.db, &mut tx, &f.client.id)
        .await
        .unwrap();
    transaction_service::commit(&mut tx).await.unwrap();
    clients
        .update_one(doc! {"_id":&f.client.id}, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();
    f.active(65).await;
    assert!(!allowed(&f.db, &key, None).await.unwrap());
    assert!(matches!(f.renew(1).await, Reply::KeyEnded));
    let mut after = String::new();
    clean_withdrawn(&f.db, &mut after).await.unwrap();
    f.active(1).await;
    assert!(list_api_keys(&f.db, &f.user).await.unwrap().is_empty());
    clean_withdrawn(&f.db, &mut after).await.unwrap();
    f.active(0).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_full_rule_can_be_edited_during_overlap_but_not_expanded_to_an_unrelated_key() {
    use crate::models::service_approval_config::ApprovalRule;
    let f = Fixture::new().await;
    let mut ids = vec![f.old.id.clone()];
    for _ in 0..20 {
        ids.push(
            create_api_key(
                &f.db, &f.user, "other", "proxy", None, None, None, None, None, None, None, None,
                None, None, None,
            )
            .await
            .unwrap()
            .id,
        );
    }
    let unrelated = ids.pop().unwrap();
    let rule: ApprovalRule =
        serde_json::from_value(json!({"effect":"deny","resource_pattern":"*","api_key_ids":ids}))
            .unwrap();
    async fn save(f: &Fixture, rule: ApprovalRule) -> AppResult<()> {
        approval_service::set_service_approval_config(
            &f.db,
            &f.user,
            &f.service,
            "test",
            Some(true),
            None,
            Some(&[rule]),
            None,
        )
        .await?;
        Ok(())
    }
    save(&f, rule.clone()).await.unwrap();
    let (next, _) = issued(f.renew(1).await);
    let mut changed = rule;
    changed.api_key_ids.push(next);
    changed.methods = vec!["POST".into()];
    save(&f, changed.clone()).await.unwrap();
    changed.api_key_ids.push(unrelated);
    assert!(matches!(
        save(&f, changed).await,
        Err(AppError::ValidationError(_))
    ));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn withdrawal_ends_only_the_exact_person_and_app_including_keys_in_use() {
    let f = Fixture::new().await;
    let other = Uuid::new_v4().to_string();
    f.db.collection::<User>(USERS)
        .insert_one(test_user(&other, UserType::Person))
        .await
        .unwrap();
    let (another, _) = test_client(&f.db, &f.user, vec![]).await;
    consent_service::grant_consent_with_services(
        &f.db,
        &other,
        &f.client.id,
        "openid proxy",
        Some(vec![]),
    )
    .await
    .unwrap();
    let make = async |owner: String| {
        create_api_key(
            &f.db,
            &owner,
            "Worker",
            "proxy read",
            Some(now() + LIFETIME),
            None,
            Some(&[]),
            Some(&[]),
            Some(false),
            Some(false),
            Some(false),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap()
    };
    let second = make(f.user.clone()).await;
    let ordinary = make(f.user.clone()).await;
    let other_app = make(f.user.clone()).await;
    let other_person = make(other).await;
    attach_client(&f.db, &second.id, &f.client).await;
    attach_client(&f.db, &other_app.id, &another).await;
    attach_client(&f.db, &other_person.id, &f.client).await;
    validate_api_key(&f.db, &second.full_key).await.unwrap();
    consent_service::revoke_consent(&f.db, &f.user, &f.client.id)
        .await
        .unwrap();
    for key in [&f.old, &second] {
        assert!(validate_api_key(&f.db, &key.full_key).await.is_err());
    }
    for key in [&ordinary, &other_app, &other_person] {
        validate_api_key(&f.db, &key.full_key).await.unwrap();
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn rollback_inventory_includes_the_renewal_window_and_in_flight_issuance() {
    let f = Fixture::new().await;
    async fn count(f: &Fixture) -> u64 {
        let mut tx = transaction_service::begin_journaled(&f.db).await.unwrap();
        let count = active_count(&f.db, &mut tx, &f.client.id).await.unwrap();
        tx.abort_transaction().await.unwrap();
        count
    }
    f.expire(89).await;
    assert_eq!(count(&f).await, 1);
    f.expire(91).await;
    assert_eq!(count(&f).await, 0);
    let n = issuance::run(&f.db, &f.client.id, &f, |_, f| {
        Box::pin(async move { Ok(count(f).await) })
    })
    .await
    .unwrap();
    assert_eq!(n, 1);
    assert_eq!(count(&f).await, 0);
    f.db.drop().await.unwrap();
}
