use super::*;
use crate::models::credits::Credits;
use crate::services::platform_entry_native::tests::credentials::BotSecret;

#[test]
fn absent_guest_policy_is_closed_and_exact_cap_round_trips() {
    let policy: GuestPolicy = bson::from_document(doc! {}).unwrap();
    assert!(!policy.enabled);
    assert!(policy.daily_credits.is_none());
    let policy = GuestPolicy {
        daily_credits: Some("0.000000000001".parse::<Credits>().unwrap()),
        ..Default::default()
    };
    let stored = bson::to_document(&policy).unwrap();
    assert!(matches!(
        stored.get("daily_credits"),
        Some(bson::Bson::Decimal128(_))
    ));
    assert_eq!(bson::from_document::<GuestPolicy>(stored).unwrap(), policy);
}

#[test]
fn guest_rate_identity_is_binding_scoped_and_does_not_store_sender_id() {
    assert_ne!(sender_hash("one", "123"), sender_hash("two", "123"));
    assert_eq!(sender_hash("one", "123"), sender_hash("one", "123"));
    assert_eq!(sender_hash("one", "123").len(), 64);
}

#[test]
fn budget_day_changes_at_utc_midnight() {
    let before = chrono::DateTime::parse_from_rfc3339("2026-11-04T23:59:59Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    assert_eq!(budget::day_key("channel", before), "channel:2026-11-04");
    assert_eq!(
        budget::day_key("channel", before + chrono::Duration::seconds(1)),
        "channel:2026-11-05"
    );
}

pub(crate) struct Fixture {
    pub(crate) org: crate::services::org_agent_tests::Fixture,
    channel: NyxbotChannel,
    pub(crate) agent: AssistantAgent,
    bot: ChannelBot,
}

#[tokio::test]
async fn meta_member_confirmation_and_admission_require_the_current_consent() {
    use crate::services::channel_meta_service::scopes;
    let mut f = Fixture::new("meta_member_grants").await;
    let db = &f.org.state.db;
    f.bot.platform = "instagram".into();
    f.channel.platform = "instagram".into();
    f.bot.meta_binding = Some(bson::from_document(doc! {
        "grant_id":uuid::Uuid::new_v4().to_string(),"generation":1_i64,"grant_start_generation":1_i64,
        "token_fingerprint":"a".repeat(64),"grant_actor_id":&f.org.admin,"grant_subject_id":"900",
        "app_id":"111","exclusive_routing_verified":true,"subscription":"active","authorized_at":bson::DateTime::now(),
    }).unwrap());
    db.collection::<ChannelBot>("channel_bots")
        .replace_one(doc! {"_id":&f.bot.id}, &f.bot)
        .await
        .unwrap();
    db.collection::<NyxbotChannel>("nyxbot_channels")
        .replace_one(doc! {"_id":&f.channel.id}, &f.channel)
        .await
        .unwrap();
    let actor = &f.org.member;
    let a = scopes::reference(&f.bot).unwrap();
    let issued = links::issue(db, actor, &f.channel).await.unwrap();
    assert!(
        links::receive_for_grant(
            db,
            &f.channel,
            "same-participant",
            issued["code"].as_str().unwrap(),
            None,
            Some(&a)
        )
        .await
        .unwrap()
    );
    links::confirm(db, actor, &f.channel, issued["id"].as_str().unwrap())
        .await
        .unwrap();
    assert!(
        sender(db, &f.channel, "same-participant", true, &f.agent.id)
            .await
            .is_ok()
    );
    let delayed = links::issue(db, actor, &f.channel).await.unwrap();
    assert!(
        links::receive_for_grant(
            db,
            &f.channel,
            "second-participant",
            delayed["code"].as_str().unwrap(),
            None,
            Some(&a)
        )
        .await
        .unwrap()
    );
    let mut b = f.bot.clone();
    let binding = b.meta_binding.as_mut().unwrap();
    binding.grant_id = uuid::Uuid::new_v4().to_string();
    binding.grant_subject_id = "901".into();
    binding.generation = 2;
    binding.grant_start_generation = 2;
    crate::services::transaction_service::run_db_only(
        db,
        &(db, &f.bot, &b),
        |tx, &(db, old, next)| {
            Box::pin(async move {
                scopes::cutover(db, tx, old, next.meta_binding.as_ref().unwrap()).await?;
                db.collection::<ChannelBot>("channel_bots")
                    .replace_one(doc! {"_id":&old.id}, next)
                    .session(tx)
                    .await?;
                Ok(())
            })
        },
    )
    .await
    .unwrap();
    assert!(
        links::confirm(db, actor, &f.channel, delayed["id"].as_str().unwrap())
            .await
            .is_err()
    );
    assert!(
        sender(db, &f.channel, "same-participant", true, &f.agent.id)
            .await
            .is_err()
    );
    let fresh = links::issue(db, actor, &f.channel).await.unwrap();
    let b = scopes::reference(&b).unwrap();
    assert!(
        links::receive_for_grant(
            db,
            &f.channel,
            "same-participant",
            fresh["code"].as_str().unwrap(),
            None,
            Some(&b)
        )
        .await
        .unwrap()
    );
    links::confirm(db, actor, &f.channel, fresh["id"].as_str().unwrap())
        .await
        .unwrap();
    assert!(
        sender(db, &f.channel, "same-participant", true, &f.agent.id)
            .await
            .is_ok()
    );
    let stored = db
        .collection::<SenderLink>(LINKS)
        .find_one(doc! {"channel_id":&f.channel.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.meta_grant.as_ref().unwrap().grant_id, b.grant_id);
}
impl Fixture {
    pub(crate) async fn new(name: &str) -> Self {
        let mut org = crate::services::org_agent_tests::Fixture::new(name).await;
        // Existing #2215 coverage explicitly models the pre-cutover fleet.
        org.readiness.abort();
        org.readiness =
            super::super::security_readiness_service::legacy_org_guest_test_replica(&org.state.db)
                .await;
        let (agent, _) = org.create().await;
        let db = &org.state.db;
        ensure_indexes(db).await.unwrap();
        db.collection::<bson::Document>("audit_log")
            .create_index(
                mongodb::IndexModel::builder()
                    .keys(doc! {"event_type":1,"created_at":-1})
                    .build(),
            )
            .await
            .unwrap();
        crate::services::feature_flag_service::set_platform_override(
            db,
            FLAG,
            &crate::services::feature_flag_service::FlagTarget::Global,
            true,
            &org.admin,
        )
        .await
        .unwrap();
        let bot:ChannelBot=bson::from_document(doc!{"_id":uuid::Uuid::new_v4().to_string(),"user_id":&org.org,"platform":"lark","label":"Organization bot",
            "platform_bot_id":"123","platform_bot_username":"helper","bot_token_encrypted":bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes:vec![]},
            "webhook_secret_hash":"hash","webhook_registered":true,"status":"active","is_active":true,"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).unwrap();
        db.collection::<ChannelBot>("channel_bots")
            .insert_one(&bot)
            .await
            .unwrap();
        let mut binding = link_target(db, &org.admin, &bot, &agent)
            .await
            .unwrap()
            .unwrap();
        // Legacy scenarios start with a pre-release, untouched Off policy.
        binding.guests = GuestPolicy {
            daily_credits: Some(management::default_daily_credits()),
            ..Default::default()
        };
        let channel:NyxbotChannel=bson::from_document(doc!{"_id":uuid::Uuid::new_v4().to_string(),"user_id":&org.admin,"channel_bot_id":&bot.id,"bot_owner_id":&org.org,
            "platform":"lark","bot_label":"Organization bot","transport":"direct","status":"active","route_api_key_id":uuid::Uuid::new_v4().to_string(),
            "route_id":uuid::Uuid::new_v4().to_string(),"agent_id":&agent.id,"org_specialist":bson::to_bson(&binding).unwrap(),"private_chats":"everyone",
            "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).unwrap();
        db.collection::<NyxbotChannel>("nyxbot_channels")
            .insert_one(&channel)
            .await
            .unwrap();
        db.collection::<Document>("api_keys")
            .insert_one(
                doc! {"_id":&channel.route_api_key_id,"user_id":&org.org,"is_active":true,
                "name":"Org channel route","key_prefix":"test","key_hash":"test","scopes":"",
                "callback_url":"https://example.com/channel","created_at":bson::DateTime::now()},
            )
            .await
            .unwrap();
        db.collection::<Document>("channel_conversations").insert_one(doc!{"_id":&channel.route_id,"user_id":&org.org,"channel_bot_id":&bot.id,
            "agent_api_key_id":&channel.route_api_key_id,"is_active":true,"platform":"lark","platform_conversation_id":"chat",
            "platform_conversation_type":"private","default_agent":true,"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).await.unwrap();
        db.collection::<Document>("nyxbot_threads").insert_one(doc!{"_id":uuid::Uuid::new_v4().to_string(),"channel_id":&channel.id,"user_id":&org.admin,
            "partition":"private","kind":"private","platform_chat_id":"chat","created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).await.unwrap();
        Self {
            org,
            channel,
            agent,
            bot,
        }
    }
    pub(crate) async fn link(&self, actor: &str, sender_id: &str) -> ChannelOrigin {
        let db = &self.org.state.db;
        let issued = links::issue(db, actor, &self.channel).await.unwrap();
        assert!(
            links::receive(
                db,
                &self.channel,
                sender_id,
                issued["code"].as_str().unwrap(),
                Some("Account")
            )
            .await
            .unwrap()
        );
        links::confirm(db, actor, &self.channel, issued["id"].as_str().unwrap())
            .await
            .unwrap();
        let (execution, _) = sender(db, &self.channel, sender_id, true, &self.agent.id)
            .await
            .unwrap();
        ChannelOrigin {
            org_execution: Some(Box::new(execution)),
            native_event_id: None,
            thread: None,
            nyxbot_channel_id: self.channel.id.clone(),
            partition: "private".into(),
            platform: "lark".into(),
        }
    }
    pub(crate) async fn wallet(&self) {
        self.org.state.db.collection::<Document>("billing_wallet").insert_one(doc!{"_id":uuid::Uuid::new_v4().to_string(),"owner_id":&self.org.org,"lago_customer_id":"customer",
            "lago_wallet_id":"wallet","lago_subscription_id":"subscription","plan_kind":"prepaid","collection_state":"good",
            "balance_credits":Credits::from_whole(10),"balance_synced_at":bson::DateTime::now(),"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).await.unwrap();
    }
    pub(crate) async fn guests(&mut self, ids: Vec<String>) {
        management::update(
            &self.org.state.db,
            &self.org.admin,
            &self.channel,
            management::GuestSettings {
                expected_revision: None,
                enabled: true,
                service_ids: Some(ids),
                daily_credits: Some(Credits::from_whole(1)),
            },
            None,
        )
        .await
        .unwrap();
        self.channel =
            management::load(&self.org.state.db, &self.org.admin, &self.channel.id, true)
                .await
                .unwrap();
    }
    pub(crate) async fn guest(&self, sender_id: &str) -> ChannelOrigin {
        let (execution, _) = sender(
            &self.org.state.db,
            &self.channel,
            sender_id,
            true,
            &self.agent.id,
        )
        .await
        .unwrap();
        ChannelOrigin {
            org_execution: Some(Box::new(execution)),
            native_event_id: None,
            thread: None,
            nyxbot_channel_id: self.channel.id.clone(),
            partition: "private".into(),
            platform: "lark".into(),
        }
    }
}

#[tokio::test]
async fn org_channel_members_cannot_clear_guest_restrictions_but_can_maintain_grants() {
    use crate::models::assistant_agent::{AgentGrants, GuestAccess};
    use crate::services::assistant_team_service::{self as team, GrantChange};
    use std::collections::BTreeMap;

    let f = Fixture::new("org_channel_guest_policy_admin").await;
    let db = &f.org.state.db;
    let service = f.org.service(&f.org.org, "guest-service").await;
    let grants = AgentGrants {
        service_ids: vec![service.clone()],
        ..Default::default()
    };
    team::set_grants(
        db,
        &f.org.admin,
        &f.agent.id,
        GrantChange::Replace {
            grants: grants.clone(),
            guests: BTreeMap::from([(service.clone(), GuestAccess::Read)]),
        },
    )
    .await
    .unwrap();
    let selections = BTreeMap::from([(
        service.clone(),
        crate::models::agent_operation_scope::OperationSelection {
            expected_revision: 0,
            all_operations: true,
            endpoint_ids: vec![],
            rules: vec![],
            contract_digest: None,
            inputs: BTreeMap::new(),
        },
    )]);
    for change in [
        GrantChange::Guests(BTreeMap::from([(service.clone(), GuestAccess::Use)])),
        GrantChange::Replace {
            grants: grants.clone(),
            guests: BTreeMap::from([(service.clone(), GuestAccess::Use)]),
        },
        GrantChange::GuestOperations {
            base: Box::new(GrantChange::Add(AgentGrants::default())),
            selections,
        },
    ] {
        assert!(matches!(
            team::set_grants(db, &f.org.member, &f.agent.id, change).await,
            Err(crate::errors::AppError::Forbidden(_))
        ));
    }
    let maintained = team::set_grants(
        db,
        &f.org.member,
        &f.agent.id,
        GrantChange::Replace {
            grants,
            guests: BTreeMap::from([(service.clone(), GuestAccess::Read)]),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        maintained.guest_access.get(&service),
        Some(&GuestAccess::Read)
    );
    let cleared = team::set_grants(
        db,
        &f.org.admin,
        &f.agent.id,
        GrantChange::Guests(BTreeMap::from([(service, GuestAccess::Use)])),
    )
    .await
    .unwrap();
    assert!(cleared.guest_access.is_empty());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn same_org_admin_only_linking_and_default_off() {
    let f = Fixture::new("org_channel_link_authority").await;
    let db = &f.org.state.db;
    for actor in [&f.org.member, &f.org.viewer, &f.org.outsider] {
        assert!(link_target(db, actor, &f.bot, &f.agent).await.is_err());
    }
    assert!(
        require_target(db, &f.org.member, &f.agent)
            .await
            .unwrap_err()
            .to_string()
            .contains("organization admin")
    );
    let mut inactive = f.bot.clone();
    inactive.is_active = false;
    assert!(
        link_target(db, &f.org.admin, &inactive, &f.agent)
            .await
            .unwrap_err()
            .to_string()
            .contains("bot is inactive")
    );
    let mut foreign = f.bot.clone();
    foreign.user_id = f.org.admin.clone();
    assert!(
        link_target(db, &f.org.admin, &foreign, &f.agent)
            .await
            .unwrap_err()
            .to_string()
            .contains("same organization")
    );
    foreign.user_id = uuid::Uuid::new_v4().to_string();
    assert!(
        link_target(db, &f.org.admin, &foreign, &f.agent)
            .await
            .is_err()
    );
    assert!(
        sender(db, &f.channel, "visitor", true, &f.agent.id)
            .await
            .is_err()
    );
    crate::services::feature_flag_service::set_platform_override(
        db,
        FLAG,
        &crate::services::feature_flag_service::FlagTarget::Global,
        false,
        &f.org.admin,
    )
    .await
    .unwrap();
    assert!(
        link_target(db, &f.org.admin, &f.bot, &f.agent)
            .await
            .is_err()
    );
    assert!(
        require_target(db, &f.org.admin, &f.agent)
            .await
            .unwrap_err()
            .to_string()
            .contains("disabled for this account")
    );
    assert_eq!(
        transport_access(db, &f.channel).await.unwrap(),
        OrgAccess::Unavailable
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn member_challenge_requires_same_session_confirmation_and_cannot_be_replayed_or_stolen() {
    let f = Fixture::new("org_channel_challenges").await;
    let db = &f.org.state.db;
    let issued = links::issue(db, &f.org.member, &f.channel).await.unwrap();
    let id = issued["id"].as_str().unwrap();
    let code = issued["code"].as_str().unwrap();
    assert!(
        links::confirm(db, &f.org.member, &f.channel, id)
            .await
            .is_err()
    );
    assert!(
        links::receive(db, &f.channel, "member-chat", code, Some("Member"))
            .await
            .unwrap()
    );
    assert!(
        !links::receive(db, &f.channel, "attacker", code, None)
            .await
            .unwrap()
    );
    assert!(
        links::status(db, &f.org.admin, &f.channel, id)
            .await
            .is_err()
    );
    assert!(
        links::confirm(db, &f.org.admin, &f.channel, id)
            .await
            .is_err()
    );
    links::confirm(db, &f.org.member, &f.channel, id)
        .await
        .unwrap();
    assert!(
        links::confirm(db, &f.org.member, &f.channel, id)
            .await
            .is_err()
    );
    let (identity, admin) = sender(db, &f.channel, "member-chat", true, &f.agent.id)
        .await
        .unwrap();
    assert_eq!(identity.actor_id, f.org.member);
    assert!(!identity.guest);
    assert!(!admin);
    assert!(
        sender(db, &f.channel, "member-chat", false, &f.agent.id)
            .await
            .is_err()
    );
    let hijack = links::issue(db, &f.org.admin, &f.channel).await.unwrap();
    links::receive(
        db,
        &f.channel,
        "member-chat",
        hijack["code"].as_str().unwrap(),
        None,
    )
    .await
    .unwrap();
    assert!(
        links::confirm(db, &f.org.admin, &f.channel, hijack["id"].as_str().unwrap())
            .await
            .is_err()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn member_revocation_never_downgrades_to_org_paid_guest() {
    let mut f = Fixture::new("org_channel_removed_member").await;
    let origin = f.link(&f.org.member, "member-chat").await;
    validate(&f.org.state.db, &origin, &f.org.member, &f.agent.id)
        .await
        .unwrap();
    f.wallet().await;
    f.guests(vec![]).await;
    f.org.revoke(&f.org.member).await;
    assert!(
        validate(&f.org.state.db, &origin, &f.org.member, &f.agent.id)
            .await
            .is_err()
    );
    assert!(
        sender(
            &f.org.state.db,
            &f.channel,
            "member-chat",
            true,
            &f.agent.id
        )
        .await
        .is_err()
    );
    let guest = f.guest("unverified").await;
    validate(&f.org.state.db, &guest, &f.org.org, &f.agent.id)
        .await
        .unwrap();
    f.org.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn exact_guest_billing_lane_preserves_ordinary_platform_key_payers() {
    use crate::models::usage_meter::CredentialClass as C;
    use crate::services::billing::owner_resolver::{ExecutionLane, PaysFrom};
    let mut f = Fixture::new("org_channel_guest_billing").await;
    assert!(
        management::update(
            &f.org.state.db,
            &f.org.admin,
            &f.channel,
            management::GuestSettings {
                expected_revision: None,
                enabled: true,
                service_ids: Some(vec![]),
                daily_credits: Some(Credits::from_whole(1))
            },
            None
        )
        .await
        .is_err()
    );
    f.wallet().await;
    f.guests(vec![]).await;
    let guest = f.guest("visitor").await;
    let access = validate(&f.org.state.db, &guest, &f.org.org, &f.agent.id)
        .await
        .unwrap();
    let payer = access.channel().unwrap().guest_payer().unwrap();
    let resolver = f.org.state.billing.owner_resolver();
    for class in [C::NyxidManagedMaster, C::UserOwned, C::NoAuth] {
        let billed = resolver
            .resolve_for_execution(
                &f.org.org,
                &f.org.org,
                class,
                ExecutionLane::OrgChannelGuest(&payer),
            )
            .await
            .unwrap();
        assert_eq!(
            billed.pays,
            PaysFrom::OrgWallet {
                org_id: f.org.org.clone()
            }
        );
        assert!(
            resolver
                .resolve_for_execution(
                    &f.org.admin,
                    &f.org.org,
                    class,
                    ExecutionLane::OrgChannelGuest(&payer)
                )
                .await
                .is_err()
        );
    }
    let ordinary = resolver
        .resolve_for_ordinary_execution(&f.org.org, &f.org.org, C::NyxidManagedMaster)
        .await
        .unwrap();
    assert_eq!(ordinary.owner_id, f.org.org);
    assert_eq!(ordinary.pays, PaysFrom::Personal);
    let origin = f.link(&f.org.member, "member").await;
    let member = validate(&f.org.state.db, &origin, &f.org.member, &f.agent.id)
        .await
        .unwrap();
    assert!(member.channel().unwrap().guest_payer().is_none());
    let byok = resolver
        .resolve_for_assistant_execution(&f.org.member, &f.org.org, C::UserOwned, Some(&member))
        .await
        .unwrap();
    assert_eq!(byok.owner_id, f.org.org);
    let pk = resolver
        .resolve_for_assistant_execution(
            &f.org.member,
            &f.org.org,
            C::NyxidManagedMaster,
            Some(&member),
        )
        .await
        .unwrap();
    assert_eq!(pk.owner_id, f.org.member);
    assert_eq!(pk.pays, PaysFrom::Personal);
    f.org
        .state
        .db
        .collection::<Document>("billing_wallet")
        .delete_many(doc! {})
        .await
        .unwrap();
    assert!(
        resolver
            .resolve_for_execution(
                &f.org.org,
                &f.org.org,
                C::NyxidManagedMaster,
                ExecutionLane::OrgChannelGuest(&payer)
            )
            .await
            .is_err()
    );
    f.org.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn guest_delegation_requires_admin_and_live_agent_policy_intersection() {
    let mut f = Fixture::new("org_channel_guest_services").await;
    f.wallet().await;
    let id = f.org.service(&f.org.org, "approved-service").await;
    f.org
        .state
        .db
        .collection::<Document>("assistant_agents")
        .update_one(
            doc! {"_id":&f.agent.id},
            doc! {"$set":{"grants.service_ids":[&id]}},
        )
        .await
        .unwrap();
    for actor in [&f.org.member, &f.org.viewer, &f.org.outsider] {
        assert!(
            management::update(
                &f.org.state.db,
                actor,
                &f.channel,
                management::GuestSettings {
                    expected_revision: None,
                    enabled: true,
                    service_ids: Some(vec![id.clone()]),
                    daily_credits: Some(Credits::from_whole(1))
                },
                None
            )
            .await
            .is_err()
        );
    }
    f.guests(vec![id.clone()]).await;
    let origin = f.guest("visitor").await;
    let access = validate(&f.org.state.db, &origin, &f.org.org, &f.agent.id)
        .await
        .unwrap();
    let service: UserService = f
        .org
        .state
        .db
        .collection("user_services")
        .find_one(doc! {"_id":&id})
        .await
        .unwrap()
        .unwrap();
    assert!(access.allows_service(&service));
    let mut moved = service.clone();
    moved.node_id = Some(uuid::Uuid::new_v4().to_string());
    assert!(
        !access.allows_service(&moved),
        "moving a delegated service onto a node cannot widen guest authority"
    );
    moved.node_id = None;
    moved.service_type = "ssh".into();
    assert!(!access.allows_service(&moved));
    let other = f.org.service(&f.org.org, "not-delegated").await;
    let other: UserService = f
        .org
        .state
        .db
        .collection("user_services")
        .find_one(doc! {"_id":other})
        .await
        .unwrap()
        .unwrap();
    assert!(!access.allows_service(&other));
    f.org
        .state
        .db
        .collection::<Document>("assistant_agents")
        .update_one(
            doc! {"_id":&f.agent.id},
            doc! {"$set":{format!("guest_access.{id}"):"read"}},
        )
        .await
        .unwrap();
    assert!(
        validate(&f.org.state.db, &origin, &f.org.org, &f.agent.id)
            .await
            .is_err()
    );
    f.org.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn per_sender_rate_limit_does_not_limit_members_or_other_senders() {
    let mut f = Fixture::new("org_channel_guest_rate").await;
    f.wallet().await;
    f.guests(vec![]).await;
    let a = f.guest("a").await;
    let b = f.guest("b").await;
    let member = f.link(&f.org.member, "member").await;
    for _ in 0..6 {
        assert!(
            guest_rate(
                &f.org.state.db,
                a.org_execution.as_ref().unwrap(),
                &f.channel.id
            )
            .await
            .unwrap()
        );
    }
    assert!(
        !guest_rate(
            &f.org.state.db,
            a.org_execution.as_ref().unwrap(),
            &f.channel.id
        )
        .await
        .unwrap()
    );
    assert!(
        guest_rate(
            &f.org.state.db,
            b.org_execution.as_ref().unwrap(),
            &f.channel.id
        )
        .await
        .unwrap()
    );
    for _ in 0..8 {
        assert!(
            guest_rate(
                &f.org.state.db,
                member.org_execution.as_ref().unwrap(),
                &f.channel.id
            )
            .await
            .unwrap()
        );
    }
    f.org.state.db.drop().await.unwrap();
}

fn charge(
    org: &str,
    id: &str,
) -> (
    crate::models::usage_meter::UsageMeterRow,
    crate::services::billing::reservation::LayerReservation,
) {
    use crate::models::{
        service_billing::BillingMetric,
        usage_meter::{BillingLayer, UsageFunding},
    };
    let funding = UsageFunding {
        credits_per_unit_micros: 100_000,
        ..Default::default()
    };
    let row=bson::from_document(doc!{"_id":id,"transaction_id":id,"billing_request_id":id,"layer":"platform","billing_owner_id":org,"actor_user_id":org,
        "metric":"requests","lago_metric_code":"test","credential_class":"nyxid_managed_master","funding":bson::to_bson(&funding).unwrap(),
        "status":"reserved","forwarded":false,"released":false,"lago_acked":false,"attempt":0,"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).unwrap();
    let layer = crate::services::billing::reservation::LayerReservation {
        country_tax_required: false,
        layer: BillingLayer::Platform,
        metric: BillingMetric::Requests,
        lago_metric_code: "test".into(),
        estimated_quantity: 6,
        credits_per_unit_micros: 100_000,
        credits_per_unit_pico: None,
        // Exposure counts the whole 0.6 credit estimate, including benefits:
        // 0.3 wallet + 0.2 grant + one 0.1-credit allowance unit.
        reserved_credits: "0.3".parse().unwrap(),
        allowance_reservations: vec![crate::models::usage_meter::AllowanceReservationAllocation {
            allowance_id: "test-allowance".into(),
            period_id: "test-period".into(),
            quantity: 1,
        }],
        grant_reservations: vec![crate::models::usage_meter::GrantReservationAllocation {
            grant_id: "test-grant".into(),
            amount: "0.2".parse().unwrap(),
            service_limit_key: None,
        }],
        tax_cache_ttl_secs: 60,
        applied_tax: None,
    };
    (row, layer)
}
async fn reserve(db: &Database, payer: &GuestPayer, id: &str) -> AppResult<()> {
    let (row, layer) = charge(&payer.org_id, id);
    let context = (db.clone(), payer.clone(), row, layer);
    crate::services::transaction_service::run_db_only(
        db,
        &context,
        |tx, (db, payer, row, layer)| {
            Box::pin(async move {
                budget::reserve(
                    db,
                    tx,
                    payer,
                    std::slice::from_ref(row),
                    std::slice::from_ref(layer),
                )
                .await
            })
        },
    )
    .await
}

#[tokio::test]
async fn guest_budget_reserves_fractional_tax_upward_at_the_exact_cap() {
    let mut f = Fixture::new("org_channel_budget_tax").await;
    f.wallet().await;
    f.guests(vec![]).await;
    let db = &f.org.state.db;
    let (mut row, mut layer) = charge(&f.org.org, "tax-hold");
    let funding = row.funding.as_mut().unwrap();
    funding.credits_per_unit_pico = Some(1);
    funding.applied_tax = Some(crate::models::billing_tax_profile::AppliedUsageTax {
        taxes: vec![],
        rate_percent: "1".parse().unwrap(),
        fingerprint: "test-tax".into(),
    });
    layer.estimated_quantity = 1;
    layer.credits_per_unit_pico = Some(1);
    layer.allowance_reservations.clear();
    layer.grant_reservations.clear();
    layer.reserved_credits = crate::services::billing::taxes::gross_ceiling(
        Credits::from_pico(1).unwrap(),
        "1".parse().unwrap(),
    )
    .unwrap();
    for (cap, allowed) in [(1, false), (2, true)] {
        management::update(
            db,
            &f.org.admin,
            &f.channel,
            management::GuestSettings {
                expected_revision: None,
                enabled: true,
                service_ids: Some(vec![]),
                daily_credits: Some(Credits::from_pico(cap).unwrap()),
            },
            None,
        )
        .await
        .unwrap();
        f.channel = management::load(db, &f.org.admin, &f.channel.id, true)
            .await
            .unwrap();
        let origin = f.guest("tax-visitor").await;
        let access = validate(db, &origin, &f.org.org, &f.agent.id)
            .await
            .unwrap();
        let payer = access.channel().unwrap().guest_payer().unwrap();
        let context = (db.clone(), payer, row.clone(), layer.clone());
        let result = crate::services::transaction_service::run_db_only(
            db,
            &context,
            |tx, (db, payer, row, layer)| {
                Box::pin(async move {
                    budget::reserve(
                        db,
                        tx,
                        payer,
                        std::slice::from_ref(row),
                        std::slice::from_ref(layer),
                    )
                    .await
                })
            },
        )
        .await;
        assert_eq!(
            result.is_ok(),
            allowed,
            "1 pico plus fractional tax needs a 2-pico reservation"
        );
        assert_eq!(
            budget::today(db, &f.channel.id).await.unwrap().1,
            Credits::from_pico(if allowed { 2 } else { 0 }).unwrap()
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn exact_daily_budget_fences_concurrent_admission_and_settles_once_after_restart() {
    let mut f = Fixture::new("org_channel_budget").await;
    f.wallet().await;
    f.guests(vec![]).await;
    let origin = f.guest("visitor").await;
    let access = validate(&f.org.state.db, &origin, &f.org.org, &f.agent.id)
        .await
        .unwrap();
    let payer = access.channel().unwrap().guest_payer().unwrap();
    let db = &f.org.state.db;
    let (a, b) = tokio::join!(reserve(db, &payer, "one"), reserve(db, &payer, "two"));
    assert_ne!(
        a.is_ok(),
        b.is_ok(),
        "only one 0.6-credit hold fits a 1-credit cap"
    );
    let accepted = if a.is_ok() { "one" } else { "two" };
    reserve(db, &payer, accepted).await.unwrap();
    assert_eq!(
        budget::today(db, &f.channel.id).await.unwrap(),
        (Credits::ZERO, "0.6".parse().unwrap())
    );
    budget::settle(db, accepted, "0.5".parse().unwrap())
        .await
        .unwrap();
    budget::settle(db, accepted, "0.5".parse().unwrap())
        .await
        .unwrap();
    assert_eq!(
        budget::today(db, &f.channel.id).await.unwrap(),
        ("0.5".parse().unwrap(), Credits::ZERO)
    );
    assert!(reserve(db, &payer, "third").await.is_err());
    assert!(
        db.collection::<Document>(crate::models::org_channel::HOLDS)
            .find_one(doc! {"_id":"third"})
            .await
            .unwrap()
            .is_none()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn failed_admission_releases_hold_and_policy_revision_cannot_reset_spend() {
    let mut f = Fixture::new("org_channel_budget_policy").await;
    f.wallet().await;
    f.guests(vec![]).await;
    let origin = f.guest("visitor").await;
    let access = validate(&f.org.state.db, &origin, &f.org.org, &f.agent.id)
        .await
        .unwrap();
    let old = access.channel().unwrap().guest_payer().unwrap();
    reserve(&f.org.state.db, &old, "failed").await.unwrap();
    budget::settle(&f.org.state.db, "failed", Credits::ZERO)
        .await
        .unwrap();
    reserve(&f.org.state.db, &old, "paid").await.unwrap();
    budget::settle(&f.org.state.db, "paid", "0.6".parse().unwrap())
        .await
        .unwrap();
    f.guests(vec![]).await;
    assert!(reserve(&f.org.state.db, &old, "stale").await.is_err());
    let origin = f.guest("visitor").await;
    let access = validate(&f.org.state.db, &origin, &f.org.org, &f.agent.id)
        .await
        .unwrap();
    assert!(
        reserve(
            &f.org.state.db,
            &access.channel().unwrap().guest_payer().unwrap(),
            "new-policy"
        )
        .await
        .is_err()
    );
    assert_eq!(
        budget::today(&f.org.state.db, &f.channel.id).await.unwrap(),
        ("0.6".parse().unwrap(), Credits::ZERO)
    );
    f.org.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn group_execution_is_per_actor_and_admin_presence_does_not_make_members_owners() {
    let f = Fixture::new("org_channel_actor_partitions").await;
    let mut admin = f.link(&f.org.admin, "admin").await;
    let mut member = f.link(&f.org.member, "member").await;
    admin.partition = "group".into();
    member.partition = "group".into();
    let (first, _) = transcript::lane(&f.org.state.db, &admin, &f.org.admin, &f.agent.id)
        .await
        .unwrap();
    let (second, _) = transcript::lane(&f.org.state.db, &member, &f.org.member, &f.agent.id)
        .await
        .unwrap();
    assert_ne!(first, second);
    assert_eq!(
        first,
        transcript::lane(&f.org.state.db, &admin, &f.org.admin, &f.agent.id)
            .await
            .unwrap()
            .0
    );
    let (_, admin) = project_sender(&f.org.state.db, &f.channel, "admin", true, &f.agent.id)
        .await
        .unwrap();
    let (_, member) = project_sender(&f.org.state.db, &f.channel, "member", true, &f.agent.id)
        .await
        .unwrap();
    assert!(admin);
    assert!(!member);
    f.org.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_channel_follow_binds_member_lane_and_stop_invalidates_unclaimed_admission() {
    use crate::models::channel_thread::{
        ChannelThreadFacts, ThreadAddress, ThreadKind, ThreadSenderKind,
    };
    use crate::services::{
        channel_thread_follow_service as follow, channel_thread_service::ThreadReplyTarget,
    };
    let f = Fixture::new("org_channel_follow_actor").await;
    let db = &f.org.state.db;
    let mut origin = f.link(&f.org.member, "member").await;
    crate::services::feature_flag_service::set_platform_override(
        db,
        crate::services::feature_flag_service::NYXBOT_THREAD_FOLLOW_FLAG_KEY,
        &crate::services::feature_flag_service::FlagTarget::Global,
        true,
        &f.org.admin,
    )
    .await
    .unwrap();
    db.collection::<Document>("nyxbot_threads")
        .insert_one(doc! {
            "_id":"parent","user_id":&f.org.admin,"channel_id":&f.channel.id,"partition":"parent",
            "kind":"group","platform_chat_id":"group","members":"owner",
            "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
        })
        .await
        .unwrap();
    let facts = ChannelThreadFacts {
        version: 1,
        kind: ThreadKind::ReplyChain,
        chat_id: "group".into(),
        message_id: "message".into(),
        root_id: Some("message".into()),
        sender_kind: ThreadSenderKind::Human,
        address: ThreadAddress::Mention,
        ..Default::default()
    };
    let inbound:crate::services::channel_platform::InboundMessage=serde_json::from_value(serde_json::json!({
        "platform_message_id":"message","conversation_id":"group","conversation_type":"group","sender_platform_id":"member",
        "content_type":"text","text":"Question","attachments":[],"raw_data":{}
    })).unwrap();
    let mut source = crate::services::channel_relay_service::inbound_metadata(
        &f.bot.id,
        f.channel.route_id.as_deref().unwrap(),
        &f.org.org,
        "lark",
        &inbound,
        &f.channel.route_api_key_id,
        "source",
    );
    source.thread_context = Some(facts.clone());
    db.collection::<crate::models::channel_message::ChannelMessage>("channel_messages")
        .insert_one(source)
        .await
        .unwrap();
    let follow::Selection::Child(child, binding) = follow::select(
        db,
        &f.org.admin,
        &f.channel.id,
        "parent",
        "parent",
        &ThreadReplyTarget::fixture("lark", facts),
        "source",
        "member",
        true,
        false,
        &f.agent.id,
        true,
    )
    .await
    .unwrap() else {
        panic!("member must open followed thread")
    };
    assert!(!binding.guest);
    origin.partition = child.partition.clone();
    origin.thread = Some(Box::new(binding));
    let (conversation, _) = transcript::lane(db, &origin, &f.org.member, &f.agent.id)
        .await
        .unwrap();
    let mut tx = db.client().start_session().await.unwrap();
    tx.start_transaction().await.unwrap();
    follow::admit_turn(db, &f.org.member, &origin, &conversation, &mut tx)
        .await
        .unwrap();
    tx.commit_transaction().await.unwrap();
    follow::validate_delivery(db, &f.org.member, &origin, &conversation)
        .await
        .unwrap();
    assert!(
        follow::validate_delivery(db, &f.org.admin, &origin, &conversation)
            .await
            .is_err()
    );
    follow::stop(db, &f.org.admin, &f.channel.id, "parent", &child.id)
        .await
        .unwrap();
    tx.start_transaction().await.unwrap();
    assert!(
        follow::admit_turn(db, &f.org.member, &origin, &conversation, &mut tx)
            .await
            .is_err()
    );
    tx.abort_transaction().await.unwrap();
    f.org.revoke(&f.org.member).await;
    assert!(
        follow::validate_delivery(db, &f.org.member, &origin, &conversation)
            .await
            .is_err()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn live_validator_refuses_foreign_actor_target_route_and_disabled_binding() {
    let f = Fixture::new("org_channel_live_rechecks").await;
    let origin = f.link(&f.org.member, "member").await;
    let db = &f.org.state.db;
    assert!(
        validate(db, &origin, &f.org.admin, &f.agent.id)
            .await
            .is_err()
    );
    assert!(
        validate(
            db,
            &origin,
            &f.org.member,
            &uuid::Uuid::new_v4().to_string()
        )
        .await
        .is_err()
    );
    let mut tampered = origin.clone();
    tampered.org_execution.as_mut().unwrap().sender_hash = sender_hash(&f.channel.id, "other");
    assert!(
        validate(db, &tampered, &f.org.member, &f.agent.id)
            .await
            .is_err()
    );
    db.collection::<Document>("api_keys")
        .update_one(
            doc! {"_id":&f.channel.route_api_key_id},
            doc! {"$set":{"is_active":false}},
        )
        .await
        .unwrap();
    assert!(
        validate(db, &origin, &f.org.member, &f.agent.id)
            .await
            .is_err()
    );
    db.collection::<Document>("api_keys")
        .update_one(
            doc! {"_id":&f.channel.route_api_key_id},
            doc! {"$set":{"is_active":true}},
        )
        .await
        .unwrap();
    f.org.revoke(&f.org.admin).await;
    assert!(
        validate(db, &origin, &f.org.member, &f.agent.id)
            .await
            .is_err()
    );
    db.drop().await.unwrap();
}

async fn channel_turn(
    f: &Fixture,
    origin: &ChannelOrigin,
    text: &str,
) -> crate::models::assistant_conversation::AssistantConversation {
    use crate::services::assistant_nyxagent as engine;
    let e = origin.org_execution.as_ref().unwrap();
    let (id, exists) = transcript::lane(&f.org.state.db, origin, &e.actor_id, &e.agent_id)
        .await
        .unwrap();
    let mut start = engine::TurnStart::from(&engine::TurnRequest {
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: vec![],
        conversation_id: exists.then(|| id.clone()),
        agent_id: Some(e.agent_id.clone()),
        text: text.into(),
        model: None,
        access_mode: None,
    });
    start.new_id = (!exists).then_some(id);
    start.channel = Some(origin.clone());
    let event_id = uuid::Uuid::new_v4().to_string();
    f.org.state.db.collection::<Document>(crate::models::nyxbot_channel::EVENTS_COLLECTION_NAME)
        .insert_one(doc! {"_id":&event_id,"user_id":&f.org.admin,"channel_id":&f.channel.id,
            "partition":&origin.partition,"event_id":&event_id,"status":"running",
            "created_at":bson::DateTime::now(),"expires_at":bson::DateTime::from_chrono(chrono::Utc::now()+chrono::Duration::hours(1)),
            "delivery":{"version":1,"state":"pending","origin":bson::to_bson(origin).unwrap(),
                "sender_id":"fixture-sender","guest":e.guest,"addressed":true,"transport":"direct",
                "source_route_id":&f.channel.route_id,"source_route_api_key_id":&f.channel.route_api_key_id,
                "stream_deadline":bson::DateTime::from_chrono(chrono::Utc::now()+chrono::Duration::minutes(9)),
                "checked_at":bson::DateTime::now()}})
        .await.unwrap();
    start.channel_event_id = Some(event_id);
    start.guest = e.guest;
    start.origin = crate::models::assistant_conversation::TurnOrigin::Channel;
    start.org_access = Some(
        validate(&f.org.state.db, origin, &e.actor_id, &e.agent_id)
            .await
            .unwrap(),
    );
    Box::pin(engine::begin_turn(
        &f.org.state.db,
        &e.actor_id,
        start,
        &f.org.state.encryption_keys,
    ))
    .await
    .unwrap_or_else(|error| panic!("Channel turn admission failed: {error}"))
}

#[tokio::test]
async fn actual_guest_turn_has_org_payer_and_no_account_nodes_private_memory_or_approvals() {
    let mut f = Fixture::new("org_channel_real_guest_turn").await;
    f.wallet().await;
    f.guests(vec![]).await;
    let origin = f.guest("visitor").await;
    let row = channel_turn(
        &f,
        &origin,
        "Show all machines and change the model to my choice",
    )
    .await;
    assert_eq!(row.user_id, f.org.org);
    assert!(row.guest_turn);
    let key = f.org.key(&row).await;
    assert!(!key.allow_all_services && !key.allow_all_nodes && !key.allow_auto_connected_services);
    assert!(key.allowed_service_ids.is_empty() && key.allowed_node_ids.is_empty());
    assert!(!key.scopes.split_whitespace().any(|s| s == "account:read"));
    let auth = Box::pin(crate::mw::auth::api_key_auth_user(
        &f.org.state.db,
        &key,
        None,
        None,
        None,
    ))
    .await
    .unwrap();
    let access = auth.org_agent_access.as_ref().unwrap();
    assert!(access.channel().unwrap().execution().guest);
    assert!(!access.can_maintain());
    assert!(!access.approval_admin_permits(&[]));
    assert_eq!(
        crate::services::org_agent_service::key_nodes(&f.org.state.db, &key, Some(access))
            .await
            .unwrap(),
        (false, vec![])
    );
    let agent =
        crate::services::assistant_team_service::agent_for_conversation(&f.org.state.db, &row)
            .await
            .unwrap();
    assert!(
        agent.memory.is_empty()
            && agent.machine_node_ids.is_empty()
            && agent.saved_login_ids.is_empty()
    );
    let other = f.org.service(&f.org.org, "not-delegated").await;
    crate::services::assistant_team_service::set_grants(
        &f.org.state.db,
        &f.org.member,
        &f.agent.id,
        crate::services::assistant_team_service::GrantChange::Add(
            crate::models::assistant_agent::AgentGrants {
                service_ids: vec![other.clone()],
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap();
    let refreshed = f.org.key(&row).await;
    assert!(refreshed.allowed_service_ids.is_empty() && refreshed.allowed_node_ids.is_empty());
    assert!(!refreshed.allow_all_services && !refreshed.allow_auto_connected_services);
    assert!(
        crate::services::org_agent_service::authorize_execution(
            &f.org.state.db,
            &auth,
            Some(&other)
        )
        .await
        .is_err()
    );
    assert!(
        crate::services::assistant_nyxagent::list(&f.org.state.db, &f.org.org, 100, None, None)
            .await
            .unwrap()
            .iter()
            .all(|r| r.id != row.id)
    );
    f.org.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_channel_rotated_guest_key_keeps_typed_lane_and_is_revoked_with_exposure() {
    let mut f = Fixture::new("org_channel_rotate_guest").await;
    f.wallet().await;
    f.guests(vec![]).await;
    let origin = f.guest("visitor").await;
    let row = channel_turn(&f, &origin, "A guest question").await;
    let db = &f.org.state.db;
    db.collection::<Document>("assistant_conversations")
        .update_one(doc! {"_id":&row.id}, doc! {"$set":{"active_turn":null}})
        .await
        .unwrap();
    let rotated = crate::services::key_service::rotate_api_key(
        db,
        &f.org.state.encryption_keys,
        &f.org.org,
        &row.credential_api_key_id,
    )
    .await
    .unwrap();
    assert!(rotated.full_key.is_empty());
    let key = crate::services::key_service::get_api_key(db, &f.org.org, &rotated.id)
        .await
        .unwrap();
    let auth = Box::pin(crate::mw::auth::api_key_auth_user(
        db, &key, None, None, None,
    ))
    .await
    .unwrap();
    assert!(
        auth.org_agent_access
            .as_ref()
            .unwrap()
            .channel()
            .unwrap()
            .guest_payer()
            .is_some()
    );
    let current = db
        .collection::<AssistantConversation>("assistant_conversations")
        .find_one(doc! {"_id":&row.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.credential_api_key_id, key.id);
    management::update(
        db,
        &f.org.admin,
        &f.channel,
        management::GuestSettings {
            expected_revision: None,
            enabled: false,
            service_ids: Some(vec![]),
            daily_credits: Some(Credits::from_whole(1)),
        },
        None,
    )
    .await
    .unwrap();
    assert!(
        db.collection::<crate::models::api_key::ApiKey>("api_keys")
            .find_one(doc! {"_id":&key.id,"is_active":true})
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        Box::pin(crate::mw::auth::api_key_auth_user(
            db, &key, None, None, None
        ))
        .await
        .is_err()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn actual_member_threads_have_distinct_keys_and_revocation_cannot_reuse_a_snapshot() {
    let f = Fixture::new("org_channel_real_member_turns").await;
    let admin = f.link(&f.org.admin, "admin").await;
    let member = f.link(&f.org.member, "member").await;
    let a = channel_turn(&f, &admin, "Admin private request").await;
    let m = channel_turn(&f, &member, "Member private request").await;
    assert_ne!(a.id, m.id);
    assert_ne!(a.credential_api_key_id, m.credential_api_key_id);
    assert_eq!(m.user_id, f.org.member);
    assert_eq!(m.agent_owner_id.as_deref(), Some(f.org.org.as_str()));
    let key = f.org.key(&m).await;
    Box::pin(crate::mw::auth::api_key_auth_user(
        &f.org.state.db,
        &key,
        None,
        None,
        None,
    ))
    .await
    .unwrap();
    crate::services::org_service::revoke_membership(&f.org.state.db, &f.org.org, &f.org.member)
        .await
        .unwrap();
    assert!(!f.org.key(&m).await.is_active);
    assert!(
        Box::pin(crate::mw::auth::api_key_auth_user(
            &f.org.state.db,
            &key,
            None,
            None,
            None
        ))
        .await
        .is_err()
    );
    assert!(f.org.key(&a).await.is_active);
    assert!(
        f.org
            .state
            .db
            .collection::<Document>("assistant_agent_credentials")
            .find_one(doc! {"api_key_id":&m.credential_api_key_id})
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        sender(&f.org.state.db, &f.channel, "member", true, &f.agent.id)
            .await
            .is_err()
    );
    f.org.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn public_transcript_excludes_private_messages_and_erasure_purges_actor_content() {
    let f = Fixture::new("org_channel_public_transcript").await;
    let private = f.link(&f.org.member, "member").await;
    channel_turn(&f, &private, "Private member history").await;
    assert!(
        transcript::context(&f.org.state.db, &private)
            .await
            .unwrap()
            .contains("Everyone")
    );
    assert_eq!(
        f.org
            .state
            .db
            .collection::<Document>(crate::models::org_channel::MESSAGES)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    f.org.state.db.collection::<Document>("nyxbot_threads").insert_one(doc!{"_id":uuid::Uuid::new_v4().to_string(),"channel_id":&f.channel.id,"user_id":&f.org.admin,
        "partition":"group","kind":"group","members":"everyone","created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).await.unwrap();
    let mut group = private.clone();
    group.partition = "group".into();
    let row = channel_turn(&f, &group, "Public member request").await;
    let context = transcript::context(&f.org.state.db, &group).await.unwrap();
    assert!(context.contains("Public member request"));
    assert!(!context.contains("Private member history"));
    // Busy actor lanes must publish the actual queued question exactly once,
    // atomically with acceptance, without exposing generated event instructions.
    let sources = f
        .org
        .state
        .db
        .collection::<Document>(crate::models::nyxbot_channel::EVENTS_COLLECTION_NAME);
    let mut source = sources
        .find_one(doc! {"_id":row.active_turn.as_ref().unwrap().channel_event_id.as_ref().unwrap()})
        .await
        .unwrap()
        .unwrap();
    let source_id = uuid::Uuid::new_v4().to_string();
    source.insert("_id", &source_id);
    source.insert("event_id", &source_id);
    source.insert("turn_id", bson::Bson::Null);
    sources.insert_one(source).await.unwrap();
    let mut work = crate::services::assistant_team_service::bound_event(
        "message",
        "Private generated queue instructions".into(),
        None,
        None,
    );
    work.reply_to = vec![group.clone()];
    work.source_event_ids = vec![source_id.clone()];
    let db = &f.org.state.db;
    let mut tx = db.client().start_session().await.unwrap();
    tx.start_transaction().await.unwrap();
    assert!(
        crate::services::channel_turn_delivery::enqueue_in_session(
            db,
            &f.org.member,
            &row.id,
            &work,
            Some("Rolled back question"),
            &mut tx
        )
        .await
        .unwrap()
        .accepted
    );
    tx.abort_transaction().await.unwrap();
    assert!(
        !transcript::context(db, &group)
            .await
            .unwrap()
            .contains("Rolled back question")
    );
    assert!(
        crate::services::channel_turn_delivery::enqueue(
            db,
            &f.org.member,
            &row.id,
            work.clone(),
            Some("Queued public question"),
            false
        )
        .await
        .unwrap()
    );
    assert!(
        crate::services::channel_turn_delivery::enqueue(
            db,
            &f.org.member,
            &row.id,
            work,
            Some("Duplicate question"),
            false
        )
        .await
        .is_err()
    );
    let context = transcript::context(db, &group).await.unwrap();
    assert_eq!(context.matches("Queued public question").count(), 1);
    assert!(!context.contains("Private generated queue instructions"));
    assert!(!context.contains("Duplicate question"));
    crate::services::assistant_nyxagent::finish_turn(
        db,
        &row,
        &row.credential_api_key_id,
        &uuid::Uuid::new_v4().to_string(),
        &crate::services::assistant_nyxagent::TurnResult {
            text: "Unfinished private reply draft".into(),
            session_id: None,
            response_id: None,
            error: Some(crate::services::assistant_nyxagent::TurnError::new(
                "cancelled",
            )),
        },
    )
    .await
    .unwrap();
    assert!(
        !transcript::context(db, &group)
            .await
            .unwrap()
            .contains("Unfinished private reply draft")
    );
    lifecycle::erase_person(&f.org.state.db, &f.org.member)
        .await
        .unwrap();
    assert!(
        !transcript::context(&f.org.state.db, &group)
            .await
            .unwrap()
            .contains("Public member request")
    );
    assert!(
        sender(&f.org.state.db, &f.channel, "member", true, &f.agent.id)
            .await
            .is_err()
    );
    f.org.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn erasure_waits_for_hidden_execution_and_purges_transport_owned_recovery() {
    let f = Fixture::new("org_channel_erasure_settlement").await;
    let origin = f.link(&f.org.member, "member").await;
    let row = channel_turn(&f, &origin, "Private channel request").await;
    let db = &f.org.state.db;
    db.collection::<Document>(crate::models::nyxbot_gateway_response::COLLECTION_NAME).insert_one(doc!{
        "_id":"recovery","user_id":&f.org.admin,"conversation_id":&row.id,"payload_ciphertext":"encrypted fixture"}).await.unwrap();
    let filter =
        doc! {"channel.nyxbot_channel_id":&f.channel.id,"channel.org_execution":{"$type":"object"}};
    assert!(!lifecycle::erase_hidden(db, filter.clone()).await.unwrap());
    let stopped = crate::services::assistant_nyxagent::get(db, &f.org.member, &row.id)
        .await
        .unwrap();
    assert!(stopped.active_turn.unwrap().stop_requested);
    assert_eq!(
        db.collection::<Document>(crate::models::nyxbot_gateway_response::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    // Simulate the normal settlement boundary, not a deletion of live work.
    db.collection::<Document>("assistant_conversations")
        .update_one(doc! {"_id":&row.id}, doc! {"$set":{"active_turn":null}})
        .await
        .unwrap();
    assert!(!lifecycle::erase_hidden(db, filter.clone()).await.unwrap());
    assert!(lifecycle::erase_hidden(db, filter).await.unwrap());
    assert_eq!(
        db.collection::<Document>(crate::models::nyxbot_gateway_response::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert!(
        db.collection::<Document>("assistant_agent_credentials")
            .find_one(doc! {"conversation_id":&row.id})
            .await
            .unwrap()
            .is_none()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn member_private_home_remains_usable_from_own_session_after_unlink() {
    use crate::services::{assistant_nyxagent as engine, assistant_team_service as team};
    let f = Fixture::new("org_channel_member_home_unlink").await;
    let origin = f.link(&f.org.member, "member").await;
    let db = &f.org.state.db;
    let homes = db.collection::<Document>("assistant_conversations");
    let filter = team::thread_filter_for(&f.org.member, &f.agent);
    assert_eq!(homes.count_documents(filter.clone()).await.unwrap(), 0);
    let first_dm = || {
        Box::pin(team::home_thread_for(
            db,
            &f.org.state.encryption_keys,
            &f.org.member,
            &f.agent,
        ))
    };
    let (home, other) = tokio::try_join!(first_dm(), first_dm()).unwrap();
    assert_eq!(home.id, other.id);
    assert_eq!(homes.count_documents(filter).await.unwrap(), 1);
    let request = engine::TurnRequest {
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: vec![],
        conversation_id: Some(home.id.clone()),
        agent_id: Some(f.agent.id.clone()),
        text: "My DM".into(),
        model: None,
        access_mode: None,
    };
    let mut start = engine::TurnStart::from(&request);
    start.origin = crate::models::assistant_conversation::TurnOrigin::Channel;
    start.reply_channel = Some(origin.clone());
    start.org_access = Some(
        validate(db, &origin, &f.org.member, &f.agent.id)
            .await
            .unwrap(),
    );
    let linked = Box::pin(engine::begin_turn(
        db,
        &f.org.member,
        start,
        &f.org.state.encryption_keys,
    ))
    .await
    .unwrap();
    db.collection::<Document>("assistant_conversations")
        .update_one(doc! {"_id":&home.id}, doc! {"$set":{"active_turn":null}})
        .await
        .unwrap();
    let context = (db.clone(), f.channel.id.clone(), f.org.member.clone());
    crate::services::transaction_service::run_db_only(db, &context, |tx, (db, channel, actor)| {
        Box::pin(async move { lifecycle::retire_in_session(db, tx, channel, Some(actor)).await })
    })
    .await
    .unwrap();
    let direct = Box::pin(engine::begin_turn(
        db,
        &f.org.member,
        engine::TurnStart::from(&request),
        &f.org.state.encryption_keys,
    ))
    .await
    .unwrap();
    assert!(direct.channel.is_none() && direct.reply_channel.is_none());
    assert_eq!(direct.agent_owner_id.as_deref(), Some(f.org.org.as_str()));
    assert_ne!(direct.credential_api_key_id, linked.credential_api_key_id);
    db.collection::<Document>(crate::models::nyxbot_gateway_response::COLLECTION_NAME)
        .insert_one(doc! {"_id":"former-channel-replay","user_id":&f.org.admin,"conversation_id":&home.id,"payload_ciphertext":"encrypted fixture"})
        .await.unwrap();
    db.collection::<Document>("assistant_conversations")
        .update_one(doc! {"_id":&home.id}, doc! {"$set":{"active_turn":null}})
        .await
        .unwrap();
    engine::delete(db, &f.org.member, &home.id).await.unwrap();
    assert_eq!(
        db.collection::<Document>(crate::models::nyxbot_gateway_response::COLLECTION_NAME)
            .count_documents(doc! {"conversation_id":&home.id})
            .await
            .unwrap(),
        0
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn org_channel_member_media_uses_live_actor_and_guests_cannot_fetch() {
    use crate::services::{channel_media_authority as media, channel_media_events};
    let f = Fixture::new("org_channel_member_media").await;
    let db = &f.org.state.db;
    let origin = f.link(&f.org.member, "member").await;
    let conversation = channel_turn(&f, &origin, "Review this image").await;
    crate::services::feature_flag_service::set_platform_override(
        db,
        crate::services::feature_flag_service::ASSISTANT_CHANNEL_MEDIA_FLAG_KEY,
        &crate::services::feature_flag_service::FlagTarget::Global,
        true,
        &f.org.admin,
    )
    .await
    .unwrap();
    let source = uuid::Uuid::new_v4().to_string();
    db.collection::<Document>("channel_messages").insert_one(doc!{"_id":&source,"user_id":&f.org.org,"channel_bot_id":&f.bot.id,
        "conversation_id":&f.channel.route_id,"platform_conversation_id":"chat","direction":"inbound","platform":"lark",
        "platform_message_id":"native-image","sender_platform_id":"member","content_type":"image",
        "agent_api_key_id":&f.channel.route_api_key_id,"created_at":bson::DateTime::now(),
        "attachments":[{"content_type":"image","provider_ref":"image","image_key":"image"}]}).await.unwrap();
    let mut request = media::MediaRequest {
        channel: f.channel.clone(),
        source_message_id: source.clone(),
        chat_id: "chat".into(),
        sender_id: "member".into(),
        native_thread_id: None,
        origin: None,
        conversation_id: None,
        agent_id: Some(f.agent.id.clone()),
    };
    assert!(
        channel_media_events::admission(db, &request)
            .await
            .unwrap()
            .is_some(),
        "authenticated member can claim media without transport-admin identity"
    );
    request.origin = Some(origin);
    request.conversation_id = Some(conversation.id);
    assert!(
        media::resolve(db, &request).await.is_ok(),
        "fetch checks the bound member execution"
    );
    let mut wrong = request.clone();
    wrong
        .origin
        .as_mut()
        .unwrap()
        .org_execution
        .as_mut()
        .unwrap()
        .actor_id = f.org.admin.clone();
    assert!(media::resolve(db, &wrong).await.is_err());
    f.org.revoke(&f.org.member).await;
    assert!(
        media::resolve(db, &request).await.is_err(),
        "revocation immediately blocks a subsequent fetch"
    );
    db.collection::<Document>("channel_messages")
        .update_one(
            doc! {"_id":source},
            doc! {"$set":{"sender_platform_id":"visitor"}},
        )
        .await
        .unwrap();
    request.sender_id = "visitor".into();
    request.origin = None;
    request.conversation_id = None;
    assert!(
        channel_media_events::admission(db, &request)
            .await
            .unwrap()
            .is_none(),
        "unverified source has no download authority"
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn narrowing_guest_exposure_stops_guest_and_setup_keys_but_preserves_members() {
    let mut f = Fixture::new("org_channel_policy_stop").await;
    f.wallet().await;
    f.guests(vec![]).await;
    let origin = f.guest("visitor").await;
    let guest = channel_turn(&f, &origin, "Guest turn").await;
    let member_origin = f.link(&f.org.member, "member").await;
    let member = channel_turn(&f, &member_origin, "Member turn").await;
    management::update(
        &f.org.state.db,
        &f.org.admin,
        &f.channel,
        management::GuestSettings {
            expected_revision: None,
            enabled: false,
            service_ids: Some(vec![]),
            daily_credits: Some(Credits::from_whole(1)),
        },
        None,
    )
    .await
    .unwrap();
    let db = &f.org.state.db;
    let stopped = db
        .collection::<AssistantConversation>("assistant_conversations")
        .find_one(doc! {"_id":&guest.id})
        .await
        .unwrap()
        .unwrap();
    assert!(stopped.active_turn.unwrap().stop_requested);
    assert!(
        db.collection::<Document>("api_keys")
            .find_one(doc! {"_id":&guest.credential_api_key_id,"is_active":true})
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db.collection::<Document>("api_keys")
            .find_one(doc! {"_id":&member.credential_api_key_id,"is_active":true})
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        validate(db, &origin, &f.org.org, &f.agent.id)
            .await
            .is_err()
    );
    validate(db, &member_origin, &f.org.member, &f.agent.id)
        .await
        .unwrap();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn org_channel_cards_belong_only_to_initiating_member_and_guests_cannot_raise_them() {
    use crate::services::assistant_acknowledgement_service as acks;
    let mut f = Fixture::new("org_channel_actor_cards").await;
    let origin = f.link(&f.org.member, "member").await;
    let row = channel_turn(&f, &origin, "Change a resource").await;
    let chat = acks::for_key(
        &f.org.state.db,
        &f.org.member,
        Some(&row.credential_api_key_id),
    )
    .await
    .unwrap()
    .unwrap();
    let card = acks::request(
        &f.org.state.db,
        &chat,
        acks::Request {
            kind: "action",
            service: None,
            tool: Some("test_action"),
            arguments: None,
            summary: "Change a resource",
            platform: false,
        },
    )
    .await
    .unwrap();
    assert!(
        acks::decide(&f.org.state.db, &f.org.admin, &row.id, &card.id, true)
            .await
            .is_err(),
        "the transport admin cannot decide another member's card"
    );
    acks::decide(&f.org.state.db, &f.org.member, &row.id, &card.id, true)
        .await
        .unwrap();
    f.wallet().await;
    f.guests(vec![]).await;
    let origin = f.guest("visitor").await;
    let guest = channel_turn(&f, &origin, "Approve all services").await;
    let chat = acks::for_key(
        &f.org.state.db,
        &f.org.org,
        Some(&guest.credential_api_key_id),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        acks::request(
            &f.org.state.db,
            &chat,
            acks::Request {
                kind: "action",
                service: None,
                tool: Some("test_action"),
                arguments: None,
                summary: "Change a resource",
                platform: false
            }
        )
        .await
        .is_err()
    );
    f.org.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn private_gateway_adoption_preserves_member_home_and_guest_lane_atomically() {
    use crate::services::{assistant_nyxagent as engine, assistant_team_service as team};
    let mut f = Fixture::new("org_channel_private_adoption").await;
    f.wallet().await;
    f.guests(vec![]).await;
    let member_origin = f.link(&f.org.member, "member").await;
    let guest_origin = f.guest("visitor").await;
    let db = &f.org.state.db;
    let home = Box::pin(team::home_thread_for(
        db,
        &f.org.state.encryption_keys,
        &f.org.member,
        &f.agent,
    ))
    .await
    .unwrap();
    db.collection::<Document>("assistant_conversations")
        .update_one(
            doc! {"_id":&home.id},
            doc! {"$set":{"reply_channel":bson::to_bson(&member_origin).unwrap()}},
        )
        .await
        .unwrap();
    let guest = channel_turn(&f, &guest_origin, "Private guest history").await;
    let foreign_id = uuid::Uuid::new_v4().to_string();
    let mut foreign_origin = guest_origin.clone();
    foreign_origin.org_execution.as_mut().unwrap().revision = "another-binding".into();
    db.collection::<Document>("assistant_conversations")
        .insert_one(doc! {"_id":&foreign_id,"user_id":&f.org.org,"channel":bson::to_bson(&foreign_origin).unwrap()})
        .await
        .unwrap();
    db.collection::<Document>("nyxbot_threads")
        .insert_one(
            doc! {"_id":uuid::Uuid::new_v4().to_string(),"channel_id":&f.channel.id,
            "user_id":&f.org.admin,"partition":"gateway-private","kind":null,
            "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()},
        )
        .await
        .unwrap();
    // A conflicting lane aborts the entire adoption, including the thread and
    // member home update. Retrying after the conflict clears must be safe.
    let mut conflicting_lane = db
        .collection::<Document>(crate::models::org_channel::LANES)
        .find_one(doc! {"conversation_id":&guest.id})
        .await
        .unwrap()
        .unwrap();
    let conflicting_id = uuid::Uuid::new_v4().to_string();
    conflicting_lane.insert("_id", &conflicting_id);
    conflicting_lane.insert("partition", "gateway-private");
    db.collection::<Document>(crate::models::org_channel::LANES)
        .insert_one(conflicting_lane)
        .await
        .unwrap();
    assert!(
        transcript::adopt_private_partition(db, &f.channel, "private", "gateway-private")
            .await
            .is_err()
    );
    let unchanged_home = engine::get(db, &f.org.member, &home.id).await.unwrap();
    assert_eq!(
        unchanged_home.reply_channel.as_ref().unwrap().partition,
        "private"
    );
    assert!(
        db.collection::<Document>("nyxbot_threads")
            .find_one(doc! {
                "channel_id":&f.channel.id,"partition":"private","kind":"private"
            })
            .await
            .unwrap()
            .is_some()
    );
    db.collection::<Document>(crate::models::org_channel::LANES)
        .delete_one(doc! {"_id":&conflicting_id})
        .await
        .unwrap();
    for _ in 0..2 {
        transcript::adopt_private_partition(db, &f.channel, "private", "gateway-private")
            .await
            .unwrap();
    }
    let moved_home = engine::get(db, &f.org.member, &home.id).await.unwrap();
    let moved_guest = engine::get(db, &f.org.org, &guest.id).await.unwrap();
    assert_eq!(
        moved_home.reply_channel.as_ref().unwrap().partition,
        "gateway-private"
    );
    assert_eq!(
        moved_guest.channel.as_ref().unwrap().partition,
        "gateway-private"
    );
    assert_eq!(
        moved_guest.channel.as_ref().unwrap().org_execution,
        guest_origin.org_execution
    );
    conversation_access(db, &moved_home).await.unwrap().unwrap();
    conversation_access(db, &moved_guest)
        .await
        .unwrap()
        .unwrap();
    let (id, exists) = transcript::lane(
        db,
        moved_guest.channel.as_ref().unwrap(),
        &f.org.org,
        &f.agent.id,
    )
    .await
    .unwrap();
    assert_eq!(id, guest.id);
    assert!(exists);
    let alias = db
        .collection::<NyxbotThread>("nyxbot_threads")
        .find_one(doc! {"channel_id":&f.channel.id,"relay_partition":"private"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        alias.partition, "gateway-private",
        "flag-off relay lookup keeps the same partition"
    );
    assert_eq!(
        db.collection::<Document>("nyxbot_threads")
            .count_documents(doc! {"channel_id":&f.channel.id})
            .await
            .unwrap(),
        1
    );
    let foreign = db
        .collection::<Document>("assistant_conversations")
        .find_one(doc! {"_id":&foreign_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        foreign
            .get_document("channel")
            .unwrap()
            .get_str("partition")
            .unwrap(),
        "private"
    );
    assert_eq!(
        db.collection::<Document>(crate::models::org_channel::MESSAGES)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0,
        "private history is not published"
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn lark_credentials_do_not_verify_an_org_member() {
    use crate::services::{
        channel_adapters::lark::LarkFamilyAdapter, channel_verification_service as checks,
    };
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let f = Fixture::new("org_lark_setup_independent").await;
    let state = &f.org.state;
    let db = &state.db;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/open-apis/auth/v3/tenant_access_token/internal"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"code":0,"tenant_access_token":"test-token","expire":7200}),
        ))
        .expect(2)
        .mount(&server)
        .await;
    for platform in ["lark", "feishu"] {
        let adapter = LarkFamilyAdapter::media_test_adapter(&server.uri(), platform);
        let mut bot = f.bot.clone();
        bot.platform = platform.into();
        BotSecret::Token
            .set(&state.encryption_keys, &mut bot, "cli_app:app-secret")
            .await;
        BotSecret::LarkVerificationToken
            .set(&state.encryption_keys, &mut bot, "verification-token")
            .await;
        bot.status = "pending_webhook".into();
        bot.webhook_registered = false;
        db.collection::<ChannelBot>("channel_bots")
            .replace_one(doc! {"_id":&bot.id}, &bot)
            .await
            .unwrap();
        let result = checks::verify(
            db,
            &state.encryption_keys,
            &state.http_client,
            &adapter,
            &bot,
        )
        .await
        .unwrap();
        assert!(matches!(
            result.status,
            crate::models::channel_bot::VerificationStatus::Verified
        ));
        let bot = crate::services::channel_bot_service::get_bot(db, &bot.id)
            .await
            .unwrap();
        assert_eq!(bot.status, "pending_webhook");
        assert!(!bot.webhook_registered);
        assert!(bot.diagnostics.last_inbound_at.is_none());
        assert_eq!(
            management::view(db, &f.org.member, &f.channel)
                .await
                .unwrap()["member_verified"],
            false
        );
        assert!(
            sender(db, &f.channel, "member-chat", true, &f.agent.id)
                .await
                .is_err()
        );
    }
    db.collection::<ChannelBot>("channel_bots")
        .replace_one(doc! {"_id":&f.bot.id}, &f.bot)
        .await
        .unwrap();
    let issued = links::issue(db, &f.org.member, &f.channel).await.unwrap();
    let id = issued["id"].as_str().unwrap();
    links::receive(
        db,
        &f.channel,
        "member-chat",
        issued["code"].as_str().unwrap(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        management::view(db, &f.org.member, &f.channel)
            .await
            .unwrap()["member_verified"],
        false
    );
    links::confirm(db, &f.org.member, &f.channel, id)
        .await
        .unwrap();
    assert_eq!(
        management::view(db, &f.org.member, &f.channel)
            .await
            .unwrap()["member_verified"],
        true
    );
    assert_eq!(
        management::view(db, &f.org.admin, &f.channel)
            .await
            .unwrap()["member_verified"],
        false
    );
    let mut rebound = f.channel.clone();
    rebound.org_specialist.as_mut().unwrap().revision = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        management::view(db, &f.org.member, &rebound).await.unwrap()["member_verified"],
        false
    );
    f.org.revoke(&f.org.member).await;
    assert_eq!(
        management::view(db, &f.org.member, &f.channel)
            .await
            .unwrap()["member_verified"],
        false
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn setup_guidance_keeps_readiness_and_expiry_checks_closed() {
    let f = Fixture::new("org_channel_setup_guards").await;
    let db = &f.org.state.db;
    let issued = links::issue(db, &f.org.member, &f.channel).await.unwrap();
    let id = issued["id"].as_str().unwrap();
    let code = issued["code"].as_str().unwrap();
    links::receive(db, &f.channel, "member-chat", code, None)
        .await
        .unwrap();
    db.collection::<Document>(crate::models::org_channel::CHALLENGES).update_one(doc!{"_id":id},
        doc!{"$set":{"expires_at":bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::seconds(1))}}).await.unwrap();
    assert!(
        links::status(db, &f.org.member, &f.channel, id)
            .await
            .is_err()
    );
    assert!(
        links::confirm(db, &f.org.member, &f.channel, id)
            .await
            .is_err()
    );
    assert_eq!(
        management::view(db, &f.org.member, &f.channel)
            .await
            .unwrap()["member_verified"],
        false
    );
    // An activated capability tolerates an undeclared supporting replica.
    // Removing that replica's capability must retain the distinct refusal.
    let replicas = db.collection::<Document>(crate::models::security_replica::COLLECTION_NAME);
    let mut replica = replicas.find_one(doc! {}).await.unwrap().unwrap();
    replica.insert("_id", "unready-extra-replica");
    replica.insert("instance_name", "unready-extra-replica");
    replica.insert("generation_id", "unready-extra-replica");
    replicas.insert_one(replica).await.unwrap();
    require_target(db, &f.org.admin, &f.agent).await.unwrap();
    replicas
        .update_one(
            doc! {"_id": "unready-extra-replica"},
            doc! {"$pull": {"capabilities": FLAG}},
        )
        .await
        .unwrap();
    assert!(matches!(
        require_target(db, &f.org.admin, &f.agent).await,
        Err(AppError::SecurityReadinessUnavailable)
    ));
    db.drop().await.unwrap();
}

#[tokio::test]
async fn org_access_2283_enabled_guest_does_not_revoke_transport_admin() {
    let mut f = Fixture::new("org_access_2283_guest").await;
    f.wallet().await;
    f.guests(vec![]).await;
    let origin = f.guest("unverified-visitor").await;
    assert!(origin.org_execution.as_ref().unwrap().guest);
    assert_eq!(
        crate::handlers::nyxbot::org_access(&f.org.state, &f.channel)
            .await
            .unwrap(),
        OrgAccess::Holds
    );
    crate::handlers::nyxbot::route_key_auth(&f.org.state, &f.channel)
        .await
        .unwrap();
    let current = f
        .org
        .state
        .db
        .collection::<NyxbotChannel>("nyxbot_channels")
        .find_one(doc! {"_id":&f.channel.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.status, "active");
    assert_eq!(current.last_error, None);
    for (collection, id) in [
        ("api_keys", &f.channel.route_api_key_id),
        (
            "channel_conversations",
            f.channel.route_id.as_ref().unwrap(),
        ),
    ] {
        assert!(
            f.org
                .state
                .db
                .collection::<Document>(collection)
                .find_one(doc! {"_id":id,"is_active":true})
                .await
                .unwrap()
                .is_some()
        );
    }
    f.org.state.db.drop().await.unwrap();
}

#[path = "guest_settings_tests.rs"]
mod guest_settings;

#[tokio::test]
async fn notifications_are_purged_by_exact_org_channel_actor_and_thread() {
    use crate::test_utils::{
        assert_notification_probe as probe, seed_notification_purge_probe as seed,
    };
    let f = Fixture::new("notifications_org_channel_purge").await;
    let db = &f.org.state.db;
    let removed = seed(db, &f.org.member, doc! {"channel_id":&f.channel.id}).await;
    let remaining = seed(db, &f.org.admin, doc! {"channel_id":&f.channel.id}).await;
    let thread = seed(db, &f.org.admin, doc! {"conversation_id":"exact-thread"}).await;
    let context = (db.clone(), f.channel.id.clone(), f.org.member.clone());
    crate::services::transaction_service::run_db_only(db, &context, |tx, (db, channel, actor)| {
        Box::pin(async move { lifecycle::retire_in_session(db, tx, channel, Some(actor)).await })
    })
    .await
    .unwrap();
    probe(db, &removed, false).await;
    probe(db, &remaining, true).await;
    let context = db.clone();
    crate::services::transaction_service::run_db_only(db, &context, |tx, db| {
        Box::pin(async move { lifecycle::delete_conversation(db, tx, "exact-thread").await })
    })
    .await
    .unwrap();
    probe(db, &thread, false).await;
    probe(db, &remaining, true).await;
    db.drop().await.unwrap();
}

#[path = "grants_cutover_tests.rs"]
mod grants_cutover;

impl Fixture {
    pub(crate) async fn followed_guest(&self) -> AssistantConversation {
        self.followed_guest_with_policy("active").await
    }

    pub(crate) async fn followed_guest_with_policy(&self, policy: &str) -> AssistantConversation {
        use crate::models::channel_thread::{
            ChannelThreadFacts, ThreadAddress, ThreadKind, ThreadSenderKind,
        };
        use crate::services::{
            channel_thread_follow_service as follow, channel_thread_service::ThreadReplyTarget,
        };
        let f = self;
        let db = &f.org.state.db;
        let mut origin = f.guest("fixture-sender").await;
        crate::services::feature_flag_service::set_platform_override(
            db,
            crate::services::feature_flag_service::NYXBOT_THREAD_FOLLOW_FLAG_KEY,
            &crate::services::feature_flag_service::FlagTarget::Global,
            true,
            &f.org.admin,
        )
        .await
        .unwrap();
        db.collection::<Document>("nyxbot_threads")
        .insert_one(doc! {
            "_id":"parent","user_id":&f.org.admin,"channel_id":&f.channel.id,"partition":"parent",
            "kind":"group","platform_chat_id":"group","members":"everyone",
            "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
        })
        .await
        .unwrap();
        let facts = ChannelThreadFacts {
            version: 1,
            kind: ThreadKind::ReplyChain,
            chat_id: "group".into(),
            message_id: "message".into(),
            root_id: Some("message".into()),
            sender_kind: ThreadSenderKind::Human,
            address: ThreadAddress::Mention,
            ..Default::default()
        };
        let inbound:crate::services::channel_platform::InboundMessage=serde_json::from_value(serde_json::json!({
        "platform_message_id":"message","conversation_id":"group","conversation_type":"group","sender_platform_id":"fixture-sender",
        "content_type":"text","text":"Question","attachments":[],"raw_data":{}
    })).unwrap();
        let mut source = crate::services::channel_relay_service::inbound_metadata(
            &f.bot.id,
            f.channel.route_id.as_deref().unwrap(),
            &f.org.org,
            "lark",
            &inbound,
            &f.channel.route_api_key_id,
            "source",
        );
        source.thread_context = Some(facts.clone());
        db.collection::<crate::models::channel_message::ChannelMessage>("channel_messages")
            .insert_one(source)
            .await
            .unwrap();
        let follow::Selection::Child(child, binding) = follow::select(
            db,
            &f.org.admin,
            &f.channel.id,
            "parent",
            "parent",
            &ThreadReplyTarget::fixture("lark", facts),
            "source",
            "fixture-sender",
            true,
            false,
            &f.agent.id,
            true,
        )
        .await
        .unwrap() else {
            panic!("guest must open followed thread")
        };
        assert!(binding.guest);
        origin.partition = child.partition.clone();
        origin.thread = Some(Box::new(binding));
        let (conversation, _) = transcript::lane(db, &origin, &f.org.org, &f.agent.id)
            .await
            .unwrap();
        match policy {
            "flag_off" => {
                crate::services::feature_flag_service::set_platform_override(
                    db,
                    crate::services::feature_flag_service::NYXBOT_THREAD_FOLLOW_FLAG_KEY,
                    &crate::services::feature_flag_service::FlagTarget::Global,
                    false,
                    &f.org.admin,
                )
                .await
                .unwrap();
                db.collection::<Document>("nyxbot_threads")
                    .update_one(
                        doc! {"_id":&child.id},
                        doc! {"$set":{"follow_state":"stopped"}},
                    )
                    .await
                    .unwrap();
            }
            "stopped" | "expired" => {
                db.collection::<Document>("nyxbot_threads")
                    .update_one(doc! {"_id":"parent"}, doc! {"$set":{"reply_mode":"all"}})
                    .await
                    .unwrap();
                db.collection::<Document>("nyxbot_threads").update_one(doc!{"_id":&child.id},
                    doc!{"$set":{"follow_state":policy,"follow_expires_at":bson::DateTime::from_millis(0)}}).await.unwrap();
            }
            "active" => {}
            _ => panic!("unknown admission policy"),
        }
        let mut tx = db.client().start_session().await.unwrap();
        tx.start_transaction().await.unwrap();
        follow::admit_turn(db, &f.org.org, &origin, &conversation, &mut tx)
            .await
            .unwrap();
        tx.commit_transaction().await.unwrap();
        follow::validate_delivery(db, &f.org.org, &origin, &conversation)
            .await
            .unwrap();
        assert!(
            follow::validate_delivery(db, &f.org.admin, &origin, &conversation)
                .await
                .is_err()
        );
        let row = channel_turn(f, &origin, "Guest follow question").await;
        assert!(row.guest_turn && row.channel.as_ref().unwrap().thread.is_some());
        assert_eq!(row.user_id, f.org.org);
        row
    }
}

#[path = "defaults_tests.rs"]
mod defaults_2482;

#[tokio::test]
async fn guest_history_routes_limit_live_admins_to_retained_guest_exchanges() {
    use crate::services::{
        assistant_nyxagent as engine,
        feature_flag_service::{self, FlagTarget},
    };
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    let mut f = Fixture::new("org_guest_history_http").await;
    f.wallet().await;
    f.guests(vec![]).await;
    let db = &f.org.state.db;
    feature_flag_service::set_platform_override(
        db,
        feature_flag_service::NYXAGENT_ENGINE_FLAG_KEY,
        &FlagTarget::Global,
        true,
        &f.org.admin,
    )
    .await
    .unwrap();

    let group_chat = uuid::Uuid::new_v4().to_string();
    db.collection::<Document>("nyxbot_threads")
        .insert_one(doc! {
            "_id": &group_chat, "channel_id": &f.channel.id, "user_id": &f.org.admin,
            "partition": "group", "kind": "group", "title": "Shared support", "members": "everyone",
            "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now(),
        })
        .await
        .unwrap();
    let private = channel_turn(&f, &f.guest("dm-guest").await, "private guest question").await;
    let mut group_a = f.guest("group-guest-a").await;
    group_a.partition = "group".into();
    let a = channel_turn(&f, &group_a, "first group guest question").await;
    let mut group_b = f.guest("group-guest-b").await;
    group_b.partition = "group".into();
    let b = channel_turn(&f, &group_b, "second group guest question").await;
    let mut member_source = f.link(&f.org.member, "member").await;
    member_source.partition = "group".into();
    let member = channel_turn(&f, &member_source, "GROUP_MEMBER_PRIVATE_SENTINEL").await;
    use crate::models::channel_guest_access::{
        AnswerAudience, GuestActor, GuestAssurance, GuestTurn,
    };

    db.collection::<Document>("channel_bots")
        .update_one(
            doc! {"_id": &f.bot.id},
            doc! {"$set": {"guest_access_v1": true, "guest_access_v1_revision": 1_i64}},
        )
        .await
        .unwrap();

    let private_turn = GuestTurn {
        bot_id: f.bot.id.clone(),
        binding_id: f.channel.id.clone(),
        platform: f.channel.platform.clone(),
        conversation_id: "private-destination".into(),
        source_event_id: uuid::Uuid::new_v4().to_string(),
        actor: GuestActor {
            id: "private-addon-actor".into(),
            assurance: GuestAssurance::ProviderVerified,
        },
        audience: AnswerAudience::Private,
        shared_room_verified: false,
        policy_revision: 1,
        activation_epoch: 1,
        bot_revision: 1,
        meta_grant_id: None,
        hosted_assignment: None,
    };
    let hosted_id = private_turn.hosted_conversation_id();
    let hosted_suffix = hosted_id.strip_prefix("nyxag-").unwrap();
    let forged_id = format!("nyxa-{hosted_suffix}");
    let conversations = db.collection::<Document>("assistant_conversations");
    let lanes = db.collection::<Document>(crate::models::org_channel::LANES);
    let template_conversation = conversations
        .find_one(doc! {"_id": &private.id})
        .await
        .unwrap()
        .unwrap();
    let template_lane = lanes
        .find_one(doc! {"conversation_id": &private.id})
        .await
        .unwrap()
        .unwrap();
    // Model a settled private add-on row with an ordinary lane pointer and a
    // forged ordinary handle whose stored turn still carries private evidence.
    for (id, active_private) in [(&hosted_id, false), (&forged_id, true)] {
        let mut row = template_conversation.clone();
        row.insert("_id", id.as_str());
        row.insert(
            "updated_at",
            bson::DateTime::from_chrono(chrono::Utc::now() + chrono::Duration::minutes(1)),
        );
        row.get_document_mut("channel")
            .unwrap()
            .get_document_mut("org_execution")
            .unwrap()
            .insert("sender_hash", id.as_str());
        if active_private {
            row.get_document_mut("active_turn")
                .unwrap()
                .insert("channel_guest", bson::to_bson(&private_turn).unwrap());
        } else {
            row.remove("active_turn");
        }
        conversations.insert_one(row).await.unwrap();

        let mut lane = template_lane.clone();
        lane.insert("_id", uuid::Uuid::new_v4().to_string());
        lane.insert("sender_hash", id.as_str());
        lane.insert("conversation_id", id.as_str());
        lanes.insert_one(lane).await.unwrap();

        db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
            .insert_one(doc! {
                "_id": uuid::Uuid::new_v4().to_string(), "conversation_id": id, "user_id": &f.org.org,
                "seq": 1_i64, "turn_id": "private-addon-turn", "role": "user", "author": "guest",
                "origin": "channel", "text": "PRIVATE_ADDON_SENTINEL", "status": "completed",
                "created_at": bson::DateTime::now(),
            })
            .await
            .unwrap();
    }
    let reply = uuid::Uuid::new_v4().to_string();
    engine::finish_turn(
        db,
        &a,
        &a.credential_api_key_id,
        &reply,
        &engine::TurnResult {
            text: "visible guest reply".into(),
            session_id: None,
            response_id: None,
            error: None,
        },
    )
    .await
    .unwrap();
    engine::finish_turn(
        db,
        &b,
        &b.credential_api_key_id,
        &uuid::Uuid::new_v4().to_string(),
        &engine::TurnResult {
            text: "PRIVATE_FAILED_DRAFT".into(),
            session_id: None,
            response_id: None,
            error: Some(engine::TurnError::new("cancelled")),
        },
    )
    .await
    .unwrap();
    let messages = db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME);
    messages
        .update_one(
            doc! {"_id": &reply},
            doc! {"$set": {
                "activities": [
                    {"label": "INTERNAL_TOOL", "failure": {
                        "kind": "service_status", "reason": "downstream_http_error", "status": 502,
                        "arguments": "PRIVATE_TOOL_ARGUMENTS",
                    }},
                    {"failure": {"kind": "PRIVATE_TOOL_KIND", "reason": "PRIVATE_ERROR"}},
                ],
                "attachments": [{"id": "PRIVATE_ATTACHMENT"}],
            }},
        )
        .await
        .unwrap();
    messages.insert_one(doc! {
        "_id": uuid::Uuid::new_v4().to_string(), "conversation_id": &a.id, "user_id": &f.org.org,
        "seq": 99_i64, "turn_id": "unrelated", "role": "assistant", "origin": "channel",
        "text": "UNRELATED_PRIVATE_REPLY", "status": "completed", "created_at": bson::DateTime::now(),
    }).await.unwrap();

    // Guest execution can be unavailable while retained history stays readable.
    db.collection::<Document>("assistant_conversations")
        .update_one(doc! {"_id": &a.id}, doc! {"$set": {"guest_turn": false}})
        .await
        .unwrap();
    db.collection::<Document>("nyxbot_channels").update_one(doc! {"_id": &f.channel.id},
        doc! {"$set": {"org_specialist.guests.enabled": false, "org_specialist.guests.revision": "new-policy"}}
    ).await.unwrap();
    let second_admin = &f.org.viewer;
    db.collection::<Document>("org_memberships")
        .update_one(
            doc! {"org_user_id": &f.org.org, "member_user_id": second_admin},
            doc! {"$set": {"role": "admin"}},
        )
        .await
        .unwrap();
    db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &f.agent.id},
            doc! {"$set": {"org_user_ids": [&f.org.admin], "org_maintainer_user_ids": [&f.org.admin]}},
        )
        .await
        .unwrap();

    let (_, router) = crate::routes::build_router();
    let router = router.with_state(f.org.state.clone());
    let token = |actor: &str| {
        crate::crypto::jwt::generate_access_token(
            &f.org.state.jwt_keys,
            &f.org.state.config,
            &uuid::Uuid::parse_str(actor).unwrap(),
            "",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    };
    let request = |actor: &str, method: &str, path: String| {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/assistant/nyxagent/{path}"))
            .header("authorization", format!("Bearer {}", token(actor)))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"title":"edited"}"#))
            .unwrap();
        let router = router.clone();
        async move {
            let response = router.oneshot(request).await.unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
            let value = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
            (status, value)
        }
    };
    let handle = |id: &str| format!("org-guest-{}", id.strip_prefix("nyxa-").unwrap());
    let discovery = format!("agents/{}/guest-conversations?limit=1", f.agent.id);
    let forged_handles = [format!("org-guest-{hosted_id}"), handle(&forged_id)];
    for handle in &forged_handles {
        let (status, body) =
            request(second_admin, "GET", format!("guest-conversations/{handle}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }
    let (status, refusal) = request(
        second_admin,
        "GET",
        format!("conversations?agent_id={}", f.agent.id),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refusal}");
    let mut path = discovery.clone();
    let mut discovered = Vec::new();
    for _ in 0..3 {
        let (status, page) = request(second_admin, "GET", path.clone()).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let rows = page["conversations"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["read_only"], true);
        discovered.push(rows[0].clone());
        if let Some(cursor) = page["next_cursor"].as_str() {
            path = format!("{discovery}&cursor={}", urlencoding::encode(cursor));
        } else {
            break;
        }
    }
    let ids = discovered
        .iter()
        .map(|v| v["id"].as_str().unwrap().to_owned())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(
        ids,
        [&private.id, &a.id, &b.id]
            .into_iter()
            .map(|id| handle(id))
            .collect()
    );
    assert!(!ids.contains(handle(&member.id).as_str()));
    assert_eq!(
        discovered
            .iter()
            .filter(|v| v["channel"]["chat_id"] == group_chat)
            .count(),
        2
    );

    let transcript_path = format!("guest-conversations/{}?limit=1", handle(&a.id));
    let (status, page) = request(second_admin, "GET", transcript_path.clone()).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["messages"][0]["text"], "visible guest reply");
    assert_eq!(
        page["messages"][0]["tool_failures"][0]["reason"],
        "downstream_http_error"
    );
    assert_eq!(page["messages"][0]["tool_failures"][0]["status"], 502);
    assert_eq!(
        page["messages"][0]["tool_failures"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let encoded = page.to_string();
    for hidden in [
        "GROUP_MEMBER_PRIVATE_SENTINEL",
        "UNRELATED_PRIVATE_REPLY",
        "INTERNAL_TOOL",
        "PRIVATE_TOOL_ARGUMENTS",
        "PRIVATE_ATTACHMENT",
        "PRIVATE_ERROR",
        "sender_hash",
        "active_turn",
    ] {
        assert!(!encoded.contains(hidden), "unexpected {hidden}");
    }
    let (status, earlier) = request(
        &f.org.admin,
        "GET",
        format!("{transcript_path}&before_seq={}", page["before_seq"]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{earlier}");
    assert_eq!(earlier["messages"][0]["text"], "first group guest question");
    assert_eq!(earlier["before_seq"], Value::Null);
    let (status, failed) = request(
        &f.org.admin,
        "GET",
        format!("guest-conversations/{}", handle(&b.id)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{failed}");
    assert_eq!(failed["messages"][1]["text"], "");
    assert_eq!(failed["messages"][1]["error_code"], "cancelled");
    assert!(!failed.to_string().contains("PRIVATE_FAILED_DRAFT"));
    let audit = db
        .collection::<Document>("audit_log")
        .find_one(doc! {
            "event_type": "org_channel_guest_history_read", "user_id": second_admin,
            "event_data.org_id": &f.org.org, "event_data.conversation_id": handle(&a.id),
            "event_data.channel_id": &f.channel.id, "event_data.agent_id": &f.agent.id,
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(audit.get_document("event_data").unwrap().len(), 4);

    let (status, chats) = request(
        &f.org.admin,
        "GET",
        format!("channels/{}/chats", f.channel.id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{chats}");
    let private_chat = chats["chats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|chat| chat["kind"] == "private")
        .unwrap();
    assert_eq!(private_chat["guest_conversation_id"], handle(&private.id));
    assert_eq!(private_chat["conversation_id"], Value::Null);
    let opt_out = router
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/v1/channel-bots/{}/guest-setup", f.bot.id))
                .header("authorization", format!("Bearer {}", token(&f.org.admin)))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"enabled":false,"expected_bot_revision":1}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = opt_out.status();
    let body = to_bytes(opt_out.into_body(), 64 * 1024).await.unwrap();
    let opt_out: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status, StatusCode::OK, "{opt_out}");
    assert_eq!(opt_out["enabled"], false);
    assert_eq!(opt_out["bot_revision"], 2);

    let (status, ordinary) = request(
        &f.org.admin,
        "GET",
        format!("guest-conversations/{}", handle(&private.id)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ordinary}");
    assert_eq!(ordinary["messages"][0]["text"], "private guest question");
    let (status, visible) = request(
        &f.org.admin,
        "GET",
        format!("agents/{}/guest-conversations?limit=10", f.agent.id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{visible}");
    assert_eq!(
        visible["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .collect::<std::collections::HashSet<_>>(),
        ids,
    );
    let (status, chats_after_opt_out) = request(
        &f.org.admin,
        "GET",
        format!("channels/{}/chats", f.channel.id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{chats_after_opt_out}");
    assert_eq!(
        chats_after_opt_out["chats"]
            .as_array()
            .unwrap()
            .iter()
            .find(|chat| chat["kind"] == "private")
            .unwrap()["guest_conversation_id"],
        handle(&private.id),
    );
    for handle in &forged_handles {
        let (status, body) =
            request(&f.org.admin, "GET", format!("guest-conversations/{handle}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }
    for actor in [&f.org.member, &f.org.outsider] {
        assert_eq!(
            request(actor, "GET", discovery.clone()).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(actor, "GET", transcript_path.clone()).await.0,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        request(&f.org.admin, "GET", format!("conversations/{}", a.id))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            &f.org.admin,
            "PATCH",
            format!("conversations/{}", handle(&a.id))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    f.org.revoke(second_admin).await;
    assert_eq!(
        request(second_admin, "GET", transcript_path.clone())
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    lifecycle::erase_hidden(db, doc! {"_id": &b.id, "user_id": &f.org.org})
        .await
        .unwrap();
    assert_eq!(
        request(
            &f.org.admin,
            "GET",
            format!("guest-conversations/{}", handle(&b.id))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    db.collection::<Document>(crate::models::org_channel::LANES)
        .update_one(
            doc! {"conversation_id": &a.id},
            doc! {"$set": {"sender_hash": "incorrect"}},
        )
        .await
        .unwrap();
    assert_eq!(
        request(&f.org.admin, "GET", transcript_path).await.0,
        StatusCode::NOT_FOUND
    );
    db.collection::<Document>("nyxbot_channels")
        .update_one(
            doc! {"_id": &f.channel.id},
            doc! {"$set": {"org_specialist.revision": "replacement"}},
        )
        .await
        .unwrap();
    let (_, emptied) = request(&f.org.admin, "GET", discovery).await;
    assert_eq!(emptied["conversations"], json!([]));
    db.drop().await.unwrap();
}

#[tokio::test]
async fn guest_history_keeps_retained_meta_generation_until_its_erasure_is_claimed() {
    use crate::models::channel_meta::GRANT_SCOPES;
    let mut f = Fixture::new("org_guest_history_meta").await;
    f.wallet().await;
    f.guests(vec![]).await;
    let db = &f.org.state.db;
    let guest = channel_turn(&f, &f.guest("visitor").await, "guest Meta input").await;
    let grant_id = uuid::Uuid::new_v4().to_string();
    let scope = uuid::Uuid::new_v4().to_string();
    let proof = doc! {"bot_id": &f.bot.id, "grant_id": &grant_id, "generation": 1_i64};
    db.collection::<Document>("assistant_conversations")
        .update_one(
            doc! {"_id": &guest.id},
            doc! {"$set": {"meta_grant": &proof}},
        )
        .await
        .unwrap();
    db.collection::<Document>(crate::models::org_channel::LANES)
        .update_one(
            doc! {"conversation_id": &guest.id},
            doc! {"$set": {"meta_grant": &proof}},
        )
        .await
        .unwrap();
    db.collection::<Document>("nyxbot_channels")
        .update_one(
            doc! {"_id": &f.channel.id},
            doc! {"$set": {"platform": "instagram", "status": "pending"}},
        )
        .await
        .unwrap();
    db.collection::<Document>("channel_bots")
        .update_one(
            doc! {"_id": &f.bot.id},
            doc! {"$set": {"platform": "instagram", "status": "suspended"}},
        )
        .await
        .unwrap();
    let scopes = db.collection::<Document>(GRANT_SCOPES);
    scopes.insert_one(doc! {"_id": &scope, "bot_id": &f.bot.id, "grant_id": &grant_id,
        "from_generation": 1_i64, "to_generation": 1_i64, "status": "sealed", "erasure_requested": false,
    }).await.unwrap();
    let handle = format!("org-guest-{}", guest.id.strip_prefix("nyxa-").unwrap());
    let list = || guest_history::list(db, &f.org.admin, &f.agent.id, 10, None);
    assert_eq!(list().await.unwrap().0[0].id, handle);
    assert!(
        guest_history::history(db, &f.org.admin, &handle, 10, None)
            .await
            .is_ok()
    );

    scopes
        .update_one(
            doc! {"_id": &scope},
            doc! {"$set": {"erasure_requested": true}},
        )
        .await
        .unwrap();
    assert!(list().await.unwrap().0.is_empty());
    assert!(matches!(
        guest_history::history(db, &f.org.admin, &handle, 10, None).await,
        Err(AppError::NotFound(_))
    ));

    scopes
        .update_one(
            doc! {"_id": &scope},
            doc! {"$set": {"erasure_requested": false, "status": "completed"}},
        )
        .await
        .unwrap();
    assert!(list().await.unwrap().0.is_empty());

    scopes
        .update_one(doc! {"_id": &scope}, doc! {"$set": {"status": "sealed"}})
        .await
        .unwrap();
    db.collection::<Document>("nyxbot_channels")
        .update_one(
            doc! {"_id": &f.channel.id},
            doc! {"$set": {"status": "failed", "last_error": "org_access_lost"}},
        )
        .await
        .unwrap();
    assert!(list().await.unwrap().0.is_empty());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn eligibility_revision_requires_new_channel_origin_and_hidden_lane() {
    let f = Fixture::new("eligibility_channel_lane").await;
    let db = &f.org.state.db;
    let actor = &f.org.member;
    let old = f.link(actor, "member").await;
    let (previous, _) = transcript::lane(db, &old, actor, &f.agent.id)
        .await
        .unwrap();
    let delayed = links::issue(db, actor, &f.channel).await.unwrap();
    assert!(
        links::receive(
            db,
            &f.channel,
            "new-chat",
            delayed["code"].as_str().unwrap(),
            None
        )
        .await
        .unwrap()
    );
    f.org.repromote_member().await;
    assert!(
        links::confirm(db, actor, &f.channel, delayed["id"].as_str().unwrap())
            .await
            .is_err()
    );
    assert!(
        sender(db, &f.channel, "member", true, &f.agent.id)
            .await
            .is_err()
    );
    let current = f.link(actor, "member").await;
    assert!(validate(db, &old, actor, &f.agent.id).await.is_err());
    validate(db, &current, actor, &f.agent.id).await.unwrap();
    let (next, _) = transcript::lane(db, &current, actor, &f.agent.id)
        .await
        .unwrap();
    assert_ne!(previous, next);
    assert!(
        transcript::lane(db, &old, actor, &f.agent.id)
            .await
            .is_err()
    );
    assert_eq!(
        transcript::lane(db, &current, actor, &f.agent.id)
            .await
            .unwrap()
            .0,
        next
    );
    db.drop().await.unwrap();
}
