use super::*;
use crate::{
    models::{
        trigger::{Trigger, TriggerDelivery, TriggerStatus, TriggerVerification},
        trigger_schedule::{DeliverTo, ThreadPolicy, TriggerSource},
    },
    mw::auth::AuthUser,
    services::{
        assistant_team_service as team, feature_flag_service as flags,
        ownership_transfer_service::handover as h, trigger_service as triggers,
    },
};

struct Bundle {
    f: Fixture,
    recipient: AuthUser,
    agent: String,
    bot: String,
}

impl Bundle {
    async fn new(count: usize) -> Self {
        Self::for_destination(count, false).await
    }
    async fn for_destination(count: usize, org: bool) -> Self {
        let f = Box::pin(Fixture::new(org)).await;
        let db = &f.state.db;
        for name in [
            flags::COMBINED_OFFER,
            flags::AUTOMATION_TRANSFER,
            flags::SPECIALIST_TRANSFER,
        ] {
            flags::set_platform_override(db, name, &flags::FlagTarget::Global, true, &f.owner)
                .await
                .unwrap();
        }
        let mut recipient = test_utils::test_auth_user(&f.recipient);
        let sid = Uuid::new_v4();
        db.collection::<Document>(SESSIONS).insert_one(doc!{"_id":sid.to_string(),"user_id":&f.recipient,"revoked":false,
            "expires_at":bson::DateTime::from_millis(bson::DateTime::now().timestamp_millis()+3600000)}).await.unwrap();
        recipient.session_id = Some(sid);
        let (a, _) = Box::pin(team::create_specialist(
            db,
            &f.state.encryption_keys,
            &f.owner,
            team::CreateRequest {
                machines: None,
                logins: None,
                name: "research".into(),
                description: "Research assistant".into(),
                display_name: None,
                persona: None,
                voice_instructions: None,
                targets: Default::default(),
                account_read: false,
                specialty: None,
                created_by: "user",
            },
        ))
        .await
        .unwrap()
        .unwrap();
        db.collection::<Document>(AGENTS)
            .update_one(
                doc! {"_id":&a.id},
                doc! {"$set":{"grants.service_ids":[&f.svc.id]}},
            )
            .await
            .unwrap();
        let bot = id();
        let encrypted = crate::services::channel_bot_record::encrypt(
            &f.state.encryption_keys,
            &bot,
            &f.owner,
            "bot_token_encrypted",
            &id(),
        )
        .await
        .unwrap();
        db.collection::<Document>(BOTS).insert_one(doc!{"_id":&bot,"user_id":&f.owner,"platform":"slack","label":"Team bot",
            "credential_source":"user","secret_context_versions":{"bot_token_encrypted":3},"bot_token_encrypted":bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes:encrypted},
            "platform_bot_id":"remote-bot","platform_bot_username":"team","webhook_registered":true,
            "webhook_secret_hash":id(),"status":"active","is_active":true,"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).await.unwrap();
        Box::pin(crate::handlers::nyxbot::connect(
            &f.state, &f.owner, None, &bot, &a,
        ))
        .await
        .unwrap();
        let t = Box::pin(triggers::create(
            db,
            &f.state.encryption_keys,
            triggers::CreateInput {
                label: "Weekly report".into(),
                user_id: f.owner.clone(),
                user_service_id: Some(f.svc.id.clone()),
                setup_watch_id: None,
                source: TriggerSource::Webhook,
                verification: TriggerVerification::HmacSha256 {
                    header_name: "X-Signature".into(),
                },
                schedule: None,
                overlap: Default::default(),
                delivery: TriggerDelivery::Assistant {
                    agent_id: a.id.clone(),
                    thread_policy: Some(ThreadPolicy::Dedicated),
                    instruction: "Summarize changes".into(),
                    confirmation_policy: Default::default(),
                    deliver_to: DeliverTo::Thread,
                },
            },
        ))
        .await
        .unwrap()
        .trigger;
        for n in 1..count {
            let mut next = t.clone();
            next.id = id();
            next.secret_hash = id();
            next.label = format!("Report {n}");
            db.collection::<Trigger>(TRIGGERS)
                .insert_one(next)
                .await
                .unwrap();
        }
        Self {
            f,
            recipient,
            agent: a.id,
            bot,
        }
    }

    async fn preview(&self, exclude: Vec<String>) -> AppResult<h::Manifest> {
        let f = &self.f;
        Box::pin(h::preview(
            &f.state,
            &f.owner,
            &f.session.to_string(),
            h::Selection {
                new_owner_user_id: f.destination.clone(),
                specialists: [(self.agent.clone(), false)].into(),
                exclude: exclude.into_iter().collect(),
                ..Default::default()
            },
        ))
        .await
    }
    async fn detail(&self, invitation: &str) -> AppResult<h::Manifest> {
        Ok(Box::pin(api::handover_detail(
            State(self.f.state.clone()),
            self.recipient.clone(),
            Path(("incoming".into(), invitation.into())),
        ))
        .await?
        .0)
    }
    async fn trigger_id(&self) -> String {
        self.f
            .state
            .db
            .collection::<Document>(TRIGGERS)
            .find_one(doc! {"user_id":&self.f.owner})
            .await
            .unwrap()
            .unwrap()
            .get_str("_id")
            .unwrap()
            .to_owned()
    }
    async fn send(&self, manifest: h::Manifest) -> AppResult<String> {
        let f = &self.f;
        Box::pin(h::offer(
            &f.state,
            &f.owner,
            &f.session.to_string(),
            &h::Offer {
                request_id: id(),
                preview_id: manifest.preview_id,
                expected_version: manifest.version,
            },
        ))
        .await
    }
    async fn offer(&self) -> String {
        let preview = self.preview(vec![]).await.unwrap();
        assert!(!preview.blocked);
        self.send(preview).await.unwrap()
    }
    async fn accept(&self, invitation: &str) -> AppResult<api::TransferResponse> {
        use crate::models::service_change_event::HistoryActorKind;
        use crate::services::service_history::context;
        let mut attribution = context::system("authenticated_service_management");
        attribution.actor.kind = HistoryActorKind::Person;
        attribution.actor.id = self.f.recipient.clone();
        attribution.actor.person_id = Some(self.f.recipient.clone());
        Ok(context::scope(
            attribution,
            Box::pin(api::accept(
                State(self.f.state.clone()),
                self.recipient.clone(),
                Path(invitation.into()),
                None,
            )),
        )
        .await?
        .0)
    }
    async fn withdraw(&self, invitation: &str) -> bool {
        Box::pin(api::withdraw(
            State(self.f.state.clone()),
            self.f.sender(),
            Path(invitation.into()),
        ))
        .await
        .is_ok()
    }
    async fn unchanged(&self) {
        let f = &self.f;
        for (collection, filter) in [
            (SERVICES, doc! {"_id":&f.svc.id,"is_active":true}),
            (BOTS, doc! {"_id":&self.bot}),
            (AGENTS, doc! {"_id":&self.agent,"destroyed_at":null}),
            (TRIGGERS, doc! {}),
        ] {
            let mut filter = filter;
            filter.insert("user_id", &f.owner);
            assert_eq!(
                f.state
                    .db
                    .collection::<Document>(collection)
                    .count_documents(filter)
                    .await
                    .unwrap(),
                1
            );
        }
        assert_eq!(
            f.state
                .db
                .collection::<Document>(RECEIPTS)
                .count_documents(doc! {"resource_kind":"handover"})
                .await
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn combined_maps_grants_bot_and_paused_automation_and_replays() {
    let b = Box::pin(Bundle::new(1)).await;
    let f = &b.f;
    let invitation = b.offer().await;
    let response = b.accept(&invitation).await.unwrap();
    let receipt = response.handover.unwrap();
    assert_eq!(receipt.items.len(), 4);
    let moved = f
        .state
        .db
        .collection::<UserService>(SERVICES)
        .find_one(doc! {"user_id":&f.recipient,"slug":&f.svc.slug})
        .await
        .unwrap()
        .unwrap();
    assert_ne!(moved.id, f.svc.id);
    let agent = f
        .state
        .db
        .collection::<crate::models::assistant_agent::AssistantAgent>(AGENTS)
        .find_one(doc! {"user_id":&f.recipient,"kind":"specialist"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(agent.grants.service_ids, vec![moved.id.clone()]);
    assert_ne!(agent.id, b.agent);
    let t = f
        .state
        .db
        .collection::<Trigger>(TRIGGERS)
        .find_one(doc! {"user_id":&f.recipient})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(t.status, TriggerStatus::Disabled);
    assert_eq!(t.user_service_id, Some(moved.id));
    assert!(matches!(t.delivery,TriggerDelivery::Assistant{agent_id,..} if agent_id==agent.id));
    assert_eq!(
        f.state
            .db
            .collection::<Document>(BOTS)
            .count_documents(doc! {"_id":&b.bot,"user_id":&f.recipient})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        b.accept(&invitation).await.unwrap().transfer_id,
        response.transfer_id
    );
    assert!(!b.withdraw(&invitation).await);
}

#[tokio::test]
async fn combined_deselect_and_checklist_and_stale_revision() {
    let b = Box::pin(Bundle::new(1)).await;
    let f = &b.f;
    let p = b
        .preview(vec![
            format!("connection:{}", f.svc.id),
            format!("channel_bot:{}", b.bot),
        ])
        .await
        .unwrap();
    assert_eq!(p.items.len(), 4);
    let checklist = serde_json::to_value(&p.checklist).unwrap();
    assert!(
        checklist
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["slug"] == f.svc.slug && a["affected"].as_array().unwrap().len() == 2)
    );
    assert!(
        checklist
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "rotate_webhook")
    );
    f.state
        .db
        .collection::<Document>(AGENTS)
        .update_one(
            doc! {"_id":&b.agent},
            doc! {"$set":{"description":"changed"}},
        )
        .await
        .unwrap();
    assert!(matches!(b.send(p).await, Err(AppError::Conflict(_))));
    b.unchanged().await;
}

#[tokio::test]
async fn combined_exclusions_omit_grants_and_disconnect_the_source_bot() {
    let b = Box::pin(Bundle::new(1)).await;
    let f = &b.f;
    let p = b
        .preview(vec![
            format!("connection:{}", f.svc.id),
            format!("channel_bot:{}", b.bot),
        ])
        .await
        .unwrap();
    let invitation = b.send(p).await.unwrap();
    let result = b.accept(&invitation).await.unwrap().handover.unwrap();
    assert_eq!(result.items.len(), 2);
    assert!(
        serde_json::to_value(&result.checklist)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["slug"] == f.svc.slug)
    );
    assert_eq!(
        f.state
            .db
            .collection::<Document>(BOTS)
            .count_documents(doc! {"user_id":&f.owner,"_id":&b.bot})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        f.state
            .db
            .collection::<Document>(AGENTS)
            .count_documents(
                doc! {"user_id":&f.recipient,"kind":"specialist","grants.service_ids":&f.svc.id}
            )
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn combined_late_failure_rolls_back_all_stages() {
    let b = Box::pin(Bundle::new(1)).await;
    let f = &b.f;
    let invitation = b.offer().await;
    // A validator on the last stage proves the earlier stages roll back too.
    f.state
        .db
        .run_command(doc! {"collMod":TRIGGERS,"validator":{"user_id":{"$ne":&f.recipient}}})
        .await
        .unwrap();
    assert!(
        matches!(b.accept(&invitation).await,Err(AppError::DatabaseError(ref e)) if matches!(e.kind.as_ref(),mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(w)) if w.code==121))
    );
    b.unchanged().await;
    assert!(b.withdraw(&invitation).await);
}

#[tokio::test]
async fn combined_excluded_x_survives_token_refresh_without_a_lease() {
    Box::pin(refresh_x(false)).await
}

#[tokio::test]
async fn combined_selected_x_survives_token_refresh() {
    Box::pin(refresh_x(true)).await
}

async fn refresh_x(selected: bool) {
    use crate::models::nyxbot_channel::COLLECTION_NAME as LINKS;
    use crate::services::{
        coordination_service::{LeaseStore, cluster_lease_runtime},
        credential_record_service as records,
    };
    let b = Box::pin(Bundle::new(1)).await;
    let f = &b.f;
    let db = &f.state.db;
    let (bot, key) =
        crate::services::ownership_transfer_tests::insert_x_bot_for(db, &f.owner, &f.recipient)
            .await;
    db.collection::<Document>(LINKS)
        .update_one(
            doc! {"channel_bot_id":&b.bot},
            doc! {"$set":{"channel_bot_id":&bot.id,"platform":"x"}},
        )
        .await
        .unwrap();
    let exclusions = if selected {
        vec![]
    } else {
        vec![format!("channel_bot:{}", bot.id)]
    };
    let preview = b.preview(exclusions).await.unwrap();
    let invitation = b.send(preview).await.unwrap();
    let keys = db.collection::<Document>(KEYS);
    let filter = doc! {"_id":&key.id};
    let lease = cluster_lease_runtime()
        .acquire(
            db,
            &user_token_service::user_api_key_refresh_lease_name(&key.id),
        )
        .await
        .unwrap()
        .unwrap();
    let detail = b.detail(&invitation).await.unwrap();
    assert_eq!(detail.blocked, selected);
    if !selected {
        assert!(!serde_json::to_string(&detail).unwrap().contains(&bot.id));
    }
    let mut set =
        doc! {"updated_at":bson::DateTime::from_millis(key.updated_at.timestamp_millis()+100)};
    let mut versions = key.secret_context_versions.clone();
    for field in ["access_token_encrypted", "refresh_token_encrypted"] {
        records::mark_version(&mut versions, &f.state.encryption_keys, field);
        let bytes = records::encrypt(
            &f.state.encryption_keys,
            KEYS,
            &key.id,
            &f.owner,
            field,
            id().as_bytes(),
        )
        .await
        .unwrap();
        set.insert(
            field,
            bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes,
            },
        );
    }
    set.insert(
        "secret_context_versions",
        bson::to_document(&versions).unwrap(),
    );
    keys.update_one(filter.clone(), doc! {"$set":set})
        .await
        .unwrap();
    LeaseStore::release(db, &lease).await.unwrap();
    if selected {
        keys.update_one(filter.clone(), doc! {"$set":{"token_scopes":"read"}})
            .await
            .unwrap();
        assert!(matches!(
            b.detail(&invitation).await,
            Err(AppError::Conflict(_))
        ));
        keys.update_one(filter, doc! {"$set":{"token_scopes":&key.token_scopes}})
            .await
            .unwrap();
    } else {
        db.collection::<Document>(BOTS)
            .update_one(doc! {"_id":&bot.id}, doc! {"$set":{"label":"New label"}})
            .await
            .unwrap();
    }
    assert!(!b.detail(&invitation).await.unwrap().blocked);
    let receipt = b.accept(&invitation).await.unwrap();
    if !selected {
        assert!(!serde_json::to_string(&receipt).unwrap().contains(&bot.id));
    }
    let owner = if selected { &f.recipient } else { &f.owner };
    for (collection, id) in [(BOTS, &bot.id), (KEYS, &key.id)] {
        assert_eq!(
            db.collection::<Document>(collection)
                .count_documents(doc! {"_id":id,"user_id":owner})
                .await
                .unwrap(),
            1
        );
    }
}

#[tokio::test]
async fn combined_new_conversation_retires_current_routes() {
    use crate::models::channel_conversation::COLLECTION_NAME as ROUTES;
    let b = Box::pin(Bundle::new(1)).await;
    let db = &b.f.state.db;
    let invitation = b.offer().await;
    let routes = db.collection::<Document>(ROUTES);
    let route = id();
    routes
        .insert_one(
            doc! {"_id":&route,"user_id":&b.f.owner,"channel_bot_id":&b.bot,"is_active":true},
        )
        .await
        .unwrap();
    let expected = routes
        .count_documents(doc! {"channel_bot_id":&b.bot,"retired_by_transfer":{"$ne":true}})
        .await
        .unwrap();
    assert!(!b.detail(&invitation).await.unwrap().blocked);
    b.accept(&invitation).await.unwrap();
    assert_eq!(
        routes
            .count_documents(doc! {"_id":route,"is_active":false,"retired_by_transfer":true})
            .await
            .unwrap(),
        1
    );
    let receipt = db
        .collection::<OwnershipTransfer>(RECEIPTS)
        .find_one(doc! {"invitation_id":invitation})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.retired_routes, expected);
}

#[tokio::test]
async fn combined_exclusion_cannot_bypass_assignment_blocker() {
    use crate::models::nyxbot_channel::COLLECTION_NAME as LINKS;
    let b = Box::pin(Bundle::new(1)).await;
    b.f.state
        .db
        .collection::<Document>(LINKS)
        .update_one(
            doc! {"channel_bot_id":&b.bot},
            doc! {"$inc":{"bot_ownership_version":1_i64}},
        )
        .await
        .unwrap();
    let p = b
        .preview(vec![format!("channel_bot:{}", b.bot)])
        .await
        .unwrap();
    assert!(p.blocked);
    assert!(b.send(p).await.is_err());
    b.unchanged().await;
}

#[tokio::test]
async fn combined_capacity_counts_the_full_selection() {
    let b = Box::pin(Bundle::new(1)).await;
    let f = &b.f;
    let db = &f.state.db;
    let mut agents = std::collections::BTreeMap::from([(b.agent.clone(), false)]);
    let rows = db.collection::<Document>(AGENTS);
    let mut a = rows.find_one(doc! {"_id":&b.agent}).await.unwrap().unwrap();
    for n in 1..9 {
        let next = id();
        a.insert("_id", &next);
        a.insert("name", format!("expert{n}"));
        rows.insert_one(&a).await.unwrap();
        agents.insert(next, false);
    }
    let preview = Box::pin(h::preview(
        &f.state,
        &f.owner,
        &f.session.to_string(),
        h::Selection {
            new_owner_user_id: f.destination.clone(),
            specialists: agents,
            ..Default::default()
        },
    ))
    .await
    .unwrap();
    assert!(!preview.blocked);
    let invitation = b.send(preview).await.unwrap();
    let review = b.detail(&invitation).await.unwrap();
    assert!(review.blocked);
    assert_eq!(review.blockers.len(), 1);
    assert_eq!(
        serde_json::to_string(&review)
            .unwrap()
            .matches("specialist limit")
            .count(),
        1
    );
    assert!(matches!(
        b.accept(&invitation).await,
        Err(AppError::Conflict(_))
    ));
    b.unchanged().await;
}

#[tokio::test]
async fn combined_org_keeps_exact_existing_grant_and_hides_other_ids() {
    let b = Box::pin(Bundle::for_destination(1, true)).await;
    let f = &b.f;
    let db = &f.state.db;
    flags::set_platform_override(
        db,
        "assistant:org-agents",
        &flags::FlagTarget::Global,
        true,
        &f.owner,
    )
    .await
    .unwrap();
    let keep = id();
    let other = id();

    for (key, owner, slug) in [
        (&keep, &f.destination, "retained"),
        (&other, &f.recipient, "external"),
    ] {
        db.collection::<UserService>(SERVICES)
            .insert_one(test_utils::test_user_service(
                key,
                owner,
                slug,
                &id(),
                None,
                None,
            ))
            .await
            .unwrap();
    }
    db.collection::<Document>(AGENTS)
        .update_one(
            doc! {"_id":&b.agent},
            doc! {"$set":{"grants.service_ids":[&keep]}},
        )
        .await
        .unwrap();
    let only_keep = b
        .preview(vec![
            format!("channel_bot:{}", b.bot),
            format!("automation:{}", b.trigger_id().await),
        ])
        .await
        .unwrap();
    let keep_id = b.send(only_keep).await.unwrap();
    let summary = db
        .collection::<Document>(PENDING)
        .find_one(doc! {"invitation_id":&keep_id})
        .await
        .unwrap()
        .unwrap();
    assert!(
        !summary
            .get_document("handover")
            .unwrap()
            .get_bool("has_required_actions")
            .unwrap()
    );
    assert!(b.detail(&keep_id).await.unwrap().checklist.is_empty());
    assert!(b.withdraw(&keep_id).await);
    db.collection::<Document>(AGENTS)
        .update_one(
            doc! {"_id":&b.agent},
            doc! {"$set":{"grants.service_ids":[&keep,&other]}},
        )
        .await
        .unwrap();
    let p = b
        .preview(vec![
            format!("channel_bot:{}", b.bot),
            format!("automation:{}", b.trigger_id().await),
        ])
        .await
        .unwrap();
    let invitation = b.send(p).await.unwrap();
    let review = b.detail(&invitation).await.unwrap();
    assert!(!review.blocked);
    let json = serde_json::to_string(&review).unwrap();
    assert!(!json.contains(&keep) && !json.contains(&other));
    let receipt = b.accept(&invitation).await.unwrap().handover.unwrap();
    let actions = serde_json::to_string(&receipt.checklist).unwrap();
    assert!(!actions.contains(&other) && !actions.contains(&keep) && !actions.contains("retained"));
    assert!(actions.contains("external"));
    let moved = db
        .collection::<crate::models::assistant_agent::AssistantAgent>(AGENTS)
        .find_one(doc! {"user_id":&f.destination,"kind":"specialist"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(moved.grants.service_ids, vec![keep]);
}

#[tokio::test]
async fn combined_later_single_automation_maps_the_receipt() {
    let b = Box::pin(Bundle::new(1)).await;
    let f = &b.f;
    let trigger = b.trigger_id().await;
    let preview = b
        .preview(vec![format!("automation:{trigger}")])
        .await
        .unwrap();
    let invitation = b.send(preview).await.unwrap();
    b.accept(&invitation).await.unwrap();
    let path = || Path((ResourceKind::Automation, trigger.clone()));
    let review = Box::pin(api::preview(
        State(f.state.clone()),
        f.sender(),
        path(),
        Json(api::PreviewRequest {
            new_owner_user_id: f.recipient.clone(),
            include_memory: None,
        }),
    ))
    .await
    .unwrap()
    .0;
    let request = id();
    let (status, Json(_)) = Box::pin(api::transfer(
        State(f.state.clone()),
        f.sender(),
        path(),
        Json(api::TransferRequest {
            new_owner_user_id: f.recipient.clone(),
            expected_version: review.version,
            request_id: request.clone(),
            include_memory: None,
        }),
    ))
    .await
    .unwrap();
    assert_eq!(status, axum::http::StatusCode::ACCEPTED);
    let row = f
        .state
        .db
        .collection::<Document>(PENDING)
        .find_one(doc! {"_id":request})
        .await
        .unwrap()
        .unwrap();
    b.accept(row.get_str("invitation_id").unwrap())
        .await
        .unwrap();
    let agent = f
        .state
        .db
        .collection::<Document>(AGENTS)
        .find_one(doc! {"user_id":&f.recipient,"kind":"specialist"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        f.state
            .db
            .collection::<Document>(TRIGGERS)
            .count_documents(
                doc! {"user_id":&f.recipient,"delivery.agent_id":agent.get_str("_id").unwrap()}
            )
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn combined_summary_survives_stale_detail() {
    let b = Box::pin(Bundle::new(1)).await;
    let f = &b.f;
    crate::services::role_service::seed_system_roles(&f.state.db)
        .await
        .unwrap();
    let invitation = b.offer().await;
    f.state
        .db
        .collection::<Document>(AGENTS)
        .update_one(
            doc! {"_id":&b.agent},
            doc! {"$set":{"description":"Changed"}},
        )
        .await
        .unwrap();
    let incoming = Box::pin(api::incoming(State(f.state.clone()), b.recipient.clone()))
        .await
        .unwrap()
        .0;
    let outgoing = Box::pin(api::outgoing(
        State(f.state.clone()),
        f.sender(),
        Query(Default::default()),
    ))
    .await
    .unwrap()
    .0;
    for data in [
        serde_json::to_value(incoming).unwrap(),
        serde_json::to_value(outgoing.items).unwrap(),
    ] {
        assert_eq!(data[0]["handover_summary"]["counts"]["specialist"], 1);
        assert_eq!(data[0]["handover_summary"]["has_required_actions"], true);
        assert!(data[0].get("handover").is_none());
    }
    assert!(matches!(
        b.detail(&invitation).await,
        Err(AppError::Conflict(_))
    ));
}

#[tokio::test]
async fn combined_busy_work_preserves_retry_hint() {
    use crate::models::{trigger_delivery, trigger_run};
    use crate::services::coordination_service::{LeaseStore, cluster_lease_runtime};
    let b = Box::pin(Bundle::new(1)).await;
    let db = &b.f.state.db;
    let invitation = b.offer().await;
    let trigger = b.trigger_id().await;
    for (name, mut row) in [
        (trigger_run::COLLECTION_NAME, doc! {"outcome":"running"}),
        (trigger_delivery::COLLECTION_NAME, doc! {"status":"pending"}),
    ] {
        row.insert("trigger_id", &trigger);
        let inserted = db
            .collection::<Document>(name)
            .insert_one(row)
            .await
            .unwrap();
        let review = b.detail(&invitation).await.unwrap();
        assert!(review.blocked);
        assert!(
            serde_json::to_string(&review)
                .unwrap()
                .contains("Weekly report")
        );
        assert!(
            matches!(b.accept(&invitation).await,Err(AppError::Conflict(reason)) if reason.contains("retry"))
        );
        db.collection::<Document>(name)
            .delete_one(doc! {"_id":inserted.inserted_id})
            .await
            .unwrap();
    }
    for name in [
        format!("ownership:specialist:{}", b.agent),
        user_token_service::user_api_key_refresh_lease_name(b.f.svc.api_key_id.as_deref().unwrap()),
    ] {
        let lease = cluster_lease_runtime()
            .acquire(db, &name)
            .await
            .unwrap()
            .unwrap();
        if !name.starts_with("ownership:") {
            assert!(b.detail(&invitation).await.unwrap().blocked);
        }
        assert!(
            matches!(b.accept(&invitation).await,Err(AppError::Conflict(reason)) if reason.contains("Retry"))
        );
        LeaseStore::release(db, &lease).await.unwrap();
    }
    b.accept(&invitation).await.unwrap();
}

async fn gateway_fixture(db: &Database) {
    use crate::services::security_effect_service as relay;
    relay::ensure_indexes(db).await.unwrap();
    let mut service = crate::models::downstream_service::test_helpers::dummy_service();
    service.id = id();
    service.slug = "cmaeg".into();
    service.base_url = "https://gateway.example.test".into();
    service.requires_user_credential = false;
    db.collection::<crate::models::downstream_service::DownstreamService>(CATALOG)
        .replace_one(doc! {"slug":"cmaeg"}, service)
        .upsert(true)
        .await
        .unwrap();
}

async fn reserve_setup(b: &Bundle, dispatched: bool) {
    use crate::{
        models::nyxbot_channel::{COLLECTION_NAME, NyxbotChannel},
        services::nyxbot_gateway_release_service as gateway,
    };
    let db = &b.f.state.db;
    gateway_fixture(db).await;
    let row = db
        .collection::<NyxbotChannel>(COLLECTION_NAME)
        .find_one(doc! {"channel_bot_id":&b.bot})
        .await
        .unwrap()
        .unwrap();
    let release = gateway::reserve(&b.f.state, &row, doc! {"_id":&row.id})
        .await
        .unwrap();
    if dispatched {
        gateway::dispatch(db, &release).await.unwrap();
    }
}

async fn assert_release(b: &Bundle, event: &str, transfer: &str) {
    use crate::services::security_effect_service as relay;
    let db = &b.f.state.db;
    let intents = db.collection::<Document>(crate::models::security_effect_intent::COLLECTION_NAME);
    let logs = db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME);
    assert_eq!(
        intents
            .count_documents(doc! {"event.event_type":{"$regex":"^nyxbot_gateway_release_"}})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        intents
            .count_documents(doc! {"event.event_type":event})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        logs.count_documents(doc! {"event_type":event})
            .await
            .unwrap(),
        0
    );
    let single = transfer == "admin_ownership_transferred";
    assert_eq!(
        logs.count_documents(doc! {"event_type":transfer})
            .await
            .unwrap(),
        if single { 2 } else { 0 }
    );
    for _ in 0..2 {
        relay::sweep(db, &b.f.state.encryption_keys).await.unwrap();
    }
    assert_eq!(
        logs.count_documents(doc! {"event_type":event,"seq":{"$exists":true}})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        logs.count_documents(doc! {"event_type":transfer,"seq":{"$exists":true}})
            .await
            .unwrap(),
        2
    );
    if single {
        let release = logs
            .find_one(doc! {"event_type":event})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            logs.count_documents(
                doc! {"event_type":transfer,"seq":{"$lt":release.get("seq").unwrap()}}
            )
            .await
            .unwrap(),
            2
        );
    }
}

#[tokio::test]
async fn combined_queues_in_progress_setup_through_relay() {
    let b = Box::pin(Bundle::new(1)).await;
    reserve_setup(&b, true).await;
    let invitation = b.offer().await;
    b.accept(&invitation).await.unwrap();
    assert_release(&b, "nyxbot_gateway_release_queued", "handover_accepted").await;
}

#[tokio::test]
async fn single_specialist_chains_transfer_before_settled_release() {
    let b = Box::pin(Bundle::new(1)).await;
    reserve_setup(&b, false).await;
    let f = &b.f;
    let path = || Path((ResourceKind::Specialist, b.agent.clone()));
    let review = Box::pin(api::preview(
        State(f.state.clone()),
        f.sender(),
        path(),
        Json(api::PreviewRequest {
            new_owner_user_id: f.recipient.clone(),
            include_memory: Some(false),
        }),
    ))
    .await
    .unwrap()
    .0;
    let request = id();
    let _ = Box::pin(api::transfer(
        State(f.state.clone()),
        f.sender(),
        path(),
        Json(api::TransferRequest {
            new_owner_user_id: f.recipient.clone(),
            include_memory: Some(false),
            expected_version: review.version,
            request_id: request.clone(),
        }),
    ))
    .await
    .unwrap();
    let offer = f
        .state
        .db
        .collection::<Document>(PENDING)
        .find_one(doc! {"_id":request})
        .await
        .unwrap()
        .unwrap();
    b.accept(offer.get_str("invitation_id").unwrap())
        .await
        .unwrap();
    assert_release(
        &b,
        "nyxbot_gateway_release_settled",
        "admin_ownership_transferred",
    )
    .await;
}

#[tokio::test]
async fn combined_audit_writer_between_snapshot_and_commit_does_not_retry() {
    use crate::services::{
        api_key_mutation_service::TransactionCollisionHook, security_effect_service as relay,
    };
    use std::sync::Arc;
    let b = Box::pin(Bundle::new(1)).await;
    let db = &b.f.state.db;
    gateway_fixture(db).await;
    db.collection::<Document>(crate::models::nyxbot_channel::COLLECTION_NAME)
        .update_one(
            doc! {"channel_bot_id":&b.bot},
            doc! {"$set":{"gateway_record_id":id()},"$unset":{"binding_id":""}},
        )
        .await
        .unwrap();
    let preview = b
        .preview(vec![format!("channel_bot:{}", b.bot)])
        .await
        .unwrap();
    let invitation = b.send(preview).await.unwrap();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let hook = TransactionCollisionHook::new(barrier.clone());
    let committed = Arc::new(tokio::sync::Notify::new());
    let writer = async {
        barrier.wait().await;
        audit_service::log_system_event(db.clone(), "handover_test_writer", None)
            .await
            .unwrap();
        committed.notify_one();
    };
    let work = h::AUDIT_COMMITTED.scope(
        committed.clone(),
        h::PUBLISH_HOOK.scope(hook.clone(), b.accept(&invitation)),
    );
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        tokio::join!(work, writer)
    })
    .await
    .unwrap();
    result.unwrap();
    assert_eq!(hook.attempts(), 1);
    let intents = db.collection::<Document>(crate::models::security_effect_intent::COLLECTION_NAME);
    let logs = db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME);
    let filter = doc! {"event_type":"handover_accepted"};
    assert_eq!(logs.count_documents(filter.clone()).await.unwrap(), 0);
    let release = "nyxbot_gateway_release_review_required";
    assert_eq!(
        logs.count_documents(doc! {"event_type":release})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        intents
            .count_documents(doc! {"event.event_type":release})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        intents
            .count_documents(doc! {"event.event_type":"handover_accepted"})
            .await
            .unwrap(),
        2
    );
    for _ in 0..2 {
        relay::sweep(db, &b.f.state.encryption_keys).await.unwrap();
    }
    assert_eq!(logs.count_documents(filter).await.unwrap(), 2);
    assert_eq!(
        logs.count_documents(doc! {"event_type":release})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn combined_at_cap() {
    let b = Box::pin(Bundle::new(93)).await;
    let invitation = b.offer().await;
    let started = std::time::Instant::now();
    let receipt = b.accept(&invitation).await.unwrap().handover.unwrap();
    eprintln!(
        "96 item handover acceptance elapsed {:?}",
        started.elapsed()
    );
    assert_eq!(receipt.items.len(), 96);
}
#[tokio::test]
async fn combined_above_cap() {
    let b = Box::pin(Bundle::new(94)).await;
    assert!(matches!(
        b.preview(vec![]).await,
        Err(AppError::ValidationError(_))
    ));
}

#[tokio::test]
async fn combined_erasure_fences_both_parties() {
    for recipient in [true, false] {
        let b = Box::pin(Bundle::new(1)).await;
        let f = &b.f;
        let invitation = b.offer().await;
        let mut tx = f.state.db.client().start_session().await.unwrap();
        tx.start_transaction().await.unwrap();
        crate::services::erasure_admission::close_in_session(
            &f.state.db,
            if recipient { &f.recipient } else { &f.owner },
            &mut tx,
        )
        .await
        .unwrap();
        tx.commit_transaction().await.unwrap();
        assert!(b.accept(&invitation).await.is_err());
        b.unchanged().await;
    }
}
#[tokio::test]
async fn combined_concurrent_accept_and_withdraw() {
    let b = Box::pin(Bundle::new(1)).await;
    let invitation = b.offer().await;
    let (accept, withdraw) = tokio::join!(b.accept(&invitation), b.withdraw(&invitation));
    assert_ne!(accept.is_ok(), withdraw);
    if withdraw {
        b.unchanged().await;
    }
}
#[tokio::test]
async fn combined_gate_and_nyxbot_probe() {
    let b = Box::pin(Bundle::new(1)).await;
    let f = &b.f;
    let invitation = b.offer().await;
    f.enable(false).await;
    assert!(b.preview(vec![]).await.unwrap().blocked);
    assert!(b.accept(&invitation).await.is_err());
    flags::set_platform_override(
        &f.state.db,
        flags::COMBINED_OFFER,
        &flags::FlagTarget::Global,
        false,
        &f.owner,
    )
    .await
    .unwrap();
    assert!(
        !api::handover_authorization(State(f.state.clone()), f.sender())
            .await
            .unwrap()
            .0
            .can_transfer
    );
    assert!(b.withdraw(&invitation).await);
    let bot = team::ensure_nyxbot(&f.state.db, &f.owner).await.unwrap();
    let probe = api::authorization(
        State(f.state.clone()),
        f.sender(),
        Path((ResourceKind::Specialist, bot.id)),
    )
    .await
    .unwrap();
    assert!(!probe.can_transfer && probe.reason.is_some());
}
