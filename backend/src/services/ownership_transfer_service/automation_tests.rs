use super::*;
use crate::{
    errors::AppResult,
    handlers::admin_ownership as api,
    models::{
        ownership_transfer::{PENDING_COLLECTION_NAME, PendingTransfer},
        trigger::{
            COLLECTION_NAME as TRIGGERS, Trigger, TriggerDelivery, TriggerStatus,
            TriggerVerification,
        },
        trigger_run::{COLLECTION_NAME as RUNS, RunOutcome, TriggerRun},
        trigger_schedule::{
            AutomationPolicyReset, ConfirmationPolicy, DeliverTo, IntervalUnit, ScheduleKind,
            ScheduleSpec, ThreadPolicy, TriggerSource,
        },
    },
    services::{
        assistant_team_service as team, feature_flag_service as flags,
        trigger_schedule as schedules, trigger_service as triggers,
    },
};
use axum::{
    Json,
    extract::{Path, State},
};

#[tokio::test]
async fn post_transfer_erasure_is_scoped_to_each_owner() {
    for sender in [true, false] {
        let (f, t) = setup(
            if sender {
                "automation_erase_source"
            } else {
                "automation_erase_target"
            },
            false,
        )
        .await;
        let row = offer(&f, &t.id).await;
        let run = schedules::enqueue_now(&f.db, &t).await.unwrap();
        finish(&f, &run.id).await;
        let id = accept(&f, &row).await.unwrap();
        assert_eq!(run_count(&f, &f.owner).await, 1);
        let departing = if sender { &f.owner } else { &f.admin };
        Box::pin(test_utils::accept_and_process_owner_erasure(
            &f.db,
            departing,
            crate::services::admin_user_service::ACCOUNT_DELETION_POLICY_VERSION,
        ))
        .await
        .unwrap();
        let destination =
            f.db.collection::<Trigger>(TRIGGERS)
                .find_one(doc! {"_id":&id,"user_id":&f.admin})
                .await
                .unwrap();
        assert_eq!(destination.is_some(), sender);
        let history =
            f.db.collection::<TriggerRun>(RUNS)
                .find_one(doc! {"_id":run.id,"trigger_id":t.id,"user_id":&f.owner})
                .await
                .unwrap();
        assert_eq!(history.is_some(), !sender);
    }
}

#[tokio::test]
async fn setup_refuses_accessible_organization_and_shared_specialists() {
    use crate::services::shared_agent_service as sharing;
    let (f, t) = setup("automation_personal_agent", false).await;
    let row = offer(&f, &t.id).await;
    let copy = get(&f, &accept(&f, &row).await.unwrap()).await;
    sharing::ensure_indexes(&f.db).await.unwrap();
    for flag in ["assistant:org-agents", sharing::FLAG] {
        flags::set_platform_override(&f.db, flag, &flags::FlagTarget::Global, true, &f.admin)
            .await
            .unwrap();
    }
    f.db.collection(crate::models::org_membership::COLLECTION_NAME)
        .insert_one(test_utils::test_membership(
            &f.destination,
            &f.admin,
            OrgRole::Admin,
            None,
        ))
        .await
        .unwrap();
    for org in [true, false] {
        let owner = if org { &f.destination } else { &f.owner };
        let (agent, _) = Box::pin(team::create_specialist_for(
            &f.db,
            &std::sync::Arc::new(fixtures::staged_keys()),
            if org { &f.admin } else { owner },
            owner,
            team::CreateRequest {
                machines: None,
                logins: None,
                name: if org {
                    "org-researcher"
                } else {
                    "shared-researcher"
                }
                .into(),
                description: "Research".into(),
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
        if !org {
            let recipient =
                f.db.collection::<User>(USERS)
                    .find_one(doc! {"_id":&f.admin})
                    .await
                    .unwrap()
                    .unwrap();
            Box::pin(sharing::update(
                &f.db,
                owner,
                &agent.id,
                serde_json::from_value(serde_json::json!({
                    "expected_version":0,"enabled":true,"shared_access":{},
                    "audience":[{"subject_kind":"person","email":recipient.email,"role":"user"}]
                }))
                .unwrap(),
                true,
            ))
            .await
            .unwrap();
        }
        let mut delivery = copy.delivery.clone();
        let TriggerDelivery::Assistant { agent_id, .. } = &mut delivery else {
            panic!()
        };
        *agent_id = agent.id;
        triggers::validate_associations(&f.db, &f.admin, None, &delivery)
            .await
            .unwrap();
        let result = triggers::update(
            &f.db,
            &fixtures::staged_keys(),
            &copy,
            triggers::UpdateInput {
                delivery: Some(delivery),
                status: None,
                ..resume()
            },
        )
        .await;
        assert!(matches!(result,Err(AppError::Conflict(reason)) if reason.contains("own agents")));
        assert!(get(&f, &copy.id).await.delivery == copy.delivery);
    }
}

#[tokio::test]
async fn unavailable_recipient_session_is_an_authorization_error() {
    let (f, t) = setup("automation_session", false).await;
    let row = offer(&f, &t.id).await;
    let mut person = auth(&f, &f.admin).await;
    person.session_id = Some(Uuid::new_v4());
    let result = Box::pin(api::accept(
        State(test_utils::test_app_state(f.db.clone())),
        person,
        Path(row.invitation_id),
        None,
    ))
    .await;
    assert!(
        matches!(result,Err(AppError::Forbidden(message)) if message.contains("recipient session"))
    );
}

const KIND: ResourceKind = ResourceKind::Automation;

async fn setup(label: &str, webhook: bool) -> (Fixture, Trigger) {
    let f = fixture(label).await;
    crate::services::security_readiness_service::ready_test_replica(&f.db).await;
    flags::set_platform_override(
        &f.db,
        flags::AUTOMATION_TRANSFER,
        &flags::FlagTarget::Global,
        true,
        &f.admin,
    )
    .await
    .unwrap();
    let bot = team::ensure_nyxbot(&f.db, &f.owner).await.unwrap();
    let t = triggers::create(
        &f.db,
        &fixtures::staged_keys(),
        triggers::CreateInput {
            label: "Morning report".into(),
            user_id: f.owner.clone(),
            user_service_id: None,
            setup_watch_id: None,
            source: if webhook {
                TriggerSource::Webhook
            } else {
                TriggerSource::Schedule
            },
            verification: if webhook {
                TriggerVerification::HmacSha256 {
                    header_name: "X-Signature".into(),
                }
            } else {
                TriggerVerification::Schedule
            },
            schedule: (!webhook).then(|| ScheduleSpec {
                timing: ScheduleKind::Every {
                    amount: 1,
                    unit: IntervalUnit::Days,
                    anchor: Utc::now(),
                },
                start: None,
                end: None,
                max_runs: Some(10),
                grace_seconds: None,
            }),
            overlap: Default::default(),
            delivery: TriggerDelivery::Assistant {
                agent_id: bot.id,
                thread_policy: Some(ThreadPolicy::Dedicated),
                instruction: "Summarize changes".into(),
                confirmation_policy: Default::default(),
                deliver_to: DeliverTo::Thread,
            },
        },
    )
    .await
    .unwrap()
    .trigger;
    (f, t)
}

async fn auth(f: &Fixture, person: &str) -> crate::mw::auth::AuthUser {
    let mut auth = test_utils::test_auth_user(person);
    let id = Uuid::new_v4();
    f.db.collection::<Document>(crate::models::session::COLLECTION_NAME)
        .insert_one(doc!{"_id":id.to_string(),"user_id":person,"revoked":false,"expires_at":schedules::date(Utc::now()+chrono::Duration::hours(1))}).await.unwrap();
    auth.session_id = Some(id);
    auth
}

async fn review(f: &Fixture, id: &str, dest: &str) -> AppResult<TransferPreview> {
    Box::pin(preview_with_platform(
        &f.db,
        None,
        &f.owner,
        None,
        true,
        KIND,
        id,
        dest,
        10,
        crate::services::ownership_transfer_access::OwnershipPlatformAccess::Absent,
        &Default::default(),
    ))
    .await
}

async fn offer(f: &Fixture, id: &str) -> PendingTransfer {
    let p = review(f, id, &f.admin).await.unwrap();
    assert!(p.blockers.is_empty());
    let request = Uuid::new_v4().to_string();
    let _ = Box::pin(api::transfer(
        State(test_utils::test_app_state(f.db.clone())),
        auth(f, &f.owner).await,
        Path((KIND, id.into())),
        Json(api::TransferRequest {
            include_memory: None,
            new_owner_user_id: f.admin.clone(),
            request_id: request.clone(),
            expected_version: p.version,
        }),
    ))
    .await
    .unwrap();
    f.db.collection::<PendingTransfer>(PENDING_COLLECTION_NAME)
        .find_one(doc! {"_id":request})
        .await
        .unwrap()
        .unwrap()
}

async fn accept(f: &Fixture, row: &PendingTransfer) -> AppResult<String> {
    let mut state = test_utils::test_app_state(f.db.clone());
    state.encryption_keys = std::sync::Arc::new(fixtures::staged_keys());
    let Json(result) = Box::pin(api::accept(
        State(state),
        auth(f, &f.admin).await,
        Path(row.invitation_id.clone()),
        None,
    ))
    .await?;
    Ok(result.destination_automation_id.unwrap())
}

async fn get(f: &Fixture, id: &str) -> Trigger {
    f.db.collection::<Trigger>(TRIGGERS)
        .find_one(doc! {"_id":id})
        .await
        .unwrap()
        .unwrap()
}

fn resume() -> triggers::UpdateInput {
    triggers::UpdateInput {
        status: Some(TriggerStatus::Active),
        overlap: None,
        label: None,
        delivery: None,
        schedule: None,
    }
}

#[tokio::test]
async fn schedule_one_publication_and_replay() {
    let (f, t) = setup("automation_schedule", false).await;
    f.db.collection::<Document>(TRIGGERS).update_one(doc!{"_id":&t.id},doc!{"$set":{"schedule_state.occurrences":3,"schedule_state.dedicated_thread_id":"private"}}).await.unwrap();
    let row = offer(&f, &t.id).await;
    let card = automation::incoming(&f.db, &row, &f.admin).await.unwrap();
    assert_eq!(
        serde_json::to_value(card).unwrap()["instruction"],
        "Summarize changes"
    );
    let (one, two) = tokio::join!(accept(&f, &row), accept(&f, &row));
    let id = one.unwrap();
    assert_eq!(two.unwrap(), id);
    assert_ne!(t.id, id);
    let copy = get(&f, &id).await;
    assert_eq!(copy.user_id, f.admin);
    assert_eq!(copy.status, TriggerStatus::Disabled);
    assert_eq!(
        copy.schedule_state.pause_reason.as_deref(),
        Some("ownership_transferred")
    );
    assert!(
        copy.schedule_state
            .transfer_setup
            .as_ref()
            .unwrap()
            .was_active
    );
    assert_eq!(copy.schedule_state.occurrences, 3);
    assert!(
        copy.schedule_state.last_run.is_none() && copy.schedule_state.dedicated_thread_id.is_none()
    );
    let nyx = team::ensure_nyxbot(&f.db, &f.admin).await.unwrap();
    assert!(matches!(&copy.delivery,TriggerDelivery::Assistant{agent_id,..} if *agent_id==nyx.id));
    assert!(schedules::enqueue_now(&f.db, &t).await.is_err());
    assert_eq!(
        f.db.collection::<Document>(schedules::WORK)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        f.db.collection::<Document>(TRIGGERS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        f.db.collection::<Document>(TRANSFERS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    f.db.collection::<Document>(PENDING_COLLECTION_NAME)
        .delete_many(doc! {})
        .await
        .unwrap();
    assert_eq!(accept(&f, &row).await.unwrap(), id);
    let active = triggers::update(&f.db, &fixtures::staged_keys(), &copy, resume())
        .await
        .unwrap()
        .trigger;
    assert!(active.schedule_state.transfer_setup.is_none());
    assert_eq!(
        f.db.collection::<Document>(schedules::WORK)
            .count_documents(doc! {"trigger_id":id,"user_id":&f.admin})
            .await
            .unwrap(),
        1
    );
}

async fn finish(f: &Fixture, id: &str) {
    schedules::finish(&f.db, id, RunOutcome::Completed, None, "")
        .await
        .unwrap();
}

async fn run_count(f: &Fixture, owner: &str) -> u64 {
    f.db.collection::<TriggerRun>(RUNS)
        .count_documents(doc! {"user_id":owner})
        .await
        .unwrap()
}

#[tokio::test]
async fn settled_occurrences_and_webhook_events_preserve_consent() {
    for webhook in [false, true] {
        let (f, t) = setup(
            if webhook {
                "transfer_event"
            } else {
                "transfer_occurrence"
            },
            webhook,
        )
        .await;
        f.db.collection::<Document>(TRIGGERS)
            .update_one(
                doc! {"_id":&t.id},
                doc! {"$unset":{"assistant_target_owner":""}},
            )
            .await
            .unwrap();
        let t = get(&f, &t.id).await;
        assert!(t.assistant_target_owner.is_none());
        let row = offer(&f, &t.id).await;
        let run = if webhook {
            let state = test_utils::test_app_state(f.db.clone());
            for _ in 0..2 {
                Box::pin(crate::handlers::trigger_scheduler::webhook(
                    &state,
                    &t,
                    "same-event",
                    &serde_json::json!({"event":"test"}),
                ))
                .await
                .unwrap();
            }
            f.db.collection::<TriggerRun>(RUNS)
                .find_one(doc! {"trigger_id":&t.id})
                .await
                .unwrap()
                .unwrap()
        } else {
            let at = t.schedule_state.next_due_at.unwrap();
            let job = schedules::claim(&f.db, &format!("schedule:{}", t.id), at)
                .await
                .unwrap()
                .unwrap();
            schedules::claim_occurrence(&f.db, &job, at)
                .await
                .unwrap()
                .unwrap()
        };
        assert_eq!(run_count(&f, &f.owner).await, 1);
        assert!(matches!(accept(&f, &row).await, Err(AppError::Conflict(_))));
        finish(&f, &run.id).await;
        let settled = get(&f, &t.id).await;
        assert_eq!(settled.assistant_target_owner.unwrap().owner_id, f.owner);
        let progress = settled.schedule_state;
        assert_eq!(progress.occurrences, u32::from(!webhook));
        assert_eq!(progress.last_run.as_ref().unwrap().id, run.id);
        if !webhook {
            assert!(progress.next_due_at > t.schedule_state.next_due_at);
        }
        let updated = review(&f, &t.id, &f.admin).await.unwrap();
        assert_eq!(updated.version, row.preview_version);
        automation::incoming(&f.db, &row, &f.admin).await.unwrap();
        let copy = get(&f, &accept(&f, &row).await.unwrap()).await;
        assert_eq!(copy.schedule_state.occurrences, progress.occurrences);
        assert_eq!(copy.schedule_state.next_due_at, progress.next_due_at);
        assert!(
            copy.schedule_state.last_run.is_none()
                && copy.schedule_state.dedicated_thread_id.is_none()
        );
        assert_eq!(run_count(&f, &f.owner).await, 1);
        assert_eq!(run_count(&f, &f.admin).await, 0);
        assert_eq!(
            f.db.collection::<Document>(schedules::WORK)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn claim_committing_after_drain_forces_retry_without_publication() {
    let (f, t) = setup("automation_claim_race", false).await;
    let row = offer(&f, &t.id).await;
    let job = format!("schedule:{}", t.id);
    let due = t.schedule_state.next_due_at.unwrap();
    crate::services::durable_wake_tests::resume_after(
        "automation_transfer_after_drain",
        async {
            let result = accept(&f, &row).await;
            assert!(matches!(result,Err(AppError::Conflict(reason)) if reason.contains("pending")));
        },
        async {
            assert!(schedules::claim(&f.db, &job, due).await.unwrap().is_some());
        },
    )
    .await;
    assert_eq!(get(&f, &t.id).await.user_id, f.owner);
    assert_eq!(
        f.db.collection::<Document>(TRIGGERS)
            .count_documents(doc! {"user_id":&f.admin})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        f.db.collection::<Document>(TRANSFERS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        f.db.collection::<Document>(schedules::WORK)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        f.db.collection::<Document>(schedules::WORK)
            .count_documents(
                doc! {"_id":job,"kind":"schedule","user_id":&f.owner,"fence":{"$ne":""}}
            )
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        run_count(&f, &f.owner).await + run_count(&f, &f.admin).await,
        0
    );
    assert!(
        f.db.collection::<Document>(PENDING_COLLECTION_NAME)
            .find_one(doc! {"_id":row.request_id,"accepted_at":null})
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn authored_edits_invalidate_review_and_hide_unreviewed_instruction() {
    let (f, t) = setup("automation_changed", false).await;
    let row = offer(&f, &t.id).await;
    let triggers = f.db.collection::<Document>(TRIGGERS);
    let original = triggers
        .find_one(doc! {"_id":&t.id})
        .await
        .unwrap()
        .unwrap();
    for edit in [
        doc! {"label":"Updated"},
        doc! {"status":"disabled"},
        doc! {"overlap":"queue"},
        doc! {"user_service_id":Uuid::new_v4().to_string()},
        // ScheduleSpec flattens ScheduleKind::Every into the schedule document.
        doc! {"schedule.amount":2},
        doc! {"schedule.max_runs":8},
        doc! {"delivery.thread_policy":"home"},
        doc! {"delivery.confirmation_policy":"destructive"},
        doc! {"delivery.deliver_to":{"type":"notification"}},
        doc! {"delivery.agent_id":Uuid::new_v4().to_string()},
    ] {
        triggers
            .update_one(doc! {"_id":&t.id}, doc! {"$set":edit})
            .await
            .unwrap();
        assert_ne!(
            review(&f, &t.id, &f.admin).await.unwrap().version,
            row.preview_version
        );
        assert!(matches!(
            automation::incoming(&f.db, &row, &f.admin).await,
            Err(AppError::Conflict(_))
        ));
        triggers
            .replace_one(doc! {"_id":&t.id}, &original)
            .await
            .unwrap();
    }
    let mut delivery = t.delivery.clone();
    let TriggerDelivery::Assistant { instruction, .. } = &mut delivery else {
        panic!()
    };
    *instruction = "Different instruction".into();
    triggers::update(
        &f.db,
        &fixtures::staged_keys(),
        &t,
        triggers::UpdateInput {
            delivery: Some(delivery),
            status: None,
            ..resume()
        },
    )
    .await
    .unwrap();
    assert!(automation::incoming(&f.db, &row, &f.admin).await.is_err());
    assert!(matches!(accept(&f, &row).await, Err(AppError::Conflict(_))));

    let (f, t) = setup("automation_verification_edit", true).await;
    let row = offer(&f, &t.id).await;
    f.db.collection::<Document>(TRIGGERS)
        .update_one(
            doc! {"_id":&t.id},
            doc! {"$set":{"verification.header_name":"X-Updated-Signature"}},
        )
        .await
        .unwrap();
    assert_ne!(
        review(&f, &t.id, &f.admin).await.unwrap().version,
        row.preview_version
    );
    assert!(matches!(
        automation::incoming(&f.db, &row, &f.admin).await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(accept(&f, &row).await, Err(AppError::Conflict(_))));
}

fn request(row: &PendingTransfer) -> Json<api::TransferRequest> {
    Json(api::TransferRequest {
        include_memory: None,
        new_owner_user_id: row.new_owner_user_id.clone(),
        request_id: row.request_id.clone(),
        expected_version: row.preview_version.clone(),
    })
}

#[tokio::test]
async fn webhook_per_run_threads_survive_confirmation_reset() {
    let (f, t) = setup("automation_per_run", true).await;
    let mut delivery = t.delivery.clone();
    let TriggerDelivery::Assistant {
        thread_policy,
        confirmation_policy,
        ..
    } = &mut delivery
    else {
        panic!()
    };
    *thread_policy = Some(ThreadPolicy::New);
    *confirmation_policy = ConfirmationPolicy::Destructive;
    triggers::update(
        &f.db,
        &fixtures::staged_keys(),
        &t,
        triggers::UpdateInput {
            delivery: Some(delivery),
            status: None,
            ..resume()
        },
    )
    .await
    .unwrap();
    let row = offer(&f, &t.id).await;
    let manifest = automation::incoming(&f.db, &row, &f.admin).await.unwrap();
    let resets = vec![AutomationPolicyReset::ConfirmationPolicy];
    assert_eq!(manifest.reset_policies, resets);
    let id = accept(&f, &row).await.unwrap();
    let copy = get(&f, &id).await;
    assert!(matches!(
        copy.delivery,
        TriggerDelivery::Assistant {
            thread_policy: Some(ThreadPolicy::New),
            confirmation_policy: ConfirmationPolicy::Changes,
            ..
        }
    ));
    assert_eq!(
        copy.schedule_state.transfer_setup.unwrap().reset_policies,
        resets
    );
    let receipt = automation::replay(&f.db, &row.invitation_id, &f.admin)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.reset_policies, resets);
}

#[tokio::test]
async fn webhook_resets_are_visible_and_only_recipient_sees_ingress_id() {
    for webhook in [true, false] {
        let (f, t) = setup(
            if webhook {
                "automation_reset"
            } else {
                "automation_keep"
            },
            webhook,
        )
        .await;
        let mut delivery = t.delivery.clone();
        let TriggerDelivery::Assistant {
            thread_policy,
            confirmation_policy,
            ..
        } = &mut delivery
        else {
            panic!()
        };
        *thread_policy = Some(ThreadPolicy::Home);
        *confirmation_policy = ConfirmationPolicy::Destructive;
        triggers::update(
            &f.db,
            &fixtures::staged_keys(),
            &t,
            triggers::UpdateInput {
                delivery: Some(delivery),
                status: None,
                ..resume()
            },
        )
        .await
        .unwrap();
        let row = offer(&f, &t.id).await;
        let manifest = automation::incoming(&f.db, &row, &f.admin).await.unwrap();
        let expected = if webhook {
            vec![
                AutomationPolicyReset::ThreadPolicy,
                AutomationPolicyReset::ConfirmationPolicy,
            ]
        } else {
            vec![]
        };
        assert_eq!(manifest.reset_policies, expected);
        let id = accept(&f, &row).await.unwrap();
        let copy = get(&f, &id).await;
        assert_eq!(
            copy.schedule_state.transfer_setup.unwrap().reset_policies,
            expected
        );
        let TriggerDelivery::Assistant {
            thread_policy,
            confirmation_policy,
            ..
        } = copy.delivery
        else {
            panic!()
        };
        assert_eq!(
            thread_policy,
            Some(if webhook {
                ThreadPolicy::Dedicated
            } else {
                ThreadPolicy::Home
            })
        );
        assert_eq!(
            confirmation_policy,
            if webhook {
                ConfirmationPolicy::Changes
            } else {
                ConfirmationPolicy::Destructive
            }
        );
        let (_, Json(replay)) = Box::pin(api::transfer(
            State(test_utils::test_app_state(f.db.clone())),
            auth(&f, &f.owner).await,
            Path((KIND, t.id.clone())),
            request(&row),
        ))
        .await
        .unwrap();
        assert!(!replay.pending);
        assert_eq!(replay.transfer_id, row.request_id);
        assert_eq!(replay.reset_policies, expected);
        let wire = serde_json::to_value(replay).unwrap();
        assert!(wire.get("destination_automation_id").is_none());
        assert!(!wire.to_string().contains(&id));
        assert_eq!(accept(&f, &row).await.unwrap(), id);
        assert_eq!(
            f.db.collection::<Document>(TRANSFERS)
                .count_documents(doc! {})
                .await
                .unwrap(),
            1
        );
    }
}

#[tokio::test]
async fn nonhuman_credentials_cannot_probe_propose_or_accept() {
    use crate::mw::auth::AuthMethod;
    let (f, t) = setup("automation_credentials", false).await;
    let row = offer(&f, &t.id).await;
    let state = test_utils::test_app_state(f.db.clone());
    for method in [
        AuthMethod::ApiKey,
        AuthMethod::Delegated,
        AuthMethod::ServiceAccount,
    ] {
        let credential = |person: &str| {
            let mut user = test_utils::test_auth_user(person);
            user.auth_method = method.clone();
            user.session_id = None;
            if matches!(method, AuthMethod::ApiKey) {
                user.api_key_id = Some(Uuid::new_v4().to_string());
            }
            if matches!(method, AuthMethod::Delegated) {
                user.acting_client_id = Some(Uuid::new_v4().to_string());
            }
            user
        };
        let Json(probe) = api::authorization(
            State(state.clone()),
            credential(&f.owner),
            Path((KIND, t.id.clone())),
        )
        .await
        .unwrap();
        assert_eq!(serde_json::to_value(probe).unwrap()["can_transfer"], false);
        let mut proposal = request(&row);
        proposal.0.request_id = Uuid::new_v4().to_string();
        assert!(
            Box::pin(api::transfer(
                State(state.clone()),
                credential(&f.owner),
                Path((KIND, t.id.clone())),
                proposal
            ))
            .await
            .is_err()
        );
        assert!(
            Box::pin(api::accept(
                State(state.clone()),
                credential(&f.admin),
                Path(row.invitation_id.clone()),
                None
            ))
            .await
            .is_err()
        );
    }
    assert_eq!(
        f.db.collection::<Document>(PENDING_COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    assert_eq!(get(&f, &t.id).await.user_id, f.owner);
}

#[tokio::test]
async fn disabled_automation_offers_can_be_declined_and_withdrawn_with_live_sessions() {
    let (f, t) = setup("automation_closure", false).await;
    let first = offer(&f, &t.id).await;
    let second = offer(&f, &t.id).await;
    let state = || State(test_utils::test_app_state(f.db.clone()));
    flags::set_platform_override(
        &f.db,
        flags::AUTOMATION_TRANSFER,
        &flags::FlagTarget::Global,
        false,
        &f.admin,
    )
    .await
    .unwrap();
    let mut stale = auth(&f, &f.admin).await;
    stale.session_id = Some(Uuid::new_v4());
    assert!(matches!(
        api::decline(state(), stale, Path(first.invitation_id.clone())).await,
        Err(AppError::Forbidden(_))
    ));
    let sent = api::outgoing(
        state(),
        auth(&f, &f.owner).await,
        axum::extract::Query(Default::default()),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(sent.items.len(), 2);
    let _ = api::decline(
        state(),
        auth(&f, &f.admin).await,
        Path(first.invitation_id.clone()),
    )
    .await
    .unwrap();
    let _ = api::withdraw(
        state(),
        auth(&f, &f.owner).await,
        Path(second.invitation_id.clone()),
    )
    .await
    .unwrap();
    flags::set_platform_override(
        &f.db,
        flags::AUTOMATION_TRANSFER,
        &flags::FlagTarget::Global,
        true,
        &f.admin,
    )
    .await
    .unwrap();
    for row in [first, second] {
        assert!(matches!(accept(&f, &row).await, Err(AppError::Conflict(_))));
    }
    assert_eq!(get(&f, &t.id).await.user_id, f.owner);
}

#[tokio::test]
async fn disabled_flag_blocks_pending_acceptance_but_not_receipts() {
    let (f, t) = setup("automation_pending_gate", false).await;
    let row = offer(&f, &t.id).await;
    let toggle = async |enabled| {
        flags::set_platform_override(
            &f.db,
            flags::AUTOMATION_TRANSFER,
            &flags::FlagTarget::Global,
            enabled,
            &f.admin,
        )
        .await
        .unwrap();
    };
    toggle(false).await;
    assert!(matches!(
        accept(&f, &row).await,
        Err(AppError::Forbidden(_))
    ));
    assert_eq!(get(&f, &t.id).await.user_id, f.owner);
    toggle(true).await;
    let id = accept(&f, &row).await.unwrap();
    toggle(false).await;
    assert_eq!(accept(&f, &row).await.unwrap(), id);
}

#[tokio::test]
async fn recipient_schedule_limit_rolls_back_the_claim_and_source_retirement() {
    let (f, t) = setup("automation_capacity", false).await;
    let row = offer(&f, &t.id).await;
    let triggers = f.db.collection::<Trigger>(TRIGGERS);
    let mut records = Vec::new();
    for _ in 0..100 {
        let mut item = t.clone();
        item.id = Uuid::new_v4().to_string();
        item.user_id = f.admin.clone();
        item.status = TriggerStatus::Disabled;
        records.push(item);
    }
    let remove = records[0].id.clone();
    triggers.insert_many(records).await.unwrap();
    assert!(
        matches!(accept(&f,&row).await,Err(AppError::ValidationError(reason)) if reason.contains("100"))
    );
    assert_eq!(get(&f, &t.id).await.user_id, f.owner);
    assert_eq!(
        triggers
            .count_documents(doc! {"user_id":&f.admin})
            .await
            .unwrap(),
        100
    );
    assert_eq!(
        f.db.collection::<Document>(schedules::WORK)
            .count_documents(doc! {"trigger_id":&t.id})
            .await
            .unwrap(),
        1
    );
    triggers.delete_one(doc! {"_id":remove}).await.unwrap();
    accept(&f, &row).await.unwrap();
    assert_eq!(
        triggers
            .count_documents(doc! {"user_id":&f.admin})
            .await
            .unwrap(),
        100
    );
}

#[tokio::test]
async fn webhook_rekeys_and_rejects_old_ingress() {
    let (f, t) = setup("automation_webhook", true).await;
    let state = test_utils::test_app_state(f.db.clone());
    let old = triggers::load_active_for_ingress(&f.db, &t.id)
        .await
        .unwrap();
    let row = offer(&f, &t.id).await;
    let id = accept(&f, &row).await.unwrap();
    let copy = get(&f, &id).await;
    assert!(
        copy.secret_hash != old.secret_hash
            && copy.verification_secret_encrypted != old.verification_secret_encrypted
    );
    assert!(copy.verification == old.verification && copy.id != old.id);
    assert!(
        triggers::load_active_for_ingress(&f.db, &t.id)
            .await
            .is_err()
    );
    assert!(
        triggers::update(&f.db, &fixtures::staged_keys(), &copy, resume())
            .await
            .is_err()
    );
    let (rotated, _) = triggers::rotate_secret(&f.db, &fixtures::staged_keys(), &copy)
        .await
        .unwrap();
    triggers::update(&f.db, &fixtures::staged_keys(), &rotated, resume())
        .await
        .unwrap();
    assert!(
        Box::pin(crate::handlers::trigger_scheduler::webhook(
            &state,
            &old,
            "late",
            &serde_json::json!({})
        ))
        .await
        .is_err()
    );
    assert_eq!(
        f.db.collection::<Document>(schedules::WORK)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        f.db.collection::<Document>(crate::models::trigger_run::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn blockers_gate_and_admitted_work() {
    let (f, t) = setup("automation_blockers", false).await;
    assert!(
        !review(&f, &t.id, &f.destination)
            .await
            .unwrap()
            .blockers
            .is_empty()
    );
    let row = offer(&f, &t.id).await;
    let run = schedules::enqueue_now(&f.db, &t).await.unwrap();
    assert!(matches!(
        review(&f, &t.id, &f.admin).await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(accept(&f, &row).await, Err(AppError::Conflict(_))));
    assert_eq!(run.user_id, f.owner);
    f.db.collection::<Document>(TRIGGERS)
        .update_one(
            doc! {"_id":&t.id},
            doc! {"$set":{"delivery":{"type":"notification"}}},
        )
        .await
        .unwrap();
    assert!(
        review(&f, &t.id, &f.admin)
            .await
            .unwrap()
            .blockers
            .iter()
            .any(|b| b.contains("Recreate"))
    );
    flags::set_platform_override(
        &f.db,
        flags::AUTOMATION_TRANSFER,
        &flags::FlagTarget::Global,
        false,
        &f.admin,
    )
    .await
    .unwrap();
    assert!(matches!(
        review(&f, &t.id, &f.admin).await,
        Err(AppError::Forbidden(_))
    ));
    let Json(probe) = api::authorization(
        State(test_utils::test_app_state(f.db.clone())),
        auth(&f, &f.owner).await,
        Path((KIND, t.id)),
    )
    .await
    .unwrap();
    assert_eq!(serde_json::to_value(probe).unwrap()["can_transfer"], false);
}

#[tokio::test]
async fn either_erasure_fences_acceptance() {
    for recipient in [false, true] {
        let (f, t) = setup(
            if recipient {
                "automation_recipient"
            } else {
                "automation_sender"
            },
            false,
        )
        .await;
        let row = offer(&f, &t.id).await;
        let mut tx = f.db.client().start_session().await.unwrap();
        tx.start_transaction().await.unwrap();
        crate::services::erasure_admission::close_in_session(
            &f.db,
            if recipient { &f.admin } else { &f.owner },
            &mut tx,
        )
        .await
        .unwrap();
        tx.commit_transaction().await.unwrap();
        assert!(accept(&f, &row).await.is_err());
        assert_eq!(get(&f, &t.id).await.user_id, f.owner);
    }
}

#[tokio::test]
async fn specialist_receipt_and_connection_slug_or_explicit_setup() {
    for mapped in [false, true] {
        let (f, t) = setup(
            if mapped {
                "automation_mapped"
            } else {
                "automation_unmapped"
            },
            false,
        )
        .await;
        let from = Uuid::new_v4().to_string();
        let to = Uuid::new_v4().to_string();
        let src = Uuid::new_v4().to_string();
        let dst = Uuid::new_v4().to_string();
        f.db.collection::<UserService>(USER_SERVICES)
            .insert_many([
                test_utils::test_user_service(&src, &f.owner, "reports", "source", None, None),
                test_utils::test_user_service(
                    &dst,
                    &f.admin,
                    if mapped { "reports" } else { "other" },
                    "recipient",
                    None,
                    None,
                ),
            ])
            .await
            .unwrap();
        f.db.collection::<Document>(TRIGGERS).update_one(doc!{"_id":&t.id},doc!{"$set":{
            "status":"disabled","user_service_id":src,"delivery.agent_id":&from,"delivery.deliver_to":{"type":"chat","chat_id":"private"}
        }}).await.unwrap();
        if mapped {
            f.db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
                .insert_one(doc! {"_id":&to,"user_id":&f.admin,"kind":"specialist"})
                .await
                .unwrap();
            f.db.collection::<Document>(TRANSFERS).insert_one(doc!{
                "_id":Uuid::new_v4().to_string(),"resource_kind":"specialist","resource_id":from,
                "actor_user_id":&f.owner,"previous_owner_user_id":&f.owner,"new_owner_user_id":&f.admin,
                "destination_agent_id":&to,"accepted_by":&f.admin,"preview_version":"reviewed","retired_routes":0,"created_at":bson::DateTime::now()
            }).await.unwrap();
        }
        let row = offer(&f, &t.id).await;
        let copy = get(&f, &accept(&f, &row).await.unwrap()).await;
        let setup = copy.schedule_state.transfer_setup.as_ref().unwrap();
        assert!(!setup.was_active && setup.choose_delivery);
        assert_eq!(setup.connection_missing, !mapped);
        assert_eq!(copy.user_service_id, mapped.then_some(dst));
        let TriggerDelivery::Assistant {
            agent_id,
            deliver_to,
            ..
        } = &copy.delivery
        else {
            panic!()
        };
        assert!(matches!(deliver_to, DeliverTo::Thread));
        assert_eq!(agent_id, if mapped { &to } else { "" });
        assert!(
            triggers::update(&f.db, &fixtures::staged_keys(), &copy, resume())
                .await
                .is_err()
        );
    }
}
