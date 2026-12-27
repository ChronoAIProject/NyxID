use super::*;
use crate::{
    AppState,
    handlers::admin_ownership as api,
    models::{
        org_membership::OrgRole,
        ownership_transfer::{COLLECTION_NAME as RECEIPTS, PENDING_COLLECTION_NAME as PENDING},
        user::COLLECTION_NAME as USERS,
    },
    services::{
        ownership_transfer_service::ResourceKind, personal_erasure_service, provider_service,
    },
    test_utils,
};
use axum::{
    Json,
    extract::{Path, Query, State},
};

mod handover_tests;

fn id() -> String {
    Uuid::new_v4().to_string()
}

struct Fixture {
    state: AppState,
    owner: String,
    recipient: String,
    destination: String,
    session: Uuid,
    svc: UserService,
}

impl Fixture {
    async fn new(org: bool) -> Self {
        let db = test_utils::connect_transaction_test_database("connection_transfer").await;
        let state = test_utils::test_app_state(db.clone());
        test_utils::init_test_audit_chain_hmac_key();
        let owner = id();
        let recipient = id();
        let destination = if org { id() } else { recipient.clone() };
        let session = Uuid::new_v4();
        let users = db.collection::<User>(USERS);
        users
            .insert_many([
                test_utils::test_user(&owner, UserType::Person),
                test_utils::test_user(&recipient, UserType::Person),
            ])
            .await
            .unwrap();
        if org {
            users
                .insert_one(test_utils::test_user(&destination, UserType::Org))
                .await
                .unwrap();
            db.collection(MEMBERS)
                .insert_many([
                    test_utils::test_membership(&destination, &owner, OrgRole::Member, None),
                    test_utils::test_membership(&destination, &recipient, OrgRole::Admin, None),
                ])
                .await
                .unwrap();
        }
        db.collection::<Document>(SESSIONS).insert_one(doc!{"_id":session.to_string(),"user_id":&owner,"revoked":false,
            "expires_at":bson::DateTime::from_millis(bson::DateTime::now().timestamp_millis()+3600000)}).await.unwrap();
        provider_service::seed_default_providers(&db, &state.encryption_keys)
            .await
            .unwrap();
        provider_service::seed_default_services(&db, &state.encryption_keys)
            .await
            .unwrap();
        let value = zeroize::Zeroizing::new(format!("{}:{}", rand::random::<u32>(), id()));
        let svc = Box::pin(unified_key_service::create_key(
            &db,
            &state.encryption_keys,
            &owner,
            &owner,
            Some("api-telegram-bot"),
            None,
            &value,
            "Exact label",
            Some("exact-slug"),
            None,
            None,
            None,
            None,
            None,
            unified_key_service::OpenApiSpecUrlInput::Inherit,
            None,
            false,
            unified_key_service::OauthClientCredentialsInput::None,
            false,
        ))
        .await
        .unwrap()
        .service;
        let f = Self {
            state,
            owner,
            recipient,
            destination,
            session,
            svc,
        };
        security_readiness_service::ready_test_replica(&db).await;
        f.enable(true).await;
        f
    }

    async fn enable(&self, on: bool) {
        feature_flag_service::set_platform_override(
            &self.state.db,
            FLAG,
            &feature_flag_service::FlagTarget::Global,
            on,
            &self.owner,
        )
        .await
        .unwrap();
    }

    fn sender(&self) -> crate::mw::auth::AuthUser {
        let mut auth = test_utils::test_auth_user(&self.owner);
        auth.session_id = Some(self.session);
        auth.ip_address = Some("192.0.2.1".into());
        auth.user_agent = Some("Transfer test".into());
        auth
    }
    async fn preview(&self) -> AppResult<api::PreviewResponse> {
        Ok(Box::pin(api::preview(
            State(self.state.clone()),
            self.sender(),
            Path((ResourceKind::Connection, self.svc.id.clone())),
            Json(api::PreviewRequest {
                new_owner_user_id: self.destination.clone(),
                include_memory: None,
            }),
        ))
        .await?
        .0)
    }
    async fn propose(&self, request: &str, version: &str) -> AppResult<api::TransferResponse> {
        Ok(Box::pin(api::transfer(
            State(self.state.clone()),
            self.sender(),
            Path((ResourceKind::Connection, self.svc.id.clone())),
            Json(api::TransferRequest {
                new_owner_user_id: self.destination.clone(),
                include_memory: None,
                request_id: request.into(),
                expected_version: version.into(),
            }),
        ))
        .await?
        .1
        .0)
    }
    async fn invite(&self) -> (String, String, String) {
        let preview = self.preview().await.unwrap();
        assert!(preview.blockers.is_empty(), "{:?}", preview.blockers);
        let request = id();
        assert!(
            self.propose(&request, &preview.version)
                .await
                .unwrap()
                .pending
        );
        let row = self
            .state
            .db
            .collection::<Document>(PENDING)
            .find_one(doc! {"_id":&request})
            .await
            .unwrap()
            .unwrap();
        (
            request,
            preview.version,
            row.get_str("invitation_id").unwrap().into(),
        )
    }
    async fn accept(&self, invitation: &str) -> AppResult<String> {
        let mut auth = test_utils::test_auth_user(&self.recipient);
        auth.ip_address = Some("192.0.2.2".into());
        auth.user_agent = Some("Recipient test".into());
        auth.session_id = Some(Uuid::new_v4());
        use crate::models::service_change_event::HistoryActorKind;
        use crate::services::service_history::context;
        let mut attribution = context::system("authenticated_service_management");
        attribution.actor.kind = HistoryActorKind::Person;
        attribution.actor.id = self.recipient.clone();
        attribution.actor.name = "Private recipient".into();
        attribution.actor.person_id = Some(self.recipient.clone());
        let Json(receipt) = context::scope(
            attribution,
            Box::pin(api::accept(
                State(self.state.clone()),
                auth,
                Path(invitation.into()),
                None,
            )),
        )
        .await?;
        Ok(receipt.transfer_id)
    }
    async fn key(&self, owner: &str) -> UserApiKey {
        self.state
            .db
            .collection(KEYS)
            .find_one(doc! {"user_id":owner})
            .await
            .unwrap()
            .unwrap()
    }
}

#[tokio::test]
async fn classifier_checks_live_catalog_auth_and_app_specific_evidence() {
    let mut f = Fixture::new(false).await;
    for (catalog, expected) in [
        ("api-telegram-bot", Some("bot_token")),
        ("api-discord-bot", Some("bot_token")),
        ("api-lark-bot", Some("app_id_secret")),
        ("api-feishu-bot", Some("app_id_secret")),
        ("llm-openai", Some("app_api_key")),
        ("llm-openai", None),
    ] {
        let identity = if expected == Some("bot_token") {
            rand::random::<u64>().max(1).to_string()
        } else {
            id()
        };
        let value = zeroize::Zeroizing::new(match expected {
            Some("bot_token") if catalog == "api-telegram-bot" => format!("{}:{}", identity, id()),
            Some("bot_token") => format!("{}.{}.{}", STANDARD_NO_PAD.encode(&identity), id(), id()),
            Some("app_id_secret") => {
                format!(r#"{{"app_id":"{}","app_secret":"{}"}}"#, identity, id())
            }
            Some(_) => format!("sk-svcacct-{}", id()),
            None => id(),
        });
        f.svc = Box::pin(unified_key_service::create_key(
            &f.state.db,
            &f.state.encryption_keys,
            &f.owner,
            &f.owner,
            Some(catalog),
            None,
            &value,
            "Test application",
            Some(&format!("example-{}", id())),
            None,
            None,
            None,
            None,
            None,
            unified_key_service::OpenApiSpecUrlInput::Inherit,
            None,
            false,
            unified_key_service::OauthClientCredentialsInput::None,
            false,
        ))
        .await
        .unwrap()
        .service;
        let p = f.preview().await.unwrap();
        assert_eq!(
            p.connection.unwrap().credential_class.as_deref(),
            expected,
            "{catalog}"
        );
        assert_eq!(p.blockers.is_empty(), expected.is_some());
        if matches!(expected, Some("bot_token" | "app_id_secret")) {
            let (_, _, invitation) = f.invite().await;
            let platform = catalog.trim_start_matches("api-").trim_end_matches("-bot");
            let mut row = doc! {"_id":id(),"platform":platform,"user_id":id(),"is_active":true};
            row.insert(
                if expected == Some("bot_token") {
                    "platform_bot_id"
                } else {
                    "app_id"
                },
                &identity,
            );
            let bots = f.state.db.collection::<Document>(BOTS);
            bots.insert_one(row).await.unwrap();
            let private = f.preview().await.unwrap();
            assert!(private.blockers.is_empty());
            assert_eq!(private.version, p.version);
            assert!(f.propose(&id(), &private.version).await.unwrap().pending);
            assert!(
                matches!(f.accept(&invitation).await, Err(AppError::Conflict(reason)) if reason == "Connection changed. Review the transfer again")
            );
            bots.update_many(
                doc! {"platform":platform},
                doc! {"$set":{"user_id":&f.owner}},
            )
            .await
            .unwrap();
            let blocked = f.preview().await.unwrap();
            assert_eq!(blocked.blockers, [CHANNEL]);
            assert!(!serde_json::to_string(&blocked).unwrap().contains(&identity));
            assert!(matches!(
                f.accept(&invitation).await,
                Err(AppError::Conflict(_))
            ));
            bots.update_many(doc! {}, doc! {"$set":{"is_active":false}})
                .await
                .unwrap();
            assert!(f.preview().await.unwrap().blockers.is_empty());
        }
    }
}

#[test]
fn discord_requires_canonical_numeric_identity() {
    for invalid in [
        "not.base64".to_owned(),
        STANDARD_NO_PAD.encode("0"),
        STANDARD_NO_PAD.encode("001"),
        STANDARD_NO_PAD.encode("text"),
    ] {
        assert!(discord_identity(&invalid).is_none());
    }
}

#[tokio::test]
async fn personal_acceptance_rewraps_retires_and_replays_once() {
    let f = Fixture::new(false).await;
    let db = &f.state.db;
    let keys = &f.state.encryption_keys;
    let old = f.key(&f.owner).await;
    db.collection::<Document>(KEYS).update_one(doc!{"_id":&old.id},doc!{"$set":{"credential_epoch":17_i64,"label":"Key label","last_used_at":bson::DateTime::now()}}).await.unwrap();
    let (request, version, invitation) = f.invite().await;
    assert!(
        db.collection::<Document>(SERVICES)
            .find_one(doc! {"_id":&f.svc.id,"is_active":true})
            .await
            .unwrap()
            .is_some()
    );
    f.accept(&invitation).await.unwrap();
    assert!(!f.propose(&request, &version).await.unwrap().pending);
    assert_eq!(
        db.collection::<Document>(RECEIPTS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    let moved = db
        .collection::<UserService>(SERVICES)
        .find_one(doc! {"user_id":&f.destination,"is_active":true})
        .await
        .unwrap()
        .unwrap();
    assert_ne!(moved.id, f.svc.id);
    assert_eq!(moved.slug, f.svc.slug);
    assert_eq!(
        moved
            .created_by
            .as_ref()
            .unwrap()
            .actor
            .person_id
            .as_deref(),
        Some(f.recipient.as_str())
    );
    assert!(
        user_service_service::find_by_slug(db, &f.owner, &f.svc.slug)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        user_service_service::resolve_service_id(db, &f.owner, &f.svc.id)
            .await
            .is_err()
    );
    assert_ne!(moved.endpoint_id, f.svc.endpoint_id);
    let ep = db
        .collection::<UserEndpoint>(ENDPOINTS)
        .find_one(doc! {"_id":&moved.endpoint_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ep.label, "Exact label");
    let new = f.key(&f.destination).await;
    assert_ne!(new.id, old.id);
    assert_eq!(new.credential_epoch, 1);
    assert!(new.last_used_at.is_none());
    assert_eq!(new.label, "Key label");
    let cipher = new.credential_encrypted.as_deref().unwrap();
    let clear = CredentialRecord::key(&new)
        .decrypt(keys, FIELD, cipher)
        .await
        .unwrap();
    let source = CredentialRecord::key(&old)
        .decrypt(keys, FIELD, old.credential_encrypted.as_deref().unwrap())
        .await
        .unwrap();
    assert!(*source == *clear);
    let mut wrong = new.clone();
    wrong.user_id = f.owner.clone();
    assert!(
        CredentialRecord::key(&wrong)
            .decrypt(keys, FIELD, cipher)
            .await
            .is_err()
    );
    assert!(
        db.collection::<Document>(SERVICES)
            .find_one(doc! {"_id":&f.svc.id,"is_active":false,"deleted_at":{"$ne":null}})
            .await
            .unwrap()
            .is_some()
    );
    for name in [ENDPOINTS, KEYS] {
        assert_eq!(
            db.collection::<Document>(name)
                .count_documents(doc! {"user_id":&f.owner})
                .await
                .unwrap(),
            0
        );
    }
    for owner in [&f.owner, &f.destination] {
        let log = db
            .collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
            .find_one(doc! {"user_id":owner,"event_type":"admin_ownership_transferred"})
            .await
            .unwrap()
            .unwrap();
        assert!(log.contains_key("entry_hash"));
        assert!(!log.contains_key("api_key_name") || log.is_null("api_key_name"));
    }
}

#[tokio::test]
async fn org_membership_and_concurrent_acceptance() {
    let f = Fixture::new(true).await;
    let (request, _, invitation) = f.invite().await;
    let members = f.state.db.collection::<Document>(MEMBERS);
    members
        .update_one(
            membership(&f.owner, &f.destination),
            doc! {"$set":{"revoked_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    assert!(f.accept(&invitation).await.is_err());
    members
        .update_one(
            doc! {"member_user_id":&f.owner},
            doc! {"$set":{"revoked_at":null}},
        )
        .await
        .unwrap();
    let (a, b) = tokio::join!(f.accept(&invitation), f.accept(&invitation));
    assert!(a.is_ok() || b.is_ok());
    for result in [a, b].into_iter().flatten() {
        assert_eq!(result, request);
    }
    assert_eq!(f.accept(&invitation).await.unwrap(), request);
    let other = id();
    f.state
        .db
        .collection(USERS)
        .insert_one(test_utils::test_user(&other, UserType::Person))
        .await
        .unwrap();
    f.state
        .db
        .collection(MEMBERS)
        .insert_one(test_utils::test_membership(
            &f.destination,
            &other,
            OrgRole::Admin,
            None,
        ))
        .await
        .unwrap();
    let mut auth = test_utils::test_auth_user(&other);
    auth.session_id = Some(Uuid::new_v4());
    assert!(
        Box::pin(api::accept(
            State(f.state.clone()),
            auth,
            Path(invitation.clone()),
            None,
        ))
        .await
        .is_err()
    );
    let audit = f
        .state
        .db
        .collection::<Document>(crate::models::audit_log::COLLECTION_NAME);
    assert_eq!(
        audit
            .count_documents(doc! {"event_data.transfer_id":&request})
            .await
            .unwrap(),
        2
    );
    let sent=audit.find_one(doc!{"user_id":&f.owner,"event_data.transfer_id":&request,"event_data.role":"proposer"}).await.unwrap().unwrap();
    assert!(sent.get_str("ip_address") == Ok("192.0.2.1"));
    assert!(sent.get_str("user_agent") == Ok("Transfer test"));
    let data = sent.get_document("event_data").unwrap();
    assert!(
        data.get_str("session_fingerprint")
            .is_ok_and(|s| s.len() == 64)
    );
    assert!(!sent.to_string().contains(&f.session.to_string()));
    assert!(
        audit
            .find_one(
                doc! {"user_id":&f.recipient,"event_data.transfer_id":&request,
                "event_data.new_owner_user_id":&f.destination,"event_data.role":"recipient",
                "ip_address":"192.0.2.2","user_agent":"Recipient test"}
            )
            .await
            .unwrap()
            .is_some()
    );
    for name in [SERVICES, ENDPOINTS, KEYS] {
        assert_eq!(
            f.state
                .db
                .collection::<Document>(name)
                .count_documents(doc! {"user_id":&f.destination})
                .await
                .unwrap(),
            1
        );
    }
    assert_eq!(
        f.state
            .db
            .collection::<Document>(RECEIPTS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn incoming_sender_contact_is_recipient_only() {
    let f = Fixture::new(false).await;
    f.state
        .db
        .collection::<Document>(USERS)
        .update_one(
            doc! {"_id":&f.owner},
            doc! {"$set":{"display_name":"Test Sender","email":"sender@example.test"}},
        )
        .await
        .unwrap();
    f.invite().await;
    let mut recipient = test_utils::test_auth_user(&f.recipient);
    recipient.session_id = Some(Uuid::new_v4());
    let Json(rows) = api::incoming(State(f.state.clone()), recipient)
        .await
        .unwrap();
    let rows = serde_json::to_value(rows).unwrap();
    assert_eq!(rows[0]["sender_display_name"], "Test Sender");
    assert_eq!(rows[0]["sender_email"], "sender@example.test");
    let Json(rows) = api::incoming(State(f.state.clone()), f.sender())
        .await
        .unwrap();
    assert!(rows.is_empty());
    let preview = serde_json::to_value(f.preview().await.unwrap()).unwrap();
    assert!(preview.get("sender_email").is_none());
}

#[tokio::test]
async fn legacy_tombstone_without_endpoint_does_not_reserve_slug() {
    let f = Fixture::new(false).await;
    let services = f.state.db.collection::<Document>(SERVICES);
    services
        .create_index(
            mongodb::IndexModel::builder()
                .keys(doc! {"user_id":1,"slug":1})
                .options(
                    mongodb::options::IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {"is_active":true})
                        .build(),
                )
                .build(),
        )
        .await
        .unwrap();
    let mut tombstone = f.svc.clone();
    tombstone.id = id();
    tombstone.user_id = f.destination.clone();
    tombstone.endpoint_id = id();
    tombstone.api_key_id = None;
    tombstone.is_active = false;
    let mut legacy = bson::to_document(&tombstone).unwrap();
    legacy.remove("deleted_at");
    services.insert_one(legacy).await.unwrap();
    let (_, _, invitation) = f.invite().await;
    f.accept(&invitation).await.unwrap();
    assert_eq!(
        services
            .count_documents(doc! {"user_id":&f.destination,"slug":&f.svc.slug})
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        services
            .count_documents(doc! {"user_id":&f.destination,"slug":&f.svc.slug,"is_active":true})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn expiry_is_display_only_but_decision_and_revocation_change_review() {
    let f = Fixture::new(false).await;
    let db = &f.state.db;
    let future = bson::DateTime::from_millis(bson::DateTime::now().timestamp_millis() + 3600000);
    for (name, mut row) in [
        (
            CONSENTS,
            doc! {"actor_user_id":&f.owner,"connection_id":&f.svc.id,"decision":"always"},
        ),
        (
            KEY_READ_GRANTS,
            doc! {"targets":[{"owner_id":&f.owner,"user_service_id":&f.svc.id}]},
        ),
        (
            APPROVALS,
            doc! {"execution":{"v1":{"binding":{"owner_user_id":&f.owner,"connection_id":&f.svc.id}}},"revoked":false},
        ),
    ] {
        row.extend(doc! {"_id":id(),"expires_at":future});
        db.collection::<Document>(name)
            .insert_one(row)
            .await
            .unwrap();
    }
    let original = f.preview().await.unwrap();
    let expected = future.to_chrono().to_rfc3339();
    let manifest = original.connection.unwrap();
    for group in [
        manifest.agent_consents,
        manifest.key_read_grants,
        manifest.execution_permissions,
    ] {
        assert_eq!(group[0].expires_at.as_ref(), Some(&expected));
    }
    for (name, field, changed_value, restored) in [
        (
            CONSENTS,
            "decision",
            bson::Bson::from("once"),
            bson::Bson::from("always"),
        ),
        (
            APPROVALS,
            "revoked",
            bson::Bson::Boolean(true),
            bson::Bson::Boolean(false),
        ),
    ] {
        let rows = db.collection::<Document>(name);
        rows.update_one(doc! {}, doc! {"$set":{field:changed_value}})
            .await
            .unwrap();
        assert_ne!(original.version, f.preview().await.unwrap().version);
        rows.update_one(doc! {}, doc! {"$set":{field:restored}})
            .await
            .unwrap();
    }
    let (_, version, invitation) = f.invite().await;
    for name in [CONSENTS, KEY_READ_GRANTS, APPROVALS] {
        db.collection::<Document>(name)
            .update_one(
                doc! {},
                doc! {"$set":{"expires_at":bson::DateTime::from_millis(1)}},
            )
            .await
            .unwrap();
    }
    assert_eq!(version, f.preview().await.unwrap().version);
    f.accept(&invitation).await.unwrap();
}

#[tokio::test]
async fn authorization_probe_hides_disabled_and_unready_transfer_even_for_admin() {
    use crate::services::role_service;
    use axum::response::IntoResponse;
    let mut f = Fixture::new(false).await;
    f.state.config.admin_mfa_enforcement = crate::config::AdminMfaEnforcement::Enforce;
    let db = &f.state.db;
    f.enable(false).await;
    role_service::seed_system_roles(db).await.unwrap();
    let roles = role_service::get_platform_role_ids(db).await.unwrap();
    for scenario in ["disabled", "admin", "unready"] {
        let mut auth = f.sender();
        if scenario == "admin" {
            db.collection::<Document>(USERS)
                .update_one(
                    doc! {"_id":&f.owner},
                    doc! {"$set":{"mfa_enabled":true,"role_ids":[&roles.admin]}},
                )
                .await
                .unwrap();
            auth.mfa_enabled = Some(true);
            auth.mfa_assured = false;
        }
        if scenario == "unready" {
            f.enable(true).await;
            let replica = security_readiness_service::overlapping_test_replica(db).await;
            security_readiness_service::remove_test_replica_capability(db, &replica, FLAG).await;
            assert!(matches!(
                f.preview().await,
                Err(AppError::SecurityReadinessUnavailable)
            ));
        }
        let response = api::authorization(
            State(f.state.clone()),
            auth,
            Path((ResourceKind::Connection, f.svc.id.clone())),
        )
        .await
        .unwrap();
        assert!(!response.0.can_transfer && response.0.resource.is_none());
        assert_eq!(
            response.into_response().status(),
            axum::http::StatusCode::OK
        );
    }
}

#[tokio::test]
async fn archived_source_history_does_not_identify_recipient() {
    use crate::handlers::service_history::{self, HistoryQuery};
    let f = Fixture::new(false).await;
    let (_, _, invitation) = f.invite().await;
    f.accept(&invitation).await.unwrap();
    let (_, Json(history)) = service_history::get_history(
        State(f.state.clone()),
        f.sender(),
        Path(f.svc.id.clone()),
        axum::extract::Query(HistoryQuery {
            cursor: None,
            actions: None,
            limit: None,
        }),
    )
    .await
    .unwrap();
    assert!(history.deleted);
    assert!(history.groups.iter().flat_map(|g| &g.events).any(|event|event.actor.id=="connection_transfer" && event.actor.person_id.is_none()));
    let body = serde_json::to_string(&history).unwrap();
    assert!(!body.contains("Private recipient") && !body.contains(&f.recipient));
}

#[tokio::test]
async fn accepting_person_replays_after_sender_departure() {
    let f = Fixture::new(true).await;
    let (request, _, invitation) = f.invite().await;
    f.accept(&invitation).await.unwrap();
    f.enable(false).await;
    let db = &f.state.db;
    db.collection::<Document>(USERS)
        .update_one(doc! {"_id":&f.owner}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    let replica = security_readiness_service::overlapping_test_replica(db).await;
    security_readiness_service::remove_test_replica_capability(db, &replica, FLAG).await;
    assert_eq!(f.accept(&invitation).await.unwrap(), request);
    db.collection::<Document>(MEMBERS)
        .update_one(
            doc! {"member_user_id":&f.recipient},
            doc! {"$set":{"revoked_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    assert!(f.accept(&invitation).await.is_err());
}

#[tokio::test]
async fn connection_closure_requires_sessions_and_blocks_both_invitations_with_flag_off() {
    let f = Fixture::new(false).await;
    crate::services::role_service::seed_system_roles(&f.state.db)
        .await
        .unwrap();
    let (_, _, first) = f.invite().await;
    let (_, _, second) = f.invite().await;
    f.enable(false).await;
    let state = || State(f.state.clone());
    let mut recipient = test_utils::test_auth_user(&f.recipient);
    recipient.session_id = Some(Uuid::new_v4());
    let mut no_session = f.sender();
    no_session.session_id = None;
    let mut guest = recipient.clone();
    guest.session_id = None;
    assert!(matches!(
        api::decline(state(), guest, Path(first.clone())).await,
        Err(AppError::Forbidden(_))
    ));
    assert!(matches!(
        api::withdraw(state(), no_session, Path(second.clone())).await,
        Err(AppError::Forbidden(_))
    ));
    assert_eq!(
        api::outgoing(state(), f.sender(), Query(Default::default()))
            .await
            .unwrap()
            .0
            .items
            .len(),
        2
    );
    assert!(
        api::decline(state(), recipient, Path(first.clone()))
            .await
            .is_ok()
    );
    assert!(
        api::withdraw(state(), f.sender(), Path(second.clone()))
            .await
            .is_ok()
    );
    assert!(
        api::outgoing(state(), f.sender(), Query(Default::default()))
            .await
            .unwrap()
            .0
            .items
            .is_empty()
    );
    f.enable(true).await;
    for (invitation, outcome) in [(first, "declined"), (second, "withdrawn")] {
        let stored = f
            .state
            .db
            .collection::<Document>(crate::models::ownership_transfer::PENDING_COLLECTION_NAME)
            .find_one(doc! {"invitation_id":&invitation})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stored
                .get_document("closed")
                .unwrap()
                .get_str("outcome")
                .unwrap(),
            outcome
        );
        assert!(!stored.contains_key("accepted_at"));
        assert!(matches!(
            f.accept(&invitation).await,
            Err(AppError::Conflict(_))
        ));
    }
    let (_, _, fresh) = f.invite().await;
    f.accept(&fresh).await.unwrap();
}

#[tokio::test]
async fn source_authority_flag_and_session_are_required() {
    let f = Fixture::new(false).await;
    let (_, _, invitation) = f.invite().await;
    for (actor, key, human) in [
        (&f.recipient, None, true),
        (&f.owner, Some("agent"), true),
        (&f.owner, None, false),
    ] {
        assert!(
            super::super::preview_with_agent(
                &f.state.db,
                actor,
                key,
                human,
                ResourceKind::Connection,
                &f.svc.id,
                &f.destination,
                10
            )
            .await
            .is_err()
        );
    }
    f.enable(false).await;
    assert!(f.preview().await.is_err());
    assert!(f.accept(&invitation).await.is_err());
    f.enable(true).await;
    f.state
        .db
        .collection::<Document>(SESSIONS)
        .update_one(
            doc! {"_id":f.session.to_string()},
            doc! {"$set":{"revoked":true}},
        )
        .await
        .unwrap();
    assert!(f.accept(&invitation).await.is_err());
}

#[tokio::test]
async fn inherited_slug_respects_destination_member_scope() {
    let f = Fixture::new(false).await;
    let db = &f.state.db;
    let org = id();
    db.collection(USERS)
        .insert_one(test_utils::test_user(&org, UserType::Org))
        .await
        .unwrap();
    let mut member =
        test_utils::test_membership(&org, &f.destination, OrgRole::Member, Some(vec![]));
    db.collection::<OrgMembership>(MEMBERS)
        .insert_one(&member)
        .await
        .unwrap();
    db.collection::<Document>(SERVICES)
        .insert_one(doc! {"_id":id(),"user_id":&org,"is_active":true,"slug":&f.svc.slug})
        .await
        .unwrap();
    let before = f.preview().await.unwrap();
    let (_, _, invitation) = f.invite().await;
    member.allowed_service_ids = None;
    db.collection::<OrgMembership>(MEMBERS)
        .replace_one(doc! {"_id":&member.id}, &member)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(before).unwrap(),
        serde_json::to_value(f.preview().await.unwrap()).unwrap()
    );
    assert!(
        matches!(f.accept(&invitation).await,Err(AppError::Conflict(reason)) if reason == CONFLICT)
    );
}

#[tokio::test]
async fn private_namespace_is_checked_only_by_recipient() {
    let f = Fixture::new(false).await;
    let db = &f.state.db;
    let before = f.preview().await.unwrap();
    assert_eq!(before.destination_name, f.destination);
    let query = api::DestinationQuery {
        user_type: "person".into(),
        search: f.destination.clone(),
        offset: 0,
    };
    let Json(list) = api::destinations(
        State(f.state.clone()),
        f.sender(),
        Path((ResourceKind::Connection, f.svc.id.clone())),
        axum::extract::Query(query),
    )
    .await
    .unwrap();
    assert_eq!(list.users.len(), 1);
    assert!(list.users[0].display_name.is_none() && list.users[0].email.is_empty());
    let endpoint = id();
    db.collection::<Document>(ENDPOINTS)
        .insert_one(doc! {"_id":&endpoint, "user_id":&f.destination})
        .await
        .unwrap();
    for (name, active) in [(SERVICES, true), (SERVICES, false), (POOLS, true)] {
        let rows = db.collection::<Document>(name);
        let row = id();
        rows.insert_one(
            doc! {"_id":&row,"user_id":&f.destination,"slug":&f.svc.slug,"is_active":active,"endpoint_id":&endpoint},
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::to_value(&before).unwrap(),
            serde_json::to_value(f.preview().await.unwrap()).unwrap()
        );
        let (_, _, invitation) = f.invite().await;
        assert!(
            matches!(f.accept(&invitation).await,Err(AppError::Conflict(reason)) if reason == CONFLICT)
        );
        rows.delete_one(doc! {"_id":row}).await.unwrap();
    }
    db.collection::<Document>(SERVICES)
        .update_one(
            doc! {"_id":&f.svc.id},
            doc! {"$set":{"credential_binding":"platform"}},
        )
        .await
        .unwrap();
    let blocked = f.preview().await.unwrap();
    assert!(!blocked.blockers.is_empty());
    db.collection::<Document>(SERVICES)
        .insert_one(doc! {"_id":id(),"user_id":&f.destination,"slug":&f.svc.slug,"is_active":true})
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(blocked).unwrap(),
        serde_json::to_value(f.preview().await.unwrap()).unwrap()
    );
    assert_eq!(
        db.collection::<Document>(KEYS)
            .count_documents(doc! {"user_id":&f.owner})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.collection::<Document>(RECEIPTS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn manifest_binds_all_dependent_kinds() {
    let f = Fixture::new(false).await;
    let (_, _, invitation) = f.invite().await;
    for (name, mut row) in [
        (
            AGENTS,
            doc! {"kind":"nyxbot","owner_model_route":{"connection_id":&f.svc.id}},
        ),
        (
            CONSENTS,
            doc! {"actor_user_id":&f.owner,"connection_id":&f.svc.id,"decision":"always"},
        ),
        (
            KEY_READ_GRANTS,
            doc! {"targets":[{"owner_id":&f.owner,"user_service_id":&f.svc.id}]},
        ),
        (
            APPROVALS,
            doc! {"execution":{"v1":{"binding":{"owner_user_id":&f.owner,"connection_id":&f.svc.id}}}},
        ),
        (
            AGENTS,
            doc! {"kind":"specialist","grants":{"service_ids":[&f.svc.id]}},
        ),
        (
            BINDINGS,
            doc! {"user_service_id":&f.svc.id,"user_api_key_id":&f.svc.api_key_id},
        ),
        (TRIGGERS, doc! {"user_service_id":&f.svc.id}),
        (
            API_KEYS,
            doc! {"allowed_service_ids":[&f.svc.id],"allow_all_services":false},
        ),
    ] {
        row.extend(doc! {"_id":id(),"user_id":&f.owner});
        f.state
            .db
            .collection::<Document>(name)
            .insert_one(row)
            .await
            .unwrap();
    }
    let p = f.preview().await.unwrap();
    assert!(p.blockers.is_empty());
    let manifest = p.connection.unwrap();
    for ids in [
        manifest.specialists,
        manifest.model_routes,
        manifest.agent_consents,
        manifest.key_read_grants,
        manifest.execution_permissions,
        manifest.agent_bindings,
        manifest.triggers,
        manifest.api_keys,
    ] {
        assert_eq!(ids.len(), 1);
    }
    assert!(f.accept(&invitation).await.is_err());
}

#[tokio::test]
async fn rejects_unproven_oauth_provider_refresh_platform_pool_node_and_shared_rows() {
    let f = Fixture::new(false).await;
    let db = &f.state.db;
    for (name, patch) in [
        (KEYS, doc! {"source":null}),
        (KEYS, doc! {"source_id":id()}),
        (KEYS, doc! {"credential_type":"oauth2"}),
        (KEYS, doc! {"access_token_encrypted":[1]}),
        (KEYS, doc! {"refresh_token_encrypted":[1]}),
        (KEYS, doc! {"oauth_attempt_nonce":id()}),
        (KEYS, doc! {"user_oauth_client_id_encrypted":[1]}),
        (KEYS, doc! {"status":"pending_auth"}),
        (SERVICES, doc! {"credential_binding":"platform"}),
        (SERVICES, doc! {"node_id":id()}),
        (SERVICES, doc! {"forward_access_token":true}),
        (SERVICES, doc! {"source":"auto_provision"}),
    ] {
        let rows = db.collection::<Document>(name);
        let original = rows
            .find_one_and_update(doc! {"user_id":&f.owner}, doc! {"$set":patch})
            .await
            .unwrap()
            .unwrap();
        assert!(!f.preview().await.unwrap().blockers.is_empty());
        rows.replace_one(doc! {"_id":original.get("_id").unwrap()}, &original)
            .await
            .unwrap();
    }
    let key = f.svc.api_key_id.as_ref().unwrap();
    for (name, mut row) in [
        (POOLS, doc! {"members":[{"user_service_id":&f.svc.id}]}),
        (
            SERVICES,
            doc! {"endpoint_id":&f.svc.endpoint_id,"is_active":false},
        ),
        (SERVICES, doc! {"api_key_id":key}),
        (TOKENS, doc! {"connection_id":key}),
        (BOTS, doc! {"connection_id":key}),
        (
            LEASES,
            doc! {"_id":user_token_service::user_api_key_refresh_lease_name(key),
            "expires_at":bson::DateTime::from_millis(bson::DateTime::now().timestamp_millis()+60000)},
        ),
    ] {
        if !row.contains_key("_id") {
            row.insert("_id", id());
        }
        let rows = db.collection::<Document>(name);
        let inserted = rows.insert_one(row).await.unwrap();
        assert!(!f.preview().await.unwrap().blockers.is_empty());
        rows.delete_one(doc! {"_id":inserted.inserted_id})
            .await
            .unwrap();
    }
    assert!(f.preview().await.unwrap().blockers.is_empty());
}

#[tokio::test]
async fn erasure_removes_only_the_departing_owners_bundle() {
    for erase_sender in [true, false] {
        let f = Fixture::new(false).await;
        let (_, _, invitation) = f.invite().await;
        f.accept(&invitation).await.unwrap();
        let departing = if erase_sender { &f.owner } else { &f.recipient };
        let db = &f.state.db;
        personal_erasure_service::ensure_indexes(db).await.unwrap();
        loop {
            match personal_erasure_service::accept(db, departing, departing, None).await {
                Ok(_) => break,
                Err(AppError::ErasurePreparing) => {
                    assert!(
                        personal_erasure_service::prepare_one_for_test(
                            db,
                            &f.state.encryption_keys
                        )
                        .await
                        .unwrap()
                    );
                }
                Err(_) => panic!("erasure admission failed"),
            }
        }
        for _ in 0..256 {
            if db
                .collection::<Document>(USERS)
                .find_one(doc! {"_id":departing})
                .await
                .unwrap()
                .is_none()
            {
                break;
            }
            db.collection::<Document>(crate::models::personal_erasure::COLLECTION_NAME)
                .update_many(doc! {}, doc! {"$set":{"retry_at":bson::DateTime::now()}})
                .await
                .unwrap();
            personal_erasure_service::process_one(&f.state)
                .await
                .unwrap();
        }
        assert!(
            db.collection::<Document>(USERS)
                .find_one(doc! {"_id":departing})
                .await
                .unwrap()
                .is_none()
        );
        for name in [KEYS, ENDPOINTS, SERVICES] {
            let rows = db.collection::<Document>(name);
            assert_eq!(
                rows.count_documents(doc! {"user_id":departing})
                    .await
                    .unwrap(),
                0
            );
            assert_eq!(
                rows.count_documents(doc! {"user_id":&f.destination})
                    .await
                    .unwrap(),
                u64::from(erase_sender)
            );
        }
        assert_eq!(
            db.collection::<Document>(RECEIPTS)
                .count_documents(doc! {})
                .await
                .unwrap(),
            1
        );
    }
}
