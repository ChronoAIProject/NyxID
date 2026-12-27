use super::*;
use crate::{
    models::{
        assistant_agent, assistant_settings::AccessMode, guild_share::OwnerKind,
        service_billing::BillingMetric, usage_meter::CredentialClass,
    },
    services::{
        assistant_team_service as team,
        billing::{
            BillingIngress, BillingRouteContext, NodeIntent,
            owner_resolver::{BillingOwnerResolver, PaysFrom},
        },
        feature_flag_service as flags, key_service,
    },
};

// Start from a real workspace registration, then install the independent
// organization consent that publication will write.
pub(in crate::services::guild) async fn fixture()
-> (AppState, String, Arc<Remote>, tokio::task::JoinHandle<()>) {
    let (mut state, org, stub, server) = guild::sync::tests::fixture().await;
    state.billing = std::sync::Arc::new(crate::billing_integration_tests::billing_service(
        &state.db,
        std::sync::Arc::new(crate::billing_integration_tests::FakeLago::default()),
        0,
    ));
    let db = &state.db;
    stub.organization_owner.store(true, SeqCst);
    stub.shared.store(true, SeqCst);
    let agent = stub.agent.lock().unwrap().clone();
    let now = DateTime::now();
    for key in [flags::WORKSPACE_ORG_AGENTS_FLAG_KEY, "assistant:org-agents"] {
        db.collection::<Document>("feature_flag_overrides")
            .insert_one(doc! {
                "_id":key,"flag_key":key,"target_kind":"global","enabled":true,
                "created_at":now,"updated_at":now,"updated_by":"test"
            })
            .await
            .unwrap();
    }
    db.collection::<Document>("users")
        .update_one(doc! {"_id":&org}, doc! {"$set":{"user_type":"org"}})
        .await
        .unwrap();
    db.collection::<Document>(assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&agent},
            doc! {"$set":{"kind":"specialist","name":"atlas",
            "access_mode_override":"autopilot","grants.account_read":true,
            "grants.service_ids":["first","second"],"grants.platform_service_ids":["catalog","service"],
            "machine_node_ids":["private"],"saved_login_ids":["private"]}},
        )
        .await
        .unwrap();
    for id in ["first", "second"] {
        let service = crate::test_utils::test_user_service(
            id,
            &org,
            "service",
            "endpoint",
            Some("catalog"),
            None,
        );
        db.collection::<crate::models::user_service::UserService>(
            crate::models::user_service::COLLECTION_NAME,
        )
        .insert_one(service)
        .await
        .unwrap();
    }
    let specialist = team::agent(db, &org, &agent).await.unwrap();
    guild::organization::model::default_service(&state).await;
    let model_route = guild::organization::model::resolve(db, &specialist)
        .await
        .unwrap()
        .unwrap();
    let digest = guild::organization::grant_digest(&specialist).unwrap();
    let share = db
        .collection::<Share>(guild_share::COLLECTION_NAME)
        .find_one_and_update(
            doc! {"agent_id":agent},
            doc! {"$set":{
                "member_id":"","access":"workspace","organization":{
                    "model_route":bson::to_document(&model_route).unwrap(),"mode":"ask_every_time","requires_confirmation":false,"grant_digest":digest,"publication_id":Uuid::new_v4().to_string()
                }
            }},
        )
        .return_document(mongodb::options::ReturnDocument::After)
        .await
        .unwrap()
        .unwrap();
    assert!(guild::organization::eligible(db, &share).await.unwrap());
    (state, org, stub, server)
}

fn route(
    chat: &acks::ChatAuthority,
    ingress: BillingIngress,
    class: CredentialClass,
) -> BillingRouteContext {
    BillingRouteContext::new(
        ingress,
        Uuid::new_v4().to_string(),
        chat.user_id.clone(),
        chat.user_id.clone(),
        Some(chat.api_key_id.clone()),
        (class != CredentialClass::NyxidManagedMaster).then(|| "first".into()),
        Some("catalog".into()),
        Some("service".into()),
        NodeIntent::Direct,
        "bearer".into(),
        class,
        BillingMetric::Tokens,
        None,
        false,
    )
    .with_assistant_payer(Some(chat))
}

#[tokio::test]
async fn workspace_model_and_tool_routes_keep_the_organization_payer() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, org, _, server) = fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                assert_eq!(held.owner_kind, OwnerKind::Organization);
                let (_, thread) = start(&state, &Driver::default(), &held, &session).await;
                assert!(engine::get_public(db, &org, &thread.id).await.is_err());
                let key = key_service::get_api_key(db, &org, &thread.credential_api_key_id)
                    .await
                    .unwrap();
                let auth = Box::pin(crate::mw::auth::api_key_auth_user(
                    db, &key, None, None, None,
                ))
                .await
                .unwrap();
                assert_eq!(auth.user_id.to_string(), org);
                assert!(!auth.allow_all_nodes && auth.allowed_node_ids.is_empty());
                let access = auth.org_agent_access.unwrap();
                let work = access.workspace().unwrap();
                assert!(
                    !work.agent.grants.account_read
                        && work.agent.machine_node_ids.is_empty()
                        && work.agent.saved_login_ids.is_empty()
                );
                assert!(work.agent.memory.is_empty());
                let mut explicit = work.agent.clone();
                explicit.model = "nyxid/approved".into();
                explicit.model_choice = Some(explicit.model.clone());
                assert!(
                    guild::organization::bind_model(&thread, &explicit, &thread.model, false)
                        .is_err()
                );
                explicit.model_choice = None;
                assert!(
                    guild::organization::bind_model(&thread, &explicit, &thread.model, false)
                        .is_err()
                );
                assert!(
                    guild::organization::bind_model(&thread, &work.agent, "other", true).is_err()
                );
                let chat = auth.assistant_chat.unwrap();
                assert_eq!(
                    acks::effective_access_mode(db, &chat).await.unwrap(),
                    AccessMode::AskEveryTime
                );
                let mut wrong = route(&chat, BillingIngress::Proxy, CredentialClass::UserOwned);
                wrong.user_service_id = Some("outside".into());
                assert!(work.payer.check_route(db, &wrong).await.is_err());
                wrong.user_service_id = None;
                wrong.credential_class = CredentialClass::NyxidManagedMaster;
                wrong.catalog_service_id = Some("outside".into());
                assert!(work.payer.check_route(db, &wrong).await.is_err());
                let resolver = BillingOwnerResolver::new(db.clone());
                for (ingress, class) in [
                    (
                        BillingIngress::LlmGateway,
                        CredentialClass::NyxidManagedMaster,
                    ),
                    (BillingIngress::LlmProvider, CredentialClass::UserOwned),
                    (
                        BillingIngress::Proxy,
                        CredentialClass::AgentOverrideUserOwned,
                    ),
                    (BillingIngress::Mcp, CredentialClass::NoAuth),
                ] {
                    let ctx = route(&chat, ingress, class);
                    let payer = ctx.workspace.as_ref().unwrap();
                    payer.check_route(db, &ctx).await.unwrap();
                    let owner = resolver
                        .resolve_for_assistant_execution(&org, &org, class, Some(&access))
                        .await
                        .unwrap();
                    assert_eq!(owner.owner_id, org);
                    assert_eq!(
                        owner.pays,
                        PaysFrom::OrgWallet {
                            org_id: org.clone()
                        }
                    );
                    for (actor, target) in [("member", org.as_str()), (org.as_str(), "member")] {
                        assert!(
                            resolver
                                .resolve_for_assistant_execution(
                                    actor,
                                    target,
                                    class,
                                    Some(&access)
                                )
                                .await
                                .is_err()
                        );
                    }
                }
                let publication = db
                    .collection::<Share>(guild_share::COLLECTION_NAME)
                    .find_one(doc! {"agent_id":&held.agent_id})
                    .await
                    .unwrap()
                    .unwrap()
                    .organization
                    .unwrap()
                    .publication_id
                    .unwrap();
                for (collection, filter, change, restore) in [
                    (
                        "users",
                        doc! {"_id":&org},
                        doc! {"is_active":false},
                        doc! {"is_active":true},
                    ),
                    (
                        "feature_flag_overrides",
                        doc! {"_id":flags::WORKSPACE_ORG_AGENTS_FLAG_KEY},
                        doc! {"enabled":false},
                        doc! {"enabled":true},
                    ),
                    (
                        assistant_agent::COLLECTION_NAME,
                        doc! {"_id":&held.agent_id},
                        doc! {"grants.service_ids":["other"]},
                        doc! {"grants.service_ids":["first","second"]},
                    ),
                    (
                        guild_share::COLLECTION_NAME,
                        doc! {"agent_id":&held.agent_id},
                        doc! {"organization.publication_id":null},
                        doc! {"organization.publication_id":&publication},
                    ),
                    (
                        guild_share::COLLECTION_NAME,
                        doc! {"agent_id":&held.agent_id},
                        doc! {"organization.publication_id":Uuid::new_v4().to_string()},
                        doc! {"organization.publication_id":&publication},
                    ),
                    (
                        guild_share::COLLECTION_NAME,
                        doc! {"agent_id":&held.agent_id},
                        doc! {"organization.requires_confirmation":true},
                        doc! {"organization.requires_confirmation":false},
                    ),
                ] {
                    let rows = db.collection::<Document>(collection);
                    rows.update_one(filter.clone(), doc! {"$set":change})
                        .await
                        .unwrap();
                    assert!(work.payer.validate(db, &org, &org).await.is_err());
                    rows.update_one(filter, doc! {"$set":restore})
                        .await
                        .unwrap();
                    work.payer.validate(db, &org, &org).await.unwrap();
                }
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_async_call_cannot_borrow_a_later_turn() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, org, _, server) = fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                let chat = acks::chat_for_conversation(db, &thread)
                    .await
                    .unwrap()
                    .unwrap();
                let mut ctx = route(&chat, BillingIngress::Mcp, CredentialClass::UserOwned);
                let proof = ctx.workspace.clone().unwrap();
                let key = &thread.credential_api_key_id;
                let turn = row.turn_id.as_deref().unwrap();
                assert!(proof.bound(&thread.id, turn, key));
                assert!(!proof.bound(&thread.id, "other", key));
                assert!(!proof.bound(&thread.id, turn, "other"));
                ctx.turn_usage.as_mut().unwrap().turn_id = "other".into();
                assert!(proof.check_route(db, &ctx).await.is_err());
                jobs(db)
                    .update_one(doc! {"_id":&row.id}, doc! {"$inc":{"epoch":1}})
                    .await
                    .unwrap();
                assert!(proof.validate(db, &org, &org).await.is_err());
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

use crate::{
    models::{
        credits::Credits,
        usage_meter::{self, PoolAttemptAccounting, UsageMeterRow},
    },
    services::billing,
};

pub(super) async fn priced(
    db: &Database,
    thread: &AssistantConversation,
    balance: i64,
) -> BillingRouteContext {
    let chat = acks::chat_for_conversation(db, thread)
        .await
        .unwrap()
        .unwrap();
    let ctx = route(
        &chat,
        BillingIngress::LlmGateway,
        CredentialClass::NyxidManagedMaster,
    );
    let ctx = billing::workspace_tariff(db, &thread.user_id, balance, ctx).await;
    ctx.workspace
        .as_ref()
        .unwrap()
        .check_route(db, &ctx)
        .await
        .unwrap();
    ctx
}

#[tokio::test]
async fn workspace_platform_tariff_and_pool_attempts_keep_the_organization() {
    registration::TEST_READY.scope((),Box::pin(async{
        let (state,org,_,server)=fixture().await;
        let db=&state.db;
        let (held,session)=ready(&state).await;
        let (row,thread)=start(&state,&Driver::default(),&held,&session).await;
        let ctx=priced(db,&thread,10_000_000).await;
        let hold=billing::workspace_reserve(db,&ctx).await.unwrap();
        assert_eq!(hold.owner_id,org);
        assert!(hold.layers.len()>1 && hold.total_reserved_credits>Credits::ZERO);
        let chat=acks::chat_for_conversation(db,&thread).await.unwrap().unwrap();
        let pool_id=Uuid::new_v4().to_string();
        for attempt in 1..=2 {
            let mut pool=route(&chat,BillingIngress::Proxy,CredentialClass::UserOwned).with_platform_metering(true);
            let member=if attempt==1 {"first"}else{"second"}.to_owned();
            pool.user_service_id=Some(member.clone());
            pool.pool_attempt=Some(PoolAttemptAccounting{
                pool_id:pool_id.clone(),member_id:member,attempt,
                lease_until:Utc::now()+chrono::TimeDelta::minutes(1),
                outcome:None,completion_cause:None,
            });
            pool.workspace.as_ref().unwrap().check_route(db,&pool).await.unwrap();
            let hold=billing::workspace_reserve(db,&pool).await.unwrap();
            assert_eq!(hold.owner_id,org);
            assert_eq!(hold.total_reserved_credits,Credits::from_pico(2).unwrap());
        }
        let rows=db.collection::<UsageMeterRow>(usage_meter::COLLECTION_NAME);
        let identity=ctx.workspace.unwrap().usage();
        assert_eq!(identity.receipt,row.id);
        let count=rows.count_documents(doc!{"billing_owner_id":&org,"actor_user_id":&org,"workspace_execution":bson::to_document(identity.as_ref()).unwrap()}).await.unwrap();
        assert_eq!(count,hold.layers.len() as u64+2);
        assert_eq!(rows.count_documents(doc!{}).await.unwrap(),count);
        server.abort();
        db.drop().await.unwrap();
    })).await;
}

#[tokio::test]
async fn workspace_reservation_charges_only_the_organization_and_rejects_rebinding() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, org, _, server) = fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                let mut ctx = priced(db, &thread, 10_000_000).await;
                let reserved = billing::workspace_reserve(db, &ctx).await.unwrap();
                let wallets =
                    db.collection::<crate::models::billing_wallet::BillingWallet>("billing_wallet");
                let loaded = wallets
                    .find_one(doc! {"owner_id":&org})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(loaded.reserved_credits, reserved.total_reserved_credits);
                assert!(
                    billing::meter::has_complete_funded_meter(db, &ctx)
                        .await
                        .unwrap()
                );
                let mut rebound = ctx.clone();
                rebound.workspace = None;
                assert!(
                    billing::meter::complete_meter_funding(db, &rebound)
                        .await
                        .is_err()
                );
                jobs(db)
                    .update_one(doc! {"_id":&row.id}, doc! {"$inc":{"epoch":1}})
                    .await
                    .unwrap();
                ctx.billing_request_id = Uuid::new_v4().to_string();
                assert!(billing::workspace_reserve(db, &ctx).await.is_err());
                assert_eq!(
                    wallets
                        .find_one(doc! {"owner_id":org})
                        .await
                        .unwrap()
                        .unwrap()
                        .reserved_credits,
                    loaded.reserved_credits
                );
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_turn_and_continuation_use_the_same_organization() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, org, stub, server) = fixture().await;
                let db = &state.db;
                let driver = Driver::default();
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &driver, &held, &session).await;
                response(db, &thread).await;
                let mut ctx = priced(db, &thread, 0).await;
                let memberships = db.collection::<Document>("org_memberships");
                memberships
                    .insert_one(doc! {"org_user_id":&org,"member_user_id":"departing",
                    "role":"member","created_at":DateTime::now()})
                    .await
                    .unwrap();
                assert!(matches!(
                    billing::workspace_reserve(db, &ctx).await,
                    Err(AppError::InsufficientCredits)
                ));
                assert!(
                    !guild::credit::ready(&state.billing, db, COLLECTION_NAME, &row.id, &org)
                        .await
                        .unwrap()
                );
                let row = store::owned(db, &row).await.unwrap();
                assert!(row.credit_wait && row.card.is_none() && !row.answered);
                Box::pin(remote::settle(&state, db, &row, Some(authorization::WAIT)))
                    .await
                    .unwrap();
                assert_eq!(
                    stub.finishes.lock().unwrap()[0].1["until"]["reason"],
                    guild::credit::PUBLIC_WAIT
                );
                assert_eq!(
                    jobs(db)
                        .count_documents(doc! {"active":true})
                        .await
                        .unwrap(),
                    0
                );
                assert!(!guild::credit::signal(db, Some("other")).await.unwrap());
                assert!(store::acquire(db, &row.runtime_id).await.unwrap().is_none());
                let amount = Credits::from_whole(10_000_000);
                let wallets = db.collection::<Document>("billing_wallet");
                wallets
                    .update_one(
                        doc! {"owner_id":&org},
                        doc! {"$set":{"balance_credits":amount,"reserved_credits":amount}},
                    )
                    .await
                    .unwrap();
                memberships
                    .delete_one(doc! {"org_user_id":&org,"member_user_id":"departing"})
                    .await
                    .unwrap();
                let (one, two) = tokio::join!(
                    guild::credit::signal(db, Some(&org)),
                    guild::credit::signal(db, Some(&org))
                );
                assert_ne!(one.unwrap(), two.unwrap());
                Box::pin(authorization::resume(&state, db, &acquire(&state).await))
                    .await
                    .unwrap();
                assert!(stub.resumes.lock().unwrap().is_empty());
                wallets
                    .update_one(
                        doc! {"owner_id":&org},
                        doc! {"$set":{"reserved_credits":Credits::ZERO}},
                    )
                    .await
                    .unwrap();
                // No signal on release. Advance only this waiter's backstop.
                jobs(db)
                    .update_one(doc! {"_id":&row.id}, doc! {"$currentDate":{"due_at":true}})
                    .await
                    .unwrap();
                Box::pin(authorization::resume(&state, db, &acquire(&state).await))
                    .await
                    .unwrap();
                assert_eq!(stub.resumes.lock().unwrap()[0]["run_id"], id("run"));
                reoffer(&state, &stub, 2, 2).await;
                let next = store::reserve(db, &acquire(&state).await)
                    .await
                    .unwrap()
                    .unwrap();
                let directory = Directory::connect(&state).await.ok().unwrap();
                let next = remote::claim(&state, db, &next, &directory)
                    .await
                    .unwrap()
                    .unwrap();
                let next = recovery::prepare(db, &next).await.unwrap();
                assert!(next.credit_resume && next.resumed_card.is_none());
                let lease = remote::Session::resume(&state, db, &next)
                    .await
                    .unwrap()
                    .unwrap();
                let (next, continued) = start(&state, &driver, &next, &lease).await;
                assert_eq!(thread.id, continued.id);
                assert_ne!(
                    thread.credential_api_key_id,
                    continued.credential_api_key_id
                );
                assert!(next.credit_resume && next.approved_call.is_none());
                assert_eq!(
                    jobs(db)
                        .count_documents(
                            doc! {"admitted_at":{"$type":"date"},"continuation":{"$ne":true}}
                        )
                        .await
                        .unwrap(),
                    2
                );
                assert!(
                    ctx.workspace
                        .as_ref()
                        .unwrap()
                        .check_route(db, &ctx)
                        .await
                        .is_err()
                );
                let chat = acks::chat_for_conversation(db, &continued)
                    .await
                    .unwrap()
                    .unwrap();
                ctx = ctx.with_assistant_payer(Some(&chat));
                ctx.api_key_id = Some(chat.api_key_id.clone());
                ctx.billing_request_id = Uuid::new_v4().to_string();
                ctx.workspace
                    .as_ref()
                    .unwrap()
                    .check_route(db, &ctx)
                    .await
                    .unwrap();
                assert_eq!(
                    billing::workspace_reserve(db, &ctx).await.unwrap().owner_id,
                    org
                );
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_payment_review_suspension_and_missing_billing_wait_during_a_run() {
    use guild::credit::{self, Reason};
    registration::TEST_READY.scope((),Box::pin(async {
        for (reason,missing_wallet) in [(Reason::Suspended,false),(Reason::Review,false),(Reason::Setup,false),(Reason::Setup,true)] {
            let (state,org,stub,server)=fixture().await;
            let db=&state.db;
            let (held,session)=ready(&state).await;
            let (row,thread)=start(&state,&Driver::default(),&held,&session).await;
            response(db,&thread).await;
            let ctx=priced(db,&thread,10_000_000).await;
            let wallets=db.collection::<Document>("billing_wallet");
            let wallet=wallets.find_one(doc!{"owner_id":&org}).await.unwrap().unwrap();
            let members=db.collection::<Document>("org_memberships");
            for role in ["admin","member"] {
                members.insert_one(doc!{"org_user_id":&org,"member_user_id":role,"role":role,
                    "created_at":DateTime::now()}).await.unwrap();
            }
            let fields=match reason {
                Reason::Review=>doc!{"stripe_enrollment":{"stripe_account_id":"account","stripe_customer_id":"customer",
                    "lago_wallet_id":"wallet","lago_subscription_id":"subscription","plan_code":"prepaid","reversal_holds":["purchase"]}},
                Reason::Suspended=>doc!{"suspended":true},
                Reason::Setup=>doc!{"lago_subscription_id":null},
                _=>unreachable!()
            };
            assert!(!credit::active(db,&row.runtime_id).await.unwrap());

            if missing_wallet {
                wallets.delete_one(doc!{"owner_id":&org}).await.unwrap();
            } else {
                wallets.update_one(doc!{"owner_id":&org},doc!{"$set":fields}).await.unwrap();
            }
            let Err(error) = billing::workspace_reserve(db,&ctx).await else {panic!("unexpected reservation")};
            if reason==Reason::Setup {
                assert!(matches!(error,AppError::BillingNotConfigured(_)));
            } else {
                assert_eq!(Reason::from_error(&error),Some(reason));
            }
            let held=store::owned(db,&row).await.unwrap();
            assert_eq!(held.credit_reason.as_deref(),Some(reason.code()));
            assert!(held.credit_wait && credit::active(db,&row.runtime_id).await.unwrap());
            assert!(!credit::ready(&state.billing,db,COLLECTION_NAME,&held.id,&org).await.unwrap());
            let notices=db.collection::<Document>(crate::services::assistant_service_execution::COLLECTION);
            assert_eq!(notices.count_documents(doc!{"organization":&org,"reason":reason.code(),"user_id":"admin"}).await.unwrap(),1);
            assert_eq!(notices.count_documents(doc!{"organization":&org,"user_id":"member"}).await.unwrap(),0);
            Box::pin(remote::settle(&state,db,&held,Some(authorization::WAIT))).await.unwrap();
            assert_eq!(stub.finishes.lock().unwrap()[0].1["until"]["reason"],credit::PUBLIC_WAIT);
            wallets.replace_one(doc!{"owner_id":&org},wallet).upsert(true).await.unwrap();
            let (a,b)=tokio::join!(credit::signal(db,Some(&org)),credit::signal(db,Some(&org)));
            assert_ne!(a.unwrap(),b.unwrap());
            let (a,b)=tokio::join!(store::acquire(db,&row.runtime_id),store::acquire(db,&row.runtime_id));
            let (a,b)=(a.unwrap(),b.unwrap());
            assert_ne!(a.is_some(),b.is_some());
            Box::pin(authorization::resume(&state,db,&a.or(b).unwrap())).await.unwrap();
            assert_eq!(stub.resumes.lock().unwrap().len(),1);
            assert!(!credit::active(db,&row.runtime_id).await.unwrap());
            server.abort();
            db.drop().await.unwrap();
        }
    })).await;
}

#[tokio::test]
async fn workspace_deposit_after_failed_reservation_before_waiter_needs_no_second_signal() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                response(db, &thread).await;
                let ctx = priced(db, &thread, 0).await;
                let refused = guild::credit::DEPOSIT_BEFORE_WAIT
                    .scope((), Box::pin(billing::workspace_reserve(db, &ctx)))
                    .await;
                assert!(matches!(refused, Err(AppError::InsufficientCredits)));
                let held = store::owned(db, &row).await.unwrap();
                Box::pin(remote::settle(&state, db, &held, Some(authorization::WAIT)))
                    .await
                    .unwrap();
                Box::pin(authorization::resume(&state, db, &acquire(&state).await))
                    .await
                    .unwrap();
                assert_eq!(stub.resumes.lock().unwrap().len(), 1);
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_public_skill_requires_reviewed_pins_public_dependencies_and_the_live_job() {
    use crate::models::downstream_service;
    use crate::services::agent_skill_service::source_fixture;
    use guild::organization::skills;
    use sha2::{Digest, Sha256};
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    registration::TEST_READY.scope((), Box::pin(async {
        let (state,org,stub,server) = fixture().await;
        let db=&state.db;
        let id = stub.agent.lock().unwrap().clone();
        let api = MockServer::start().await;
        let mut service=crate::test_utils::test_auto_connected_catalog_service();
        service.slug="ornn-api".into();
        service.base_url=api.uri();
        let catalog=service.id.clone();
        db.collection::<downstream_service::DownstreamService>(downstream_service::COLLECTION_NAME)
            .insert_one(service).await.unwrap();
        let bytes = source_fixture::archive();
        let hash=hex::encode(Sha256::digest(&bytes));
        let root=Uuid::new_v4().to_string();
        let restricted=Uuid::new_v4().to_string();
        let leaf=Uuid::new_v4().to_string();
        let pin=|guid:&str,name:&str| json!({"source":"ornn","skill_id":guid,"version":"1.0","name":name,"sha256":hash});
        let mut public=pin(&root,"public-guide");
        let private=pin(&restricted,"restricted-guide");
        let dep=pin(&leaf,"leaf");
        public["dependencies"]=json!([dep]);
        let agents=db.collection::<Document>(assistant_agent::COLLECTION_NAME);
        agents.update_one(doc!{"_id":&id},doc!{"$set":{"skills":bson::to_bson(&json!([public,private])).unwrap()}}).await.unwrap();
        let profile=team::agent(db,&org,&id).await.unwrap();
        for (guid,name,private) in [(&root,"public-guide",false),(&restricted,"restricted-guide",true),(&leaf,"leaf",false)] {
            Mock::given(method("GET")).and(path(format!("/api/v1/skills/{guid}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"guid":guid,"version":"1.0",
                    "skillHash":hash,"name":name,"isPrivate":private}}))).mount(&api).await;
        }
        Mock::given(method("GET")).and(path(format!("/api/v1/skills/{root}/versions/1.0/download")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes)).mount(&api).await;
        let approved=skills::selection(db,&profile).await;
        assert_eq!(approved.len(),1);
        assert_eq!(skills::excluded(&profile,&approved),vec!["restricted-guide"]);
        let mut scoped=profile.clone();
        scoped.operation_scopes.insert(catalog,crate::models::agent_operation_scope::AgentOperationScope{
            revision:1,catalog_service_id:None,operations:vec![]
        });
        assert!(skills::selection(db,&scoped).await.is_empty());
        let shares=db.collection::<Share>(guild_share::COLLECTION_NAME);
        let mut share=shares.find_one(doc!{"agent_id":&id}).await.unwrap().unwrap();
        assert!(guild::organization::specialist(db,&share).await.unwrap().unwrap().skills.is_empty());
        share.show_skills=true;
        share.organization.as_mut().unwrap().public_skills.clone_from(&approved);
        let card=guild::card::load(db,&share,profile.name.clone()).await.unwrap().unwrap();
        assert_eq!(card.skills,vec!["public-guide"]);
        shares.update_one(doc!{"_id":&share.id},doc!{"$set":{"organization.public_skills":&approved}}).await.unwrap();
        let (held,session)=ready(&state).await;
        let (row,thread)=start(&state,&Driver::default(),&held,&session).await;
        let chat=acks::chat_for_conversation(db,&thread).await.unwrap().unwrap();
        let read=|skill:String| {
            let (state,chat)=(&state,&chat);
            async move { Box::pin(crate::handlers::agent_skills::dispatch(state,chat,"skill_read",&json!({"skill":skill}))).await }
        };
        assert!(read(restricted).await.is_err());
        let (data,error)=read(root.clone()).await.unwrap();
        assert!(!error);
        assert_eq!(data["archive_sha256"],hash);
        assert!(api.received_requests().await.unwrap().iter().all(|r|
            !r.headers.contains_key("authorization") && !r.headers.contains_key("cookie")));
        let hidden=Mock::given(method("GET")).and(path(format!("/api/v1/skills/{leaf}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"guid":leaf,
                "name":"leaf","version":"1.0","skillHash":hash,"isPrivate":true}})))
            .with_priority(1).mount_as_scoped(&api).await;
        assert!(read(root.clone()).await.is_err());
        assert!(skills::selection(db,&profile).await.is_empty());
        drop(hidden);
        let mut changed=profile.clone();
        changed.skills[0].version="1.1".into();
        skills::restrict(&mut changed,&approved);
        assert!(changed.skills.is_empty());
        jobs(db).update_one(doc!{"_id":&row.id},doc!{"$inc":{"epoch":1}}).await.unwrap();
        assert!(read(root).await.is_err());
        server.abort();
        db.drop().await.unwrap();
    })).await;
}

#[tokio::test]
async fn workspace_managed_tool_checks_organization_funding_before_dispatch() {
    use crate::services::managed_execution_service as managed;
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, org, _, server) = fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                let chat = acks::chat_for_conversation(db, &thread)
                    .await
                    .unwrap()
                    .unwrap();
                billing::workspace_wallet(db, &org, 0).await;
                for (code, pico) in [("test_input", 2), ("test_output", 3), ("test_cache", 1)] {
                    let mut rate = crate::billing_integration_tests::rate(code, Utc::now());
                    rate.credits_per_unit_pico = Some(pico);
                    rate.credits_per_unit_micros = 0;
                    db.collection("billing_rate_cache")
                        .insert_one(rate)
                        .await
                        .unwrap();
                }
                let ctx = BillingRouteContext::new(
                    BillingIngress::Mcp,
                    Uuid::new_v4().to_string(),
                    org.clone(),
                    org.clone(),
                    Some(chat.api_key_id.clone()),
                    Some("first".into()),
                    Some("catalog".into()),
                    Some("telnyx-test".into()),
                    NodeIntent::Direct,
                    "bearer".into(),
                    CredentialClass::NyxidManagedMaster,
                    BillingMetric::InputTokens,
                    Some(&managed::tests::config()),
                    false,
                )
                .with_request_body(Some(b"{}"))
                .with_assistant_payer(Some(&chat));
                let error = Box::pin(managed::prepare(
                    db,
                    &state.billing,
                    ctx,
                    &"a".repeat(64),
                    &"b".repeat(64),
                ))
                .await
                .err();
                assert!(
                    matches!(error, Some(AppError::InsufficientCredits)),
                    "{error:?}"
                );
                assert!(store::owned(db, &row).await.unwrap().credit_wait);
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}

#[tokio::test]
async fn workspace_missing_tool_price_does_not_park_a_funded_model() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, _, server) = fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                let mut ctx = priced(db, &thread, 1_000_000).await;
                ctx.ingress = BillingIngress::Mcp;
                db.collection::<Document>("billing_rate_cache")
                    .delete_many(doc! {})
                    .await
                    .unwrap();
                let error = Box::pin(state.billing.open(&ctx)).await.unwrap_err();
                assert!(
                    matches!(&error,AppError::Forbidden(text) if text.contains("tool")),
                    "{error:?}"
                );
                assert!(!store::owned(db, &row).await.unwrap().credit_wait);
                let other = crate::billing_integration_tests::billing_service(
                    db,
                    Arc::new(crate::billing_integration_tests::FakeLago::other_plan()),
                    0,
                );
                let error = Box::pin(other.open(&ctx)).await.unwrap_err();
                assert!(
                    matches!(&error, AppError::Forbidden(text) if text.contains("tool")),
                    "{error:?}"
                );
                assert!(!store::owned(db, &row).await.unwrap().credit_wait);
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}

#[tokio::test]
async fn workspace_stale_price_is_transient_and_recheck_needs_a_fresh_quote() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, org, _, server) = fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                let ctx = priced(db, &thread, 1_000_000).await;
                let rates = db.collection::<Document>("billing_rate_cache");
                rates
                    .update_many(
                        doc! {},
                        doc! {"$set":{"synced_at":DateTime::from_millis(1)}},
                    )
                    .await
                    .unwrap();
                let error = Box::pin(state.billing.open(&ctx)).await.unwrap_err();
                assert!(
                    matches!(error, AppError::BillingProviderUnavailable(_)),
                    "{error:?}"
                );
                let paused = store::owned(db, &row).await.unwrap();
                assert_eq!(paused.credit_reason.as_deref(), Some("provider_retry"));
                let check =
                    || guild::credit::ready(&state.billing, db, COLLECTION_NAME, &row.id, &org);
                assert!(!check().await.unwrap());
                rates
                    .update_many(doc! {}, doc! {"$currentDate":{"synced_at":true}})
                    .await
                    .unwrap();
                let other = crate::billing_integration_tests::billing_service(
                    db,
                    Arc::new(crate::billing_integration_tests::FakeLago::other_plan()),
                    0,
                );
                assert!(
                    !guild::credit::ready(&other, db, COLLECTION_NAME, &row.id, &org)
                        .await
                        .unwrap()
                );
                assert!(check().await.unwrap());
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}
