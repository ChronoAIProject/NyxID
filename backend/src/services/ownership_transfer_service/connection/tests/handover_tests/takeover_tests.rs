use super::*;
use crate::mw::auth::AuthMethod;
use crate::services::{
    notification_service::DECISION_NOTICES, ownership_transfer_service::takeover as t,
    security_effect_service,
};
use futures::TryStreamExt;

struct Case {
    b: Bundle,
    admin: AuthUser,
    org: String,
}

impl Case {
    async fn new() -> Self {
        let b = Box::pin(Bundle::new(1)).await;
        let org = id();
        let a = id();
        let f = &b.f;
        let db = &f.state.db;
        security_effect_service::ensure_indexes(db).await.unwrap();
        crate::services::role_service::seed_system_roles(db)
            .await
            .unwrap();
        let mut admin = test_utils::test_auth_user(&a);
        let sid = Uuid::new_v4();
        admin.session_id = Some(sid);
        let mut user = test_utils::test_user(&a, UserType::Person);
        user.display_name = Some("Administrator".into());
        db.collection::<User>(USERS)
            .insert_many([user, test_utils::test_user(&org, UserType::Org)])
            .await
            .unwrap();
        let mut source = test_utils::test_membership(&org, &f.owner, OrgRole::Member, None);
        source.revoked_at = Some(Utc::now());
        db.collection(MEMBERS)
            .insert_many([
                source,
                test_utils::test_membership(&org, &a, OrgRole::Admin, None),
                test_utils::test_membership(&org, &f.recipient, OrgRole::Member, None),
            ])
            .await
            .unwrap();
        db.collection::<Document>(SESSIONS)
            .insert_one(doc! {"_id":sid.to_string(),"user_id":&a,"revoked":false,
            "expires_at":bson::DateTime::from_chrono(Utc::now()+chrono::Duration::hours(1))})
            .await
            .unwrap();
        let case = Self { b, admin, org };
        case.flag(true).await;
        case
    }

    async fn flag(&self, on: bool) {
        flags::set_platform_override(
            &self.b.f.state.db,
            flags::ADMIN_TAKEOVER,
            &flags::FlagTarget::Global,
            on,
            &self.b.f.owner,
        )
        .await
        .unwrap();
    }

    async fn role(&self, user: &str, role: &str) {
        self.b
            .f
            .state
            .db
            .collection::<Document>(MEMBERS)
            .update_one(
                doc! {"org_user_id":&self.org,"member_user_id":user},
                doc! {"$set":{"role":role}},
            )
            .await
            .unwrap();
    }

    async fn preview(&self) -> AppResult<h::Manifest> {
        self.selection(h::Selection {
            new_owner_user_id: self.b.f.recipient.clone(),
            specialists: [(self.b.agent.clone(), true)].into(),
            ..Default::default()
        })
        .await
    }

    async fn selection(&self, input: h::Selection) -> AppResult<h::Manifest> {
        let f = &self.b.f;
        Ok(Box::pin(api::takeover_preview(
            State(f.state.clone()),
            self.admin.clone(),
            Path((self.org.clone(), f.owner.clone())),
            Json(input),
        ))
        .await?
        .0)
    }

    async fn send(&self, m: &h::Manifest, request: &str) -> AppResult<String> {
        let f = &self.b.f;
        Ok(Box::pin(api::takeover_offer(
            State(f.state.clone()),
            self.admin.clone(),
            Path((self.org.clone(), f.owner.clone())),
            Json(h::Offer {
                preview_id: m.preview_id.clone(),
                request_id: request.into(),
                expected_version: m.version.clone(),
            }),
        ))
        .await?
        .1
        .0["invitation_id"]
            .as_str()
            .unwrap()
            .into())
    }

    async fn offer(&self) -> String {
        let m = self.preview().await.unwrap();
        assert!(!m.blocked);
        let request = id();
        let invitation = self.send(&m, &request).await.unwrap();
        assert_eq!(self.send(&m, &request).await.unwrap(), invitation);
        invitation
    }

    async fn check_events(&self, last: &str) {
        let f = &self.b.f;
        let db = &f.state.db;
        let events = ["handover_takeover_offered", last];
        let log = db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME);
        assert_eq!(
            log.count_documents(doc! {"event_type":{"$in":events.to_vec()}})
                .await
                .unwrap(),
            0
        );
        for _ in 0..2 {
            security_effect_service::sweep(db, &f.state.encryption_keys)
                .await
                .unwrap();
        }
        for event in events {
            for owner in [
                &self.org,
                &f.owner,
                &f.recipient,
                &self.admin.user_id.to_string(),
            ] {
                let query = doc! {"user_id":owner,"event_type":event};
                assert_eq!(log.count_documents(query.clone()).await.unwrap(), 1);
                let entry = log.find_one(query).await.unwrap().unwrap();
                let facts = entry.get_document("event_data").unwrap();
                assert_eq!(facts.get_str("org_user_id").unwrap(), self.org);
                assert_eq!(facts.get_str("previous_owner_user_id").unwrap(), f.owner);
                assert_eq!(
                    facts.get_str("actor_user_id").unwrap(),
                    self.admin.user_id.to_string()
                );
                assert_eq!(facts.get_str("new_owner_user_id").unwrap(), f.recipient);
                assert_eq!(facts.len(), 8);
                let counts: std::collections::BTreeMap<String, u32> =
                    bson::from_document(facts.get_document("counts").unwrap().clone()).unwrap();
                assert_eq!(counts.len(), 4);
                for kind in ["specialist", "automation", "connection", "channel_bot"] {
                    assert_eq!(counts[kind], 1);
                }
            }
        }
        let history = t::history(db, &f.owner, Default::default()).await.unwrap();
        assert_eq!(history.items.len(), 2);
        DECISION_NOTICES
            .scope(Default::default(), async {
                for _ in 0..2 {
                    t::deliver(&f.state).await.unwrap();
                }
                DECISION_NOTICES.with(|events| {
                    let events = events.borrow();
                    assert_eq!(events.len(), 2);
                    for notice in events.iter() {
                        assert_eq!(notice["user"], f.owner);
                        let body = notice["body"].as_str().unwrap();
                        assert!(body.contains("Administrator") && body.contains("Specialists 1"));
                        assert!(body.contains("Connections 1") && body.contains("Channel bots 1"));
                        for private in [
                            "Weekly report",
                            "Team bot",
                            "Research",
                            "Summarize changes",
                            "private note",
                            "exact-slug",
                        ] {
                            assert!(!body.contains(private));
                        }
                    }
                })
            })
            .await;
    }
}

#[tokio::test]
async fn takeover_preview_does_not_commit_authority_revisions() {
    let c = Box::pin(Case::new()).await;
    let db = &c.b.f.state.db;
    let revisions = || async {
        let mut all = Vec::new();
        for collection in [
            USERS,
            MEMBERS,
            SESSIONS,
            crate::services::erasure_admission::COLLECTION,
        ] {
            let rows: Vec<Document> = db.collection::<Document>(collection)
                .find(doc!{}).sort(doc!{"_id":1})
                .projection(doc!{"membership_authority_revision":1,"ownership_transfer_revision":1,"revision":1})
                .await.unwrap().try_collect().await.unwrap();
            all.push(rows);
        }
        all
    };
    let before = revisions().await;
    let m = c.preview().await.unwrap();
    assert!(!m.blocked);
    assert_eq!(before, revisions().await);
    assert!(c.send(&m, &id()).await.is_ok());
}

#[tokio::test]
async fn takeover_sent_is_limited_to_the_current_initiating_admin() {
    let c = Box::pin(Case::new()).await;
    let f = &c.b.f;
    let i = c.offer().await;
    let sent = |auth| api::outgoing(State(f.state.clone()), auth, Query(Default::default()));
    let open = |auth| {
        Box::pin(api::handover_detail(
            State(f.state.clone()),
            auth,
            Path(("outgoing".into(), i.clone())),
        ))
    };
    let withdraw = |auth| Box::pin(api::withdraw(State(f.state.clone()), auth, Path(i.clone())));
    let admin = c.admin.user_id.to_string();
    let rows = sent(c.admin.clone()).await.unwrap().0.items;
    assert_eq!(rows.len(), 1);
    let entry = serde_json::to_value(&rows[0]).unwrap();
    assert_eq!(entry["invitation_id"], i);
    assert_eq!(entry["takeover_org_id"], c.org);
    assert!(open(c.admin.clone()).await.is_ok());
    c.role(&f.recipient, "admin").await;
    for other in [f.sender(), c.b.recipient.clone()] {
        assert!(sent(other.clone()).await.unwrap().0.items.is_empty());
        assert!(open(other.clone()).await.is_err());
        assert!(withdraw(other).await.is_err());
    }
    c.role(&admin, "member").await;
    assert!(sent(c.admin.clone()).await.unwrap().0.items.is_empty());
    assert!(open(c.admin.clone()).await.is_err());
    assert!(withdraw(c.admin.clone()).await.is_err());
    c.role(&admin, "admin").await;
    let orgs = f.state.db.collection::<Document>(USERS);
    orgs.update_one(doc! {"_id":&c.org}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert!(sent(c.admin.clone()).await.unwrap().0.items.is_empty());
    assert!(open(c.admin.clone()).await.is_err());
    assert!(withdraw(c.admin.clone()).await.is_err());
    orgs.update_one(doc! {"_id":&c.org}, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();
    assert!(withdraw(c.admin.clone()).await.is_ok());
    assert!(sent(c.admin.clone()).await.unwrap().0.items.is_empty());
    assert!(c.b.accept(&i).await.is_err());
    c.check_events("handover_takeover_cancelled").await;
}

#[tokio::test]
async fn takeover_x_standalone_and_linked_never_move_or_lease_personal_oauth() {
    use crate::services::coordination_service::{LeaseStore, cluster_lease_runtime};
    for linked in [false, true] {
        let c = Box::pin(Case::new()).await;
        let f = &c.b.f;
        let db = &f.state.db;
        let (bot, key) =
            crate::services::ownership_transfer_tests::insert_x_bot_for(db, &f.owner, &f.recipient)
                .await;
        let links = db.collection::<Document>(crate::models::nyxbot_channel::COLLECTION_NAME);
        let mut input = h::Selection {
            new_owner_user_id: f.recipient.clone(),
            ..Default::default()
        };
        if linked {
            links
                .update_one(
                    doc! {"channel_bot_id":&c.b.bot},
                    doc! {"$set":{"channel_bot_id":&bot.id,"platform":"x"}},
                )
                .await
                .unwrap();
            input.specialists.insert(c.b.agent.clone(), true);
        } else {
            input.channel_bots.insert(bot.id.clone());
        }
        let m = c.selection(input).await.unwrap();
        assert!(!m.blocked);
        let i = c.send(&m, &id()).await.unwrap();
        let lease = cluster_lease_runtime()
            .acquire(
                db,
                &user_token_service::user_api_key_refresh_lease_name(&key.id),
            )
            .await
            .unwrap()
            .unwrap();
        let detail = c.b.detail(&i).await.unwrap();
        assert!(!detail.blocked);
        assert!(!serde_json::to_string(&detail).unwrap().contains(&bot.id));
        let receipt = c.b.accept(&i).await.unwrap().handover.unwrap();
        LeaseStore::release(db, &lease).await.unwrap();
        let actions = serde_json::to_value(&receipt.checklist).unwrap();
        assert!(
            actions
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["action"] == "connect_bot" && a["href"] == "/channel-bots")
        );
        assert!(!serde_json::to_string(&receipt).unwrap().contains(&bot.id));
        for (collection, asset) in [(BOTS, &bot.id), (KEYS, &key.id)] {
            assert_eq!(
                db.collection::<Document>(collection)
                    .count_documents(doc! {"_id":asset,"user_id":&f.owner})
                    .await
                    .unwrap(),
                1
            );
        }
        assert_eq!(
            db.collection::<Document>(KEYS)
                .count_documents(doc! {"user_id":&f.recipient,"credential_type":"oauth2"})
                .await
                .unwrap(),
            0
        );
        if linked {
            assert_eq!(
                links
                    .count_documents(doc! {"channel_bot_id":&bot.id,"status":"disconnected"})
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(
                db.collection::<Document>(AGENTS)
                    .count_documents(doc! {"user_id":&f.recipient,"kind":"specialist"})
                    .await
                    .unwrap(),
                1
            );
        }
        assert_eq!(
            db.collection::<Document>(PENDING)
                .count_documents(
                    doc! {"invitation_id":&i,"handover.counts.channel_bot":{"$exists":false}}
                )
                .await
                .unwrap(),
            1
        );
    }
}

#[tokio::test]
async fn takeover_embedded_instagram_user_grant_stays_with_source() {
    embedded_meta_grant_stays_with_source("instagram").await;
}

#[tokio::test]
async fn takeover_embedded_messenger_page_token_stays_with_source() {
    embedded_meta_grant_stays_with_source("messenger").await;
}

async fn embedded_meta_grant_stays_with_source(platform: &str) {
    let c = Box::pin(Case::new()).await;
    let f = &c.b.f;
    let bots = f.state.db.collection::<Document>(BOTS);
    bots.update_one(doc! {"_id":&c.b.bot}, doc! {"$set":{"platform":platform}})
        .await
        .unwrap();
    let receipt =
        c.b.accept(&c.offer().await)
            .await
            .unwrap()
            .handover
            .unwrap();
    assert!(
        serde_json::to_value(receipt.checklist)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "connect_bot")
    );
    assert_eq!(
        bots.count_documents(doc! {"_id":&c.b.bot,"user_id":&f.owner})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn takeover_incomplete_assignment_can_be_left_behind() {
    let c = Box::pin(Case::new()).await;
    let f = &c.b.f;
    let db = &f.state.db;
    let links = db.collection::<Document>(crate::models::nyxbot_channel::COLLECTION_NAME);
    links
        .update_one(
            doc! {"channel_bot_id":&c.b.bot},
            doc! {"$set":{"status":"failed"}},
        )
        .await
        .unwrap();
    let input = h::Selection {
        new_owner_user_id: f.recipient.clone(),
        channel_bots: [c.b.bot.clone()].into(),
        ..Default::default()
    };
    let m = c.selection(input).await.unwrap();
    assert!(m.blocked);
    let items = serde_json::to_value(m.items).unwrap();
    assert_eq!(items[0]["selected"], false);
    assert_eq!(items[0]["blockers"][0], t::INCOMPLETE_BOT);
    let m = c
        .selection(h::Selection {
            new_owner_user_id: f.recipient.clone(),
            channel_bots: [c.b.bot.clone()].into(),
            connections: [f.svc.id.clone()].into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!m.blocked);
    let i = c.offer().await;
    c.b.accept(&i).await.unwrap();
    assert_eq!(
        links
            .count_documents(doc! {"channel_bot_id":&c.b.bot,"status":"disconnected"})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.collection::<Document>(BOTS)
            .count_documents(doc! {"_id":&c.b.bot,"user_id":&f.owner})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.collection::<Document>(AGENTS)
            .count_documents(doc! {"user_id":&f.recipient,"kind":"specialist"})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn takeover_inbox_memory_history_and_retry() {
    let c = Box::pin(Case::new()).await;
    let f = &c.b.f;
    let db = &f.state.db;
    let personal = team::ensure_nyxbot(db, &f.owner).await.unwrap();
    let old = f.key(&f.owner).await;
    let now = bson::DateTime::now();
    db.collection::<Document>(AGENTS).update_one(doc!{"_id":&c.b.agent},doc!{"$set":{"memory":[{"id":id(),"text":"private note","created_at":now,"updated_at":now}]}}).await.unwrap();
    db.collection::<Document>(USERS)
        .update_one(doc! {"_id":&f.owner}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    let i = c.offer().await;
    assert!(!c.b.withdraw(&i).await);
    let list = api::incoming(State(f.state.clone()), c.b.recipient.clone())
        .await
        .unwrap();
    let body = serde_json::to_value(&list.0).unwrap();
    assert_eq!(body[0]["takeover_admin"], "Administrator");
    assert!(
        !serde_json::to_string(&c.b.detail(&i).await.unwrap())
            .unwrap()
            .contains("private note")
    );
    let receipt = c.b.accept(&i).await.unwrap().handover.unwrap();
    let actions = serde_json::to_value(&receipt.checklist).unwrap();
    let actions = actions.as_array().unwrap();
    assert!(
        actions
            .iter()
            .any(|a| a["action"] == "verify_bot" && a["resolved"] == false)
    );
    assert!(!actions.iter().any(|a| a["action"] == "reconnect"));
    let moved = db
        .collection::<UserService>(SERVICES)
        .find_one(doc! {"user_id":&f.recipient,"slug":&f.svc.slug,"is_active":true})
        .await
        .unwrap()
        .unwrap();
    let new = f.key(&f.recipient).await;
    assert_ne!(moved.id, f.svc.id);
    assert_ne!(moved.endpoint_id, f.svc.endpoint_id);
    assert_ne!(new.id, old.id);
    assert_eq!(moved.api_key_id.as_ref(), Some(&new.id));
    let keys = &f.state.encryption_keys;
    let before = CredentialRecord::key(&old)
        .decrypt(keys, FIELD, old.credential_encrypted.as_deref().unwrap())
        .await
        .unwrap();
    let after = CredentialRecord::key(&new)
        .decrypt(keys, FIELD, new.credential_encrypted.as_deref().unwrap())
        .await
        .unwrap();
    assert!(*before == *after);
    for collection in [KEYS, ENDPOINTS] {
        assert_eq!(
            db.collection::<Document>(collection)
                .count_documents(doc! {"user_id":&f.owner})
                .await
                .unwrap(),
            0
        );
    }
    assert!(c.b.accept(&i).await.is_ok());
    assert_eq!(
        db.collection::<Document>(AGENTS)
            .count_documents(doc! {"user_id":&f.recipient,"memory.text":"private note","grants.service_ids":&moved.id})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.collection::<Document>(AGENTS)
            .count_documents(doc! {"user_id":&f.owner,"_id":personal.id,"destroyed_at":null})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.collection::<Document>(SERVICES)
            .count_documents(doc! {"_id":&f.svc.id,"user_id":&f.owner,"is_active":false,"deleted_at":{"$ne":null}})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.collection::<Document>(BOTS)
            .count_documents(doc! {"_id":&c.b.bot,"user_id":&f.recipient,"ownership_version":1})
            .await
            .unwrap(),
        1
    );
    c.check_events("handover_takeover_accepted").await;
}

#[tokio::test]
async fn takeover_rejoin_cancels_before_a_second_exit() {
    let c = Box::pin(Case::new()).await;
    let f = &c.b.f;
    let i = c.offer().await;
    crate::services::org_service::create_membership(
        &f.state.db,
        &c.org,
        &f.owner,
        OrgRole::Member,
        crate::models::org_membership::MemberScopeSource::Override,
        None,
    )
    .await
    .unwrap();
    assert!(c.b.accept(&i).await.is_err());
    assert!(c.preview().await.is_err());
    crate::services::org_service::revoke_membership(&f.state.db, &c.org, &f.owner)
        .await
        .unwrap();
    assert!(c.b.accept(&i).await.is_err());
    c.b.unchanged().await;
    c.check_events("handover_takeover_cancelled").await;
}

#[tokio::test]
async fn takeover_session_membership_and_authority() {
    let c = Box::pin(Case::new()).await;
    let f = &c.b.f;
    let list = |auth, org| {
        api::departed_members(
            State(f.state.clone()),
            auth,
            Path(org),
            Query(t::Query::default()),
        )
    };
    let rows = list(c.admin.clone(), c.org.clone()).await.unwrap().0.items;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, f.owner);
    for method in [
        AuthMethod::ApiKey,
        AuthMethod::Delegated,
        AuthMethod::Relay,
        AuthMethod::ServiceAccount,
        AuthMethod::AccessToken,
    ] {
        let mut auth = c.admin.clone();
        auth.auth_method = method;
        if matches!(auth.auth_method, AuthMethod::AccessToken) {
            auth.oauth_client_id = Some(id());
        }
        assert!(list(auth, c.org.clone()).await.is_err());
    }
    assert!(list(c.b.recipient.clone(), c.org.clone()).await.is_err());
    assert!(list(c.admin.clone(), id()).await.is_err());
    for source in [id(), c.admin.user_id.to_string(), f.recipient.clone()] {
        assert!(
            api::takeover_inventory(
                State(f.state.clone()),
                c.admin.clone(),
                Path((c.org.clone(), source)),
                Query(t::Query::default())
            )
            .await
            .is_err()
        );
    }
    let m = c.preview().await.unwrap();
    let admin = c.admin.user_id.to_string();
    c.role(&admin, "member").await;
    assert!(c.send(&m, &id()).await.is_err());
    c.role(&admin, "admin").await;
    let i = c.offer().await;
    c.role(&admin, "member").await;
    assert!(c.b.accept(&i).await.is_err());
    c.role(&admin, "admin").await;
    c.role(&f.recipient, "viewer").await;
    assert!(c.b.accept(&i).await.is_err());
    assert!(c.preview().await.is_err());
    c.b.unchanged().await;
}

#[tokio::test]
async fn takeover_gates_and_erasure() {
    for index in 0..3 {
        let c = Box::pin(Case::new()).await;
        let f = &c.b.f;
        let db = &f.state.db;
        c.flag(false).await;
        assert!(c.preview().await.is_err());
        c.flag(true).await;
        let i = c.offer().await;
        let admin = c.admin.user_id.to_string();
        let mut tx = db.client().start_session().await.unwrap();
        tx.start_transaction().await.unwrap();
        crate::services::erasure_admission::close_in_session(
            db,
            [&admin, &f.owner, &f.recipient][index],
            &mut tx,
        )
        .await
        .unwrap();
        tx.commit_transaction().await.unwrap();
        assert!(c.b.accept(&i).await.is_err());
        assert!(c.preview().await.is_err());
    }
    let c = Box::pin(Case::new()).await;
    let db = &c.b.f.state.db;
    let i = c.offer().await;
    let replica = security_readiness_service::overlapping_test_replica(db).await;
    security_readiness_service::remove_test_replica_capability(db, &replica, t::READINESS).await;
    assert!(c.b.accept(&i).await.is_err());
    assert!(c.preview().await.is_err());
}

#[tokio::test]
async fn takeover_self_acceptance_and_standalone_reconnect() {
    let c = Box::pin(Case::new()).await;
    let f = &c.b.f;
    let admin = c.admin.user_id.to_string();
    f.state
        .db
        .collection::<Document>(KEYS)
        .update_one(
            doc! {"user_id":&f.owner},
            doc! {"$set":{"credential_type":"oauth2"}},
        )
        .await
        .unwrap();
    let manifest = c
        .selection(h::Selection {
            new_owner_user_id: admin.clone(),
            connections: [f.svc.id.clone()].into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let invitation = c.send(&manifest, &id()).await.unwrap();
    let accept = || {
        Box::pin(api::accept(
            State(f.state.clone()),
            c.admin.clone(),
            Path(invitation.clone()),
            None,
        ))
    };
    c.flag(false).await;
    assert!(accept().await.is_err());
    c.flag(true).await;
    let receipt = accept().await.unwrap().0.handover.unwrap();
    let actions = serde_json::to_value(receipt.checklist).unwrap();
    let slot = actions[0]["slot"].as_str().unwrap();
    assert!(actions[0]["affected"].as_array().unwrap().is_empty());
    assert!(
        rc::review(&f.state.db, &admin, &invitation, slot)
            .await
            .is_ok()
    );
    c.flag(false).await;
    assert!(accept().await.is_ok());
    let intents = f
        .state
        .db
        .collection::<Document>(crate::models::security_effect_intent::COLLECTION_NAME);
    assert_eq!(
        intents
            .count_documents(doc! {"event.event_type":"handover_takeover_accepted"})
            .await
            .unwrap(),
        3
    );
}

#[tokio::test]
async fn takeover_oauth_scopes_stay_bound_to_a_reconnect_slot() {
    let c = Box::pin(Case::new()).await;
    let f = &c.b.f;
    let db = &f.state.db;
    let key = f.svc.api_key_id.as_ref().unwrap();
    db.collection::<Document>(KEYS)
        .update_one(
            doc! {"_id":key},
            doc! {"$set":{"credential_type":"oauth2","token_scopes":"read write"}},
        )
        .await
        .unwrap();
    let invitation = c.offer().await;
    c.b.accept(&invitation).await.unwrap();
    assert_eq!(
        db.collection::<Document>(RECEIPTS)
            .count_documents(doc! {
                "invitation_id":&invitation,"handover.reconnect.0.scopes":["read","write"],
                "handover.reconnect.0.installed":null
            })
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.collection::<Document>(KEYS)
            .count_documents(doc! {"_id":key,"user_id":&f.owner})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.collection::<Document>(KEYS)
            .count_documents(doc! {"user_id":&f.recipient,"credential_type":"oauth2"})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn takeover_mixed_selection_moves_once_and_leaves_oauth_for_reconnect() {
    let c = Box::pin(Case::new()).await;
    let f = &c.b.f;
    let db = &f.state.db;
    let mut oauth = f.svc.clone();
    oauth.id = id();
    oauth.slug = "personal-oauth".into();
    let mut key = f.key(&f.owner).await;
    key.id = id();
    key.credential_type = "oauth2".into();
    key.credential_encrypted = None;
    key.token_scopes = Some("read".into());
    oauth.api_key_id = Some(key.id.clone());
    let mut endpoint = db
        .collection::<UserEndpoint>(ENDPOINTS)
        .find_one(doc! {"_id":&f.svc.endpoint_id})
        .await
        .unwrap()
        .unwrap();
    endpoint.id = id();
    oauth.endpoint_id = endpoint.id.clone();
    db.collection::<UserEndpoint>(ENDPOINTS)
        .insert_one(endpoint)
        .await
        .unwrap();
    db.collection::<UserApiKey>(KEYS)
        .insert_one(&key)
        .await
        .unwrap();
    db.collection::<UserService>(SERVICES)
        .insert_one(&oauth)
        .await
        .unwrap();
    let m = c
        .selection(h::Selection {
            new_owner_user_id: f.recipient.clone(),
            specialists: [(c.b.agent.clone(), true)].into(),
            connections: [f.svc.id.clone(), oauth.id.clone()].into(),
            channel_bots: [c.b.bot.clone()].into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!m.blocked);
    let i = c.send(&m, &id()).await.unwrap();
    let receipt = c.b.accept(&i).await.unwrap().handover.unwrap();
    c.check_events("handover_takeover_accepted").await;
    let items = serde_json::to_value(receipt.items).unwrap();
    for kind in ["connection", "channel_bot", "connection_setup"] {
        assert_eq!(
            items
                .as_array()
                .unwrap()
                .iter()
                .filter(|a| a["kind"] == kind)
                .count(),
            1
        );
    }
    let actions = serde_json::to_value(receipt.checklist).unwrap();
    assert!(
        actions
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "reconnect"
                && a["slug"] == oauth.slug
                && a["resolved"] == false)
    );
    assert_eq!(
        db.collection::<Document>(KEYS)
            .count_documents(doc! {"user_id":&f.owner,"_id":&key.id})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.collection::<Document>(SERVICES)
            .count_documents(
                doc! {"user_id":&f.recipient,"slug":&f.svc.slug,"_id":{"$ne":&f.svc.id}}
            )
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn takeover_admin_signout_voids_offer() {
    let c = Box::pin(Case::new()).await;
    let i = c.offer().await;
    let f = &c.b.f;
    let sessions = f.state.db.collection::<Document>(SESSIONS);
    sessions
        .update_one(doc! {"user_id":&f.owner}, doc! {"$set":{"revoked":true}})
        .await
        .unwrap();
    assert!(c.b.detail(&i).await.is_ok());
    sessions
        .update_one(
            doc! {"_id":c.admin.session_id.unwrap().to_string()},
            doc! {"$set":{"revoked":true}},
        )
        .await
        .unwrap();
    assert!(c.b.accept(&i).await.is_err());
    c.b.unchanged().await;
}

#[tokio::test]
async fn takeover_slug_conflict_aborts_entire_publication() {
    let c = Box::pin(Case::new()).await;
    let f = &c.b.f;
    let mut mine = f.svc.clone();
    mine.id = id();
    mine.api_key_id = Some(id());
    mine.endpoint_id = id();
    mine.user_id = f.recipient.clone();
    f.state
        .db
        .collection::<UserService>(SERVICES)
        .insert_one(mine)
        .await
        .unwrap();
    let i = c.offer().await;
    assert!(matches!(c.b.accept(&i).await, Err(AppError::Conflict(_))));
    c.b.unchanged().await;
}

#[tokio::test]
async fn takeover_bot_alone_retires_assignment_and_queues_release() {
    let c = Box::pin(Case::new()).await;
    let f = &c.b.f;
    let db = &f.state.db;
    reserve_setup(&c.b, true).await;
    let m = c
        .selection(h::Selection {
            new_owner_user_id: f.recipient.clone(),
            channel_bots: [c.b.bot.clone()].into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let invitation = c.send(&m, &id()).await.unwrap();
    let receipt = c.b.accept(&invitation).await.unwrap().handover.unwrap();
    assert_eq!(receipt.items.len(), 1);
    let actions = serde_json::to_value(&receipt.checklist).unwrap();
    assert_eq!(actions[0]["action"], "verify_bot");
    assert_eq!(actions[0]["resolved"], false);
    for (collection, filter) in [
        (
            BOTS,
            doc! {"_id":&c.b.bot,"user_id":&f.recipient,"ownership_version":1},
        ),
        (
            AGENTS,
            doc! {"_id":&c.b.agent,"user_id":&f.owner,"destroyed_at":null},
        ),
        (
            crate::models::nyxbot_channel::COLLECTION_NAME,
            doc! {"channel_bot_id":&c.b.bot,"status":"disconnected"},
        ),
        (
            crate::models::security_effect_intent::COLLECTION_NAME,
            doc! {"event.event_type":"nyxbot_gateway_release_queued"},
        ),
    ] {
        assert_eq!(
            db.collection::<Document>(collection)
                .count_documents(filter)
                .await
                .unwrap(),
            1,
            "{collection}"
        );
    }
}

#[tokio::test]
async fn takeover_excluded_bot_stays_and_disconnects() {
    let c = Box::pin(Case::new()).await;
    let f = &c.b.f;
    let m = c
        .selection(h::Selection {
            new_owner_user_id: f.recipient.clone(),
            specialists: [(c.b.agent.clone(), true)].into(),
            channel_bots: [c.b.bot.clone()].into(),
            exclude: [format!("channel_bot:{}", c.b.bot)].into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let invitation = c.send(&m, &id()).await.unwrap();
    let receipt = c.b.accept(&invitation).await.unwrap().handover.unwrap();
    assert!(
        !serde_json::to_value(receipt.checklist)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "verify_bot")
    );
    assert_eq!(
        f.state
            .db
            .collection::<Document>(BOTS)
            .count_documents(doc! {"user_id":&f.owner,"_id":&c.b.bot})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        f.state
            .db
            .collection::<Document>(crate::models::nyxbot_channel::COLLECTION_NAME)
            .count_documents(doc! {"channel_bot_id":&c.b.bot,"status":"disconnected"})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn takeover_busy_and_recipient_capacity() {
    let c = Box::pin(Case::new()).await;
    let db = &c.b.f.state.db;
    let invitation = c.offer().await;
    let runs = db.collection::<Document>(crate::models::trigger_run::COLLECTION_NAME);
    let run = runs
        .insert_one(doc! {"trigger_id":c.b.trigger_id().await,"outcome":"running"})
        .await
        .unwrap();
    assert!(c.b.detail(&invitation).await.unwrap().blocked);
    assert!(c.b.accept(&invitation).await.is_err());
    runs.delete_one(doc! {"_id":run.inserted_id}).await.unwrap();
    let agents = db.collection::<Document>(AGENTS);
    let mut specialist = agents
        .find_one(doc! {"_id":&c.b.agent})
        .await
        .unwrap()
        .unwrap();
    specialist.insert("user_id", &c.b.f.recipient);
    for n in 0..8 {
        specialist.insert("_id", id());
        specialist.insert("name", format!("expert{n}"));
        agents.insert_one(&specialist).await.unwrap();
    }
    let review = c.b.detail(&invitation).await.unwrap();
    assert!(!review.blockers.is_empty());
    assert!(c.b.accept(&invitation).await.is_err());
    c.b.unchanged().await;
}

#[tokio::test]
async fn takeover_offer_races() {
    for personal in [false, true] {
        let c = Box::pin(Case::new()).await;
        let a = c.preview().await.unwrap();
        let b = if personal {
            c.b.preview(vec![]).await.unwrap()
        } else {
            c.preview().await.unwrap()
        };
        let r1 = id();
        let r2 = id();
        let (first, second) = tokio::join!(c.send(&a, &r1), async {
            if personal {
                c.b.send(b).await
            } else {
                c.send(&b, &r2).await
            }
        });
        assert_ne!(first.is_ok(), second.is_ok());
    }
}
