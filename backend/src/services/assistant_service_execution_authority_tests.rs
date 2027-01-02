use super::*;
use crate::models::{assistant_acknowledgement::AssistantAcknowledgement, oracle_pool::OraclePool};
use axum::{
    Json,
    extract::{Path, State},
    response::IntoResponse,
};

#[tokio::test]
async fn captured_model_attempt_cannot_recreate_metadata_after_accepted_erasure() {
    crate::test_utils::init_test_audit_chain_hmac_key();
    let f = orchestrator_fixture("model_attempt_erasure_fence").await;
    super::super::super::personal_erasure_service::ensure_indexes(&f.state.db)
        .await
        .unwrap();
    let captured = f.row.clone();
    let first = begin_model_attempt(&f.state.db, &captured).await.unwrap();
    assert!(
        f.state
            .db
            .collection::<Document>(COLLECTION)
            .find_one(doc! {"_id":first})
            .await
            .unwrap()
            .is_some()
    );
    super::super::super::personal_erasure_service::accept(&f.state.db, &f.owner, &f.owner, None)
        .await
        .unwrap();
    for _ in 0..16 {
        f.state
            .db
            .collection::<Document>("personal_erasure_jobs")
            .update_one(
                doc! {"user_id":&f.owner},
                doc! {"$set":{"retry_at":bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        super::super::super::personal_erasure_service::process_one(&f.state)
            .await
            .unwrap();
        if f.state
            .db
            .collection::<Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .find_one(doc! {"_id":&captured.id})
            .await
            .unwrap()
            .is_none()
        {
            break;
        }
    }
    assert!(
        f.state
            .db
            .collection::<Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .find_one(doc! {"_id":&captured.id})
            .await
            .unwrap()
            .is_none()
    );
    assert!(begin_model_attempt(&f.state.db, &captured).await.is_err());
    assert_eq!(
        f.state
            .db
            .collection::<Document>(COLLECTION)
            .count_documents(doc! {"user_id":&f.owner})
            .await
            .unwrap(),
        0
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn deleted_owner_selection_still_blocks_other_exact_same_catalog_calls() {
    let f = orchestrator_fixture("deleted_exact_choice").await;
    let c = catalog(&f).await;
    let a = connection(&f, &f.owner, "a", Some(&c)).await;
    let b = connection(&f, &f.owner, "b", Some(&c)).await;
    let mut selection = scope(&f.chat).unwrap();
    selection.extend(doc! {
        "_id":Uuid::new_v4().to_string(),"kind":"selection","connection_id":&a,
        "selection_source":"owner","owner_id":&f.owner,"catalog_service_id":&c,
        "expires_at":bson::DateTime::from_chrono(Utc::now()+Duration::minutes(10)),
    });
    f.state
        .db
        .collection::<Document>(COLLECTION)
        .insert_one(selection)
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>("user_services")
        .delete_one(doc! {"_id":&a})
        .await
        .unwrap();
    let refusal = gate(
        &f,
        &b,
        &f.owner,
        &json!({"kind":"inference","provider":c,"model":"m"}),
        None,
    )
    .await
    .refusal
    .unwrap();
    assert_eq!(refusal["error"], "service_selection_required");
    assert_eq!(refusal["reason"], "selected_connection_unavailable");
    assert_eq!(refusal["selected_connection_id"], a);
    assert!(
        refusal["instructions"]
            .as_str()
            .unwrap()
            .contains("already selected")
    );
}

#[tokio::test]
async fn owner_selection_rejects_changed_catalog_but_leaves_other_families_unpinned() {
    let f = orchestrator_fixture("changed_selection_identity").await;
    let original = catalog(&f).await;
    let other = catalog(&f).await;
    let chosen = connection(&f, &f.owner, "chosen", Some(&original)).await;
    let unrelated = connection(&f, &f.owner, "unrelated", Some(&other)).await;
    choose(&f, &chosen).await;
    let operation = json!({"kind":"inference","provider":other,"model":"m"});
    assert!(
        gate(&f, &unrelated, &f.owner, &operation, None)
            .await
            .refusal
            .is_none()
    );
    f.state
        .db
        .collection::<Document>("user_services")
        .update_one(
            doc! {"_id":&chosen},
            doc! {"$set":{"catalog_service_id":&other}},
        )
        .await
        .unwrap();
    let refusal = gate(&f, &chosen, &f.owner, &operation, None)
        .await
        .refusal
        .unwrap();
    assert_eq!(refusal["reason"], "selected_connection_changed");
    assert_eq!(refusal["selected_connection_id"], chosen);
}

#[tokio::test]
async fn missing_preferred_endpoint_does_not_admit_another_account() {
    let mut f = orchestrator_fixture("missing_preferred_endpoint").await;
    let db = f.state.db.clone();
    let catalog = catalog(&f).await;
    let first = connection(&f, &f.owner, "first", Some(&catalog)).await;
    let second = connection(&f, &f.owner, "second", Some(&catalog)).await;
    let org = org(&f).await;
    let third = connection(&f, &org, "third", Some(&catalog)).await;
    db.collection::<Document>("service_preferences").insert_one(doc! {
        "_id":&f.owner,"ordered":[&first,&second,&third],"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
    }).await.unwrap();
    let service = crate::services::user_service_service::find_user_service_by_id(&db, &first)
        .await
        .unwrap()
        .unwrap();
    db.collection::<Document>("user_endpoints")
        .delete_one(doc! {"_id":service.endpoint_id})
        .await
        .unwrap();
    for (id, owner, idle) in [
        (&second, f.owner.clone(), false),
        (&third, org, false),
        (&second, f.owner.clone(), true),
    ] {
        if idle {
            compatibility::flag(&f, false).await;
            compatibility::idle(&mut f).await;
        }
        let decision = check(
            &db,
            &f.state.node_ws_manager,
            &f.chat,
            id,
            &owner,
            &json!({"kind":"raw_inference","model":"m","provider":catalog}),
            acks::ActionFacts::of(acks::OwnerActionClass::Read),
            None,
            "model",
            false,
            None,
            false,
            None,
        )
        .await;
        assert!(
            matches!(decision, Err(AppError::NotFound(message)) if message == "Service destination unavailable")
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn retained_user_keys_never_rank_or_disqualify_platform_routes() {
    use crate::services::user_api_key_service::{CreateApiKeyParams, create_api_key};
    let f = orchestrator_fixture("retained_user_key").await;
    let catalog = catalog(&f).await;
    let id = connection(&f, &f.owner, "platform-route", Some(&catalog)).await;
    let credential = create_api_key(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        CreateApiKeyParams {
            label: "retained",
            credential_type: "bearer",
            credential: "test-only-retained",
            access_token: None,
            refresh_token: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: None,
            connection_id: None,
            oauth_client_id: None,
            oauth_client_secret: None,
            status: "active",
            source: None,
            source_id: None,
        },
    )
    .await
    .unwrap();
    let db = &f.state.db;
    db.collection::<Document>("user_api_keys")
        .update_one(
            doc! {"_id":&credential.id},
            doc! {"$set":{"status":"revoked"}},
        )
        .await
        .unwrap();
    let operation = json!({"kind":"raw_inference","model":"m"});
    let services = db.collection::<UserService>("user_services");
    for (binding, unavailable) in [("platform", false), ("user", true)] {
        services
            .update_one(
                doc! {"_id":&id},
                doc! {"$set":{
                    "api_key_id":&credential.id,"credential_binding":binding,"auth_method":"bearer"
                }},
            )
            .await
            .unwrap();
        let service = services.find_one(doc! {"_id":&id}).await.unwrap().unwrap();
        let mut other = service.clone();
        other.id = Uuid::new_v4().to_string();
        other.credential_binding = Some("user".into());
        assert_eq!(equivalent(&service, &other, false), binding == "user");
        let nodes = &f.state.node_ws_manager;
        assert_eq!(
            verified_unavailable(db, nodes, &f.chat, &service, &operation)
                .await
                .unwrap(),
            unavailable
        );
        assert_eq!(
            availability::unavailable_for_selection(db, nodes, &f.chat, &service, &operation)
                .await
                .unwrap(),
            unavailable
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn selection_outage_requires_current_binding_and_cannot_exempt_an_exact_call() {
    let f = orchestrator_fixture("selection_evidence").await;
    let db = &f.state.db;
    let id = connection(&f, &f.owner, "inference", None).await;
    let service = crate::services::user_service_service::find_user_service_by_id(db, &id)
        .await
        .unwrap()
        .unwrap();
    let input = json!({"kind":"raw_inference","model":"m","input_admission":"original"});
    let selection = json!({"kind":"raw_inference","model":"m"});
    let nodes = &f.state.node_ws_manager;
    let unavailable = async || {
        availability::unavailable_for_selection(db, nodes, &f.chat, &service, &selection)
            .await
            .unwrap()
    };
    assert!(!unavailable().await);
    let admission = gate(&f, &id, &f.owner, &input, None)
        .await
        .admission
        .unwrap();
    admission
        .record_unavailable(db, &f.chat, "pre_dispatch")
        .await
        .unwrap();
    assert!(unavailable().await);
    assert!(
        verified_unavailable(db, nodes, &f.chat, &service, &input)
            .await
            .unwrap()
    );
    assert!(
        !verified_unavailable(db, nodes, &f.chat, &service, &selection)
            .await
            .unwrap()
    );
    db.collection::<Document>("user_services")
        .update_one(doc! {"_id":&id}, doc! {"$inc":{"state_version":1_i64}})
        .await
        .unwrap();
    assert!(!unavailable().await);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn concurrent_outages_are_deduplicated_and_atomically_bounded() {
    let f = orchestrator_fixture("atomic_outage_bound").await;
    let id = connection(&f, &f.owner, "service", None).await;
    let decision = gate(&f, &id, &f.owner, &json!({"path":"/read"}), None).await;
    let admission = decision.admission.as_ref().unwrap();
    let attempts =
        (0..64).map(|_| admission.record_unavailable(&f.state.db, &f.chat, "pre_dispatch"));
    for result in futures::future::join_all(attempts).await {
        result.unwrap();
    }
    let bucket = f
        .state
        .db
        .collection::<Document>(COLLECTION)
        .find_one(doc! {"kind":"unavailable_bucket"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bucket.get_array("entries").unwrap().len(), 1);
    let mut admissions = Vec::new();
    for index in 0..48 {
        admissions.push(
            gate(
                &f,
                &id,
                &f.owner,
                &json!({"path":format!("/read/{index}")}),
                None,
            )
            .await
            .admission
            .unwrap(),
        );
    }
    for result in futures::future::join_all(
        admissions
            .iter()
            .map(|admission| admission.record_unavailable(&f.state.db, &f.chat, "pre_dispatch")),
    )
    .await
    {
        result.unwrap();
    }
    let bucket = f
        .state
        .db
        .collection::<Document>(COLLECTION)
        .find_one(doc! {"kind":"unavailable_bucket"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bucket.get_array("entries").unwrap().len(), MAX_EVIDENCE);
}

#[tokio::test]
async fn uncertain_write_without_prior_outage_does_not_admit_lower_connection() {
    let f = orchestrator_fixture("unknown_write_no_evidence").await;
    let c = catalog(&f).await;
    let a = connection(&f, &f.owner, "a", Some(&c)).await;
    let b = connection(&f, &f.owner, "b", Some(&c)).await;
    f.state.db.collection::<Document>("service_preferences").insert_one(doc! {"_id":&f.owner,"ordered":[&a,&b],"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).await.unwrap();
    let op =
        json!({"kind":"inference","method":"POST","path":"/v1/responses","model":"m","provider":c});
    let admission = gate(&f, &a, &f.owner, &op, None).await.admission.unwrap();
    admission
        .transport_failure(
            &f.state.db,
            &f.chat,
            &crate::services::proxy_service::ForwardRequestError::OutcomeUnknown,
        )
        .await
        .unwrap();
    assert_eq!(
        gate(&f, &b, &f.owner, &op, None).await.refusal.unwrap()["error"],
        "service_priority_required"
    );
    assert_eq!(
        f.state
            .db
            .collection::<Document>(COLLECTION)
            .count_documents(doc! {"kind":"unavailable_bucket"})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn held_admission_expires_with_elapsed_key_or_current_turn_stop() {
    for expire in [false, true] {
        let f = orchestrator_fixture("final_live_authority").await;
        let id = connection(&f, &f.owner, "a", None).await;
        if expire {
            f.state.db.collection::<Document>("api_keys").update_one(doc! {"_id":&f.chat.api_key_id},
                doc! {"$set":{"expires_at":bson::DateTime::from_chrono(Utc::now()+Duration::seconds(3))}}).await.unwrap();
        }
        let admission = gate(&f, &id, &f.owner, &json!({"path":"/read"}), None)
            .await
            .admission
            .unwrap();
        if expire {
            tokio::time::sleep(std::time::Duration::from_millis(3100)).await;
        } else {
            f.state
                .db
                .collection::<Document>("assistant_conversations")
                .update_one(
                    doc! {"_id":&f.row.id},
                    doc! {"$set":{"active_turn.stop_requested":true}},
                )
                .await
                .unwrap();
        }
        assert!(admission.revalidate(&f.state.db, &id, None).await.is_err());
    }
}

#[tokio::test]
async fn exact_priority_uses_live_service_allowlist_before_ranking() {
    let f = orchestrator_fixture("priority_live_allowlist").await;
    let db = &f.state.db;
    let c = catalog(&f).await;
    let first = connection(&f, &f.owner, "first", Some(&c)).await;
    let second = connection(&f, &f.owner, "second", Some(&c)).await;
    db.collection::<Document>("service_preferences").insert_one(doc! {
        "_id":&f.owner,"ordered":[&first,&second],"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
    }).await.unwrap();
    let op = json!({"kind":"inference","model":"m","provider":c});
    let keys = db.collection::<Document>("api_keys");
    let key = doc! {"_id":&f.chat.api_key_id};
    keys.update_one(key.clone(), doc! {"$set":{
        "allow_all_services":false,"allow_auto_connected_services":false,"allowed_service_ids":[&second]
    }}).await.unwrap();
    assert!(
        gate(&f, &second, &f.owner, &op, None)
            .await
            .admission
            .is_some()
    );
    keys.update_one(key, doc! {"$addToSet":{"allowed_service_ids":&first}})
        .await
        .unwrap();
    let refusal = gate(&f, &second, &f.owner, &op, None)
        .await
        .refusal
        .unwrap();
    assert_eq!(refusal["error"], "service_priority_required");
    assert_eq!(refusal["preferred_connection_id"], first);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn scope_ineligible_preferred_candidate_does_not_block_exact_allowed_operation() {
    let f = orchestrator_fixture("operation_scope_candidates").await;
    let c = catalog(&f).await;
    let a = connection(&f, &f.owner, "a", Some(&c)).await;
    let b = connection(&f, &f.owner, "b", Some(&c)).await;
    f.state.db.collection::<Document>("service_preferences").insert_one(doc! {"_id":&f.owner,"ordered":[&a,&b],"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).await.unwrap();
    let mut scopes = Document::new();
    for (id, path) in [(&a, "/foo"), (&b, "/bar")] {
        scopes.insert(id,doc! {"revision":1_i64,"catalog_service_id":&c,"operations":[{"rule":{"method":"GET","path_template":path}}]});
    }
    f.state
        .db
        .collection::<Document>("api_keys")
        .update_one(
            doc! {"_id":&f.chat.api_key_id},
            doc! {"$set":{"allowed_service_ids":[&a,&b],"assistant_operation_scopes":scopes}},
        )
        .await
        .unwrap();
    assert!(
        gate(
            &f,
            &b,
            &f.owner,
            &json!({"kind":"http","method":"GET","path":"/bar"}),
            None
        )
        .await
        .refusal
        .is_none()
    );
}

async fn pool(f: &Fixture, owner: &str, slug: &str) -> (String, zeroize::Zeroizing<String>) {
    let id = Uuid::new_v4().to_string();
    let token = zeroize::Zeroizing::new(format!(
        "nyx_owk_{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    ));
    f.state
        .db
        .collection::<Document>("oracle_pools")
        .insert_one(doc! {"_id":&id,"user_id":owner,"slug":slug,"name":slug,
        "visibility":"platform","worker_token_hash":crate::crypto::token::hash_token(&token),
        "max_workers":2,"max_queue_length":10,
        "per_user_max_inflight":10,"task_timeout_secs":300_i64,"is_active":true,
        "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()})
        .await
        .unwrap();
    // Assert fixture uses the production schema.
    f.state
        .db
        .collection::<OraclePool>("oracle_pools")
        .find_one(doc! {"_id":&id})
        .await
        .unwrap()
        .unwrap();
    (id, token)
}

async fn oracle_heartbeat(f: &Fixture, pool_id: &str, token: &str) {
    let pools = f.state.db.collection::<Document>("oracle_pools");
    let before = pools.find_one(doc! {"_id":pool_id}).await.unwrap().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    let response = crate::handlers::oracle_worker::heartbeat(
        State(f.state.clone()),
        headers,
        Json(
            serde_json::from_value(json!({
                "worker":"consent-regression","instance_id":"consent-regression-instance"
            }))
            .unwrap(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(response.0.status, "ok");
    let after = pools.find_one(doc! {"_id":pool_id}).await.unwrap().unwrap();
    assert!(
        after.get_i64("worker_enrollment_epoch").unwrap()
            > before.get_i64("worker_enrollment_epoch").unwrap_or(0)
    );
    assert_eq!(
        after.get("lifecycle_version"),
        before.get("lifecycle_version")
    );
    assert_eq!(
        after.get("installation_epoch"),
        before.get("installation_epoch")
    );
}

async fn oracle_native_admission(
    f: &Fixture,
    pool_id: &str,
    owner: &str,
    arguments: &Value,
) -> Result<Option<crate::services::assistant_native_execution::ResourceAdmission>, Value> {
    crate::services::assistant_native_execution::resource(
        &f.state.db,
        Some(&f.chat),
        crate::services::assistant_native_execution::NativeResource {
            collection: "oracle_pools",
            id: pool_id,
            owner,
        },
        "nyx__oracle_ask",
        arguments,
        acks::ActionFacts::of(acks::OwnerActionClass::Change),
        "Submit the approved Oracle prompt",
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn oracle_http_person_platform_auto_proceeds_org_auto_asks_and_full_access_proceeds() {
    let f = orchestrator_fixture("oracle_owner_types").await;
    mode(&f, AccessMode::Nyxmode).await;
    let person = Uuid::new_v4().to_string();
    f.state
        .db
        .collection("users")
        .insert_one(test_utils::test_user(&person, UserType::Person))
        .await
        .unwrap();
    let org = org(&f).await;
    let (personal_pool, _) = pool(&f, &person, "person-public").await;
    let (org_pool, token) = pool(&f, &org, "org-public").await;
    let mut auth = f.auth.clone();
    auth.assistant_chat = Some(std::sync::Arc::new(f.chat.clone()));
    let body = || serde_json::from_value(json!({"prompt":"question"})).unwrap();
    let response = crate::handlers::oracle_tasks::submit_task(
        State(f.state.clone()),
        auth.clone(),
        Path(personal_pool),
        Json(body()),
    )
    .await
    .unwrap()
    .into_response();
    assert!(response.status().is_success());
    assert!(
        crate::handlers::oracle_tasks::submit_task(
            State(f.state.clone()),
            auth.clone(),
            Path(org_pool.clone()),
            Json(body())
        )
        .await
        .is_err()
    );
    let cards = f
        .state
        .db
        .collection::<Document>("assistant_acknowledgements")
        .count_documents(doc! {"conversation_id":&f.row.id,"status":"pending"})
        .await
        .unwrap();
    assert_eq!(cards, 1);
    let card = f
        .state
        .db
        .collection::<AssistantAcknowledgement>("assistant_acknowledgements")
        .find_one(doc! {"conversation_id":&f.row.id,"status":"pending"})
        .await
        .unwrap()
        .unwrap();
    // A real authenticated heartbeat advances the pool's transaction fence
    // between card issuance and approval/redemption, without changing consent.
    oracle_heartbeat(&f, &org_pool, &token).await;
    acks::decide(&f.state.db, &f.owner, &f.row.id, &card.id, true)
        .await
        .unwrap();
    let response = crate::handlers::oracle_tasks::submit_task(
        State(f.state.clone()),
        auth.clone(),
        Path(org_pool.clone()),
        Json(
            serde_json::from_value(json!({"prompt":"question","acknowledgement_id":&card.id}))
                .unwrap(),
        ),
    )
    .await
    .unwrap()
    .into_response();
    assert!(response.status().is_success());
    let used = f
        .state
        .db
        .collection::<Document>("assistant_acknowledgements")
        .find_one(doc! {"_id":&card.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(used.get_str("status").unwrap(), "used");
    mode(&f, AccessMode::Autopilot).await;
    let response = crate::handlers::oracle_tasks::submit_task(
        State(f.state.clone()),
        auth,
        Path(org_pool),
        Json(body()),
    )
    .await
    .unwrap()
    .into_response();
    assert!(response.status().is_success());
}

#[tokio::test]
async fn oracle_native_admission_survives_heartbeat_but_rejects_execution_drift() {
    use crate::services::{audit_service::AuditActor, oracle_pool_service as pools};

    test_utils::init_test_audit_chain_hmac_key();
    for transfer in [false, true] {
        let f = orchestrator_fixture("oracle_native_semantic_drift").await;
        mode(&f, AccessMode::Nyxmode).await;
        let owner = org(&f).await;
        let destination = org(&f).await;
        let (id, token) = pool(&f, &owner, "org-semantic-drift").await;
        let mut pending_args = json!({"prompt":"pending operation"});
        let pending_card = allow(
            &f,
            oracle_native_admission(&f, &id, &owner, &pending_args)
                .await
                .map(|_| ())
                .unwrap_err(),
        )
        .await;
        pending_args["acknowledgement_id"] = json!(&pending_card);

        let mut held_args = json!({"prompt":"held operation"});
        let held_card = allow(
            &f,
            oracle_native_admission(&f, &id, &owner, &held_args)
                .await
                .map(|_| ())
                .unwrap_err(),
        )
        .await;
        held_args["acknowledgement_id"] = json!(held_card);
        let held = oracle_native_admission(&f, &id, &owner, &held_args)
            .await
            .unwrap_or_else(|refusal| panic!("approved operation refused: {refusal}"))
            .unwrap();
        oracle_heartbeat(&f, &id, &token).await;
        held.revalidate(&f.state.db).await.unwrap();

        let current_owner = if transfer {
            pools::transfer_pool(
                &f.state.db,
                &AuditActor::from_auth_user(&f.auth),
                &id,
                pools::TransferPoolInput {
                    owner_user_id: destination.clone(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            &destination
        } else {
            pools::update_pool(
                &f.state.db,
                &f.owner,
                &id,
                pools::UpdatePoolInput {
                    default_model_label: Some("changed-model".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            &owner
        };
        assert!(matches!(
            held.revalidate(&f.state.db).await,
            Err(AppError::Conflict(_))
        ));
        let refusal = oracle_native_admission(&f, &id, current_owner, &pending_args)
            .await
            .map(|_| ())
            .expect_err("old approval must not authorize changed execution");
        assert_eq!(refusal["error"], "acknowledgement_invalid");
        let card = f
            .state
            .db
            .collection::<Document>("assistant_acknowledgements")
            .find_one(doc! {"_id":&pending_card})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(card.get_str("status").unwrap(), "allowed");
        assert_eq!(
            f.state
                .db
                .collection::<Document>("oracle_tasks")
                .count_documents(doc! {"pool_id":&id})
                .await
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn denied_exact_card_has_no_retry_or_continue_directive_and_no_outage() {
    let f = orchestrator_fixture("denied_exact_note").await;
    mode(&f, AccessMode::Nyxmode).await;
    let owner = org(&f).await;
    let id = connection(&f, &owner, "org", None).await;
    let op = json!({"method":"GET","path":"/read"});
    let refusal = gate(&f, &id, &owner, &op, None).await.refusal.unwrap();
    let ack = refusal["acknowledgement_id"].as_str().unwrap();
    acks::decide(&f.state.db, &f.owner, &f.row.id, ack, false)
        .await
        .unwrap();
    let row = f
        .state
        .db
        .collection::<AssistantAcknowledgement>("assistant_acknowledgements")
        .find_one(doc! {"_id":ack})
        .await
        .unwrap()
        .unwrap();
    let note = acks::decisions_note(&[row]);
    assert!(note.contains("not authorized"));
    assert!(!note.contains("Retry"));
    assert!(!note.contains("continue"));
    assert_eq!(
        gate(&f, &id, &owner, &op, Some(ack)).await.refusal.unwrap()["error"],
        "acknowledgement_invalid"
    );
    assert_eq!(
        f.state
            .db
            .collection::<Document>(COLLECTION)
            .count_documents(doc! {"kind":"unavailable_bucket"})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn model_grant_publication_cannot_bless_a_replacement_generation() {
    let f = orchestrator_fixture("grant_publication_drift").await;
    let owner = org(&f).await;
    let c = catalog(&f).await;
    let id = connection(&f, &owner, "org-model", Some(&c)).await;
    mode(&f, AccessMode::Nyxmode).await;
    let held = target(&f, &id).await;
    let operation = json!({"kind":"raw_inference","method":"POST","path":"/v1/chat/completions", "provider":c,"model":"m","input_admission":"original"});
    let ack = allow(
        &f,
        gate(&f, &id, &owner, &operation, None)
            .await
            .refusal
            .unwrap(),
    )
    .await;
    let decision = check(
        &f.state.db,
        &f.state.node_ws_manager,
        &f.chat,
        &id,
        &owner,
        &operation,
        acks::ActionFacts::of(acks::OwnerActionClass::Read),
        Some(&ack),
        "Model use",
        false,
        Some(&held),
        false,
        None,
    )
    .await
    .unwrap();
    let admission = decision.admission.unwrap();
    f.state
        .db
        .collection::<Document>("user_services")
        .update_one(doc! {"_id":&id}, doc! {"$inc":{"state_version":1_i64}})
        .await
        .unwrap();
    assert!(
        super::super::http::persist_model_consent(
            &f.state.db,
            &f.chat,
            &admission,
            &held,
            &operation
        )
        .await
        .is_err()
    );
    assert_eq!(
        f.state
            .db
            .collection::<Document>(COLLECTION)
            .count_documents(doc! {"kind":"model_consent"})
            .await
            .unwrap(),
        0
    );
    assert!(
        gate(&f, &id, &owner, &operation, None)
            .await
            .refusal
            .is_some()
    );
}

#[tokio::test]
async fn held_node_route_rejects_config_replacement_and_removal() {
    let f = orchestrator_fixture("held_node_config").await;
    let id = connection(&f, &f.owner, "node-service", None).await;
    let held = target(&f, &id).await;
    f.state
        .db
        .collection::<Document>("user_services")
        .update_one(doc! {"_id":&id}, doc! {"$set":{"node_id":"old-node"}})
        .await
        .unwrap();
    let route = crate::services::node_routing_service::NodeRoute {
        node_id: "old-node".into(),
        fallback_node_ids: vec![],
    };
    verify_node_route(&f.state.db, &f.chat, &id, Some(&route), &held)
        .await
        .unwrap();
    for replacement in [bson::Bson::String("new-node".into()), bson::Bson::Null] {
        f.state
            .db
            .collection::<Document>("user_services")
            .update_one(doc! {"_id":&id}, doc! {"$set":{"node_id":replacement}})
            .await
            .unwrap();
        assert!(
            verify_node_route(&f.state.db, &f.chat, &id, Some(&route), &held)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn exact_upload_identity_hashes_actual_bytes_without_json_expansion() {
    let f = orchestrator_fixture("upload_exact_bytes").await;
    let id = connection(&f, &f.owner, "upload", None).await;
    let held = target(&f, &id).await;
    let bytes = vec![0xff; 1024 * 1024];
    let first = http_operation(&held, "POST", "/upload", None, &bytes);
    assert_eq!(first["body"].as_str().unwrap().len(), 64);
    let mut changed = bytes;
    changed[512] = 0;
    assert_ne!(
        first,
        http_operation(&held, "POST", "/upload", None, &changed)
    );
}

#[tokio::test]
async fn model_2142_consent_survives_access_mode_change_without_changing_action_binding() {
    let f = orchestrator_fixture("cached_model_mode_race").await;
    let owner = org(&f).await;
    let id = connection(&f, &owner, "model", None).await;
    mode(&f, AccessMode::Autopilot).await;
    let cached_binding = connection_binding(&f.state.db, &id, &f.chat.api_key_id)
        .await
        .unwrap();
    mode(&f, AccessMode::Nyxmode).await;
    let decision = check_inner(
        &f.state.db,
        &f.state.node_ws_manager,
        &f.chat,
        &id,
        &owner,
        &json!({"kind":"raw_inference","model":"m"}),
        acks::ActionFacts::of(acks::OwnerActionClass::Read),
        None,
        "model",
        false,
        None,
        ModelConsent::Stored(cached_binding.clone()),
        None,
        false,
        false,
        None,
        None,
    )
    .await
    .unwrap();
    let admission = decision.admission.unwrap();
    assert_ne!(admission.binding, cached_binding);
    assert_eq!(
        admission.binding,
        connection_binding(&f.state.db, &id, &f.chat.api_key_id)
            .await
            .unwrap()
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn unproved_model_callback_preserves_marker_and_exposes_real_owner_card() {
    let f = orchestrator_fixture("unproved_model_callback_owner_card").await;
    let owner = org(&f).await;
    let catalog_id = catalog(&f).await;
    let connection_id = connection(&f, &owner, "current-model-card", Some(&catalog_id)).await;
    mode(&f, AccessMode::Nyxmode).await;
    let producing = begin_model_attempt(&f.state.db, &f.row).await.unwrap();
    let markers = f.state.db.collection::<Document>(COLLECTION);
    // Synthetic callback records model successive producers under the same
    // authenticated turn. The actual HTTP consumer has no originating token.
    markers.update_one(doc! {"_id":&producing},doc! {"$set":{
        "generation":"synthetic-successor-generation","refused_card_id":"synthetic-prior-card",
    }}).await.unwrap();
    let before = markers
        .find_one(doc! {"_id":&producing})
        .await
        .unwrap()
        .unwrap();
    let body = br#"{"model":"m","messages":[{"role":"user","content":"hello"}]}"#;
    let refusal = raw(&f, &connection_id, &owner, body, None, &HeaderMap::new())
        .await
        .refusal
        .unwrap();
    assert_eq!(refusal["error"], "acknowledgement_required");
    let card = refusal["acknowledgement_id"].as_str().unwrap().to_owned();
    assert_eq!(
        before,
        markers
            .find_one(doc! {"_id":&producing})
            .await
            .unwrap()
            .unwrap(),
        "an unproved refusal cannot overwrite the successor marker"
    );
    let human = test_utils::test_auth_user(&f.owner);
    let axum::Json(history) = crate::handlers::assistant_nyxagent::history(
        axum::extract::State(f.state.clone()),
        human.clone(),
        axum::extract::Path(f.row.id.clone()),
        axum::extract::Query(serde_json::from_value(json!({"card":card,"limit":50})).unwrap()),
    )
    .await
    .unwrap();
    let history = serde_json::to_value(history).unwrap();
    assert!(
        history["acknowledgements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == card && entry["status"] == "pending")
    );
    let axum::Json(decided) = crate::handlers::assistant_nyxagent::decide_acknowledgement(
        axum::extract::State(f.state.clone()),
        human,
        axum::extract::Path((f.row.id.clone(), card.clone())),
        axum::Json(serde_json::from_value(json!({"decision":"allow"})).unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(serde_json::to_value(decided).unwrap()["status"], "allowed");
    let allowed = raw(
        &f,
        &connection_id,
        &owner,
        body,
        Some(&card),
        &HeaderMap::new(),
    )
    .await;
    assert!(allowed.refusal.is_none());
    assert!(allowed.admission.is_some());
    assert_eq!(
        before,
        markers
            .find_one(doc! {"_id":&producing})
            .await
            .unwrap()
            .unwrap(),
        "an unproved successful callback cannot clear another generation's marker"
    );
    assert!(
        finish_model_attempt(&f.state.db, &producing, &f.row, None)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        before,
        markers
            .find_one(doc! {"_id":&producing})
            .await
            .unwrap()
            .unwrap()
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn model_comparisons_skip_speculative_reads_for_non_owner_paths() {
    use crate::services::assistant_authority_tests::{direct_fixture, fixture};
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::{Arc, Mutex};

    for case in ["specialist", "assigned", "organization", "guest"] {
        let mut f = match case {
            "specialist" => Box::pin(direct_fixture("model_specialist")).await,
            "assigned" => Box::pin(fixture("model_assigned")).await,
            _ => Box::pin(orchestrator_fixture("model_owner")).await,
        };
        let db = &f.state.db;
        if case == "guest" {
            f.chat.guest = true;
            db.collection::<Document>("assistant_conversations")
                .update_one(doc! {"_id":&f.row.id}, doc! {"$set":{"guest_turn":true}})
                .await
                .unwrap();
        }
        let owner = if case == "organization" {
            org(&f).await
        } else {
            f.owner.clone()
        };
        let catalog = catalog(&f).await;
        let id = connection(&f, &owner, "model", Some(&catalog)).await;
        db.collection::<Document>("user_services")
            .update_one(
                doc! {"_id":&id},
                doc! {"$set":{"credential_binding":"platform"}},
            )
            .await
            .unwrap();
        let counts = Arc::new(Mutex::new([0usize; 3]));
        let observed = counts.clone();
        let mut options =
            mongodb::options::ClientOptions::parse(test_utils::selected_test_database_uri())
                .await
                .unwrap();
        options.command_event_handler = Some(EventHandler::callback(move |event| {
            if let CommandEvent::Started(e) = event {
                let mut n = observed.lock().unwrap();
                match (
                    e.command_name.as_str(),
                    e.command.get_str(&e.command_name).unwrap_or(""),
                ) {
                    ("find", "api_keys") => n[0] += 1,
                    ("find", "assistant_agent_credentials") => n[1] += 1,
                    ("aggregate", "assistant_agent_credentials") => n[2] += 1,
                    _ => {}
                }
            }
        }));
        let observed_db = mongodb::Client::with_options(options)
            .unwrap()
            .database(db.name());
        Box::pin(authority::model_resolution_digest(
            &observed_db,
            &id,
            &f.chat,
            true,
        ))
        .await
        .unwrap();
        assert_eq!(*counts.lock().unwrap(), [1, 1, 0], "{case}");
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn model_projection_reads_live_authority_across_confirmation_modes() {
    let f = orchestrator_fixture("platform_model_projection").await;
    let db = &f.state.db;
    let key = &f.chat.api_key_id;
    let catalog = catalog(&f).await;
    let id = connection(&f, &f.owner, "model", Some(&catalog)).await;
    db.collection::<Document>("user_services")
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"credential_binding":"platform"}},
        )
        .await
        .unwrap();

    let mut bindings = Vec::new();
    for value in [
        AccessMode::Autopilot,
        AccessMode::Nyxmode,
        AccessMode::AskEveryTime,
    ] {
        mode(&f, value).await;
        bindings.push(connection_binding(db, &id, key).await.unwrap());
    }
    let bindings: Vec<_> = bindings.iter().map(String::as_str).collect();
    assert_ne!(bindings[0], bindings[1]);
    assert_ne!(bindings[1], bindings[2]);
    assert!(
        !authority::model_bindings_match(
            db,
            &id,
            &f.chat,
            &[bindings[0], "changed during resolution"]
        )
        .await
        .unwrap()
    );
    assert!(
        authority::model_bindings_match(db, &id, &f.chat, &bindings)
            .await
            .unwrap()
    );

    db.collection::<Document>("user_services")
        .update_one(doc! {"_id":&id}, doc! {"$inc":{"state_version":1_i64}})
        .await
        .unwrap();
    assert!(
        !authority::model_bindings_match(db, &id, &f.chat, &bindings)
            .await
            .unwrap()
    );

    // A mode-independent comparison must still reject a superseded thread key.
    db.collection::<Document>("assistant_conversations")
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{
                "thread_secret_fence":{"api_key_id":key,"min_state_version":i64::MAX}
            }},
        )
        .await
        .unwrap();
    assert!(matches!(
        authority::model_bindings_match(db, &id, &f.chat, &bindings).await,
        Err(AppError::Unauthorized(_))
    ));
    db.drop().await.unwrap();
}

#[tokio::test]
async fn final_tool_projection_rejects_stale_binding_and_new_node() {
    let f = orchestrator_fixture("tool_final_resolution").await;
    let db = &f.state.db;
    let id = connection(&f, &f.owner, "records", None).await;
    let held = target(&f, &id).await;
    let admit = async || {
        check(
            db,
            &f.state.node_ws_manager,
            &f.chat,
            &id,
            &f.owner,
            &json!({"kind":"http","path":"/read"}),
            acks::ActionFacts::of(acks::OwnerActionClass::Read),
            None,
            "Read records",
            false,
            Some(&held),
            false,
            None,
        )
        .await
        .unwrap()
        .admission
        .unwrap()
    };
    let admission = admit().await;
    let guard = admission
        .http_egress(db, &f.state.encryption_keys, &held, "GET", "/read")
        .routed(None);
    guard.revalidate().await.unwrap();
    assert!(matches!(
        admission
            .revalidate_inner(db, &id, Some(&held), Some("different"))
            .await,
        Err(AppError::Conflict(message)) if message == "Service selection changed; request a new exact confirmation"
    ));
    db.collection::<Document>("user_services")
        .update_one(doc! {"_id": &id}, doc! {"$set":{"node_id":"now-routed"}})
        .await
        .unwrap();
    assert!(guard.revalidate().await.is_err());

    // This admission already includes the node, so both binding digests
    // agree. The missing route itself must still prevent a server send.
    let routed = admit().await;
    let result = routed
        .http_egress(db, &f.state.encryption_keys, &held, "GET", "/read")
        .routed(None)
        .revalidate()
        .await;
    assert!(
        matches!(result, Err(AppError::Conflict(message)) if message == "Resolved credential node route changed")
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn direct_tool_revalidation_requires_current_grants_and_binding() {
    let f = orchestrator_fixture("direct_tool_authority").await;
    let db = &f.state.db;
    let id = connection(&f, &f.owner, "records", None).await;
    let admission = gate(&f, &id, &f.owner, &json!({"path":"/read"}), None)
        .await
        .admission
        .unwrap();
    admission.revalidate(db, &id, None).await.unwrap();
    let binding = authority::action_binding(db, &f.chat, &id).await.unwrap();
    assert_eq!(
        binding,
        connection_binding(db, &id, &f.chat.api_key_id)
            .await
            .unwrap()
    );
    let keys = db.collection::<Document>("api_keys");
    keys.update_one(
        doc! {"_id": &f.chat.api_key_id},
        doc! {"$set": {
            "allow_all_services": false,
            "allowed_service_ids": [],
            "allow_auto_connected_services": false,
        }},
    )
    .await
    .unwrap();
    assert!(matches!(
        admission.revalidate(db, &id, None).await,
        Err(AppError::ApiKeyScopeForbidden(_))
    ));
    keys.update_one(
        doc! {"_id":&f.chat.api_key_id},
        doc! {"$set":{"allow_all_services":true,"allow_auto_connected_services":true}},
    )
    .await
    .unwrap();
    admission.revalidate(db, &id, None).await.unwrap();
    let original = super::super::super::assistant_settings_service::get(db, &f.owner)
        .await
        .unwrap()
        .access_mode;
    let changed = match original {
        AccessMode::Autopilot => AccessMode::Nyxmode,
        _ => AccessMode::Autopilot,
    };
    mode(&f, changed).await;
    assert_ne!(
        binding,
        authority::action_binding(db, &f.chat, &id).await.unwrap()
    );
    assert!(matches!(
        admission.revalidate(db, &id, None).await,
        Err(AppError::Conflict(_))
    ));
    mode(&f, original).await;
    admission.revalidate(db, &id, None).await.unwrap();
    db.collection::<Document>("user_services")
        .update_one(doc! {"_id":&id}, doc! {"$inc":{"state_version":1_i64}})
        .await
        .unwrap();
    assert!(matches!(
        admission.revalidate(db, &id, None).await,
        Err(AppError::Conflict(_))
    ));
    db.drop().await.unwrap();
}

#[tokio::test]
async fn personal_model_revalidation_reloads_each_turn_and_fences_the_original_key() {
    let f = orchestrator_fixture("model_live_key_revalidation").await;
    let db = &f.state.db;
    let catalog = catalog(&f).await;
    let id = connection(&f, &f.owner, "model", Some(&catalog)).await;
    let key = crate::services::key_service::get_api_key(db, &f.owner, &f.chat.api_key_id)
        .await
        .unwrap();
    let mut original = f.chat.clone();
    original.key_version = key.state_version;
    let revalidate =
        || personal_authority(db, &original, "assistant.service_egress", Some(&id), false);
    let live = revalidate().await.unwrap();
    assert_eq!(live.turn_id, original.turn_id);
    assert!(live.execution_permission.is_none());

    let conversations = db.collection::<Document>("assistant_conversations");
    conversations
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{"active_turn.stop_requested":true}},
        )
        .await
        .unwrap();
    assert!(matches!(
        revalidate().await,
        Err(AppError::AssistantTurnRequired)
    ));

    db.collection::<Document>("api_keys")
        .update_one(doc! {"_id":&key.id}, doc! {"$inc":{"state_version":1_i64}})
        .await
        .unwrap();
    conversations
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{
                "active_turn.stop_requested":false,
                "thread_secret_fence":{"api_key_id":&key.id,"min_state_version":key.state_version+1}
            }},
        )
        .await
        .unwrap();
    assert!(matches!(revalidate().await, Err(AppError::Unauthorized(_))));
    assert!(matches!(
        personal_authority(db, &original, "assistant.service_egress", Some(&id), true).await,
        Err(AppError::Unauthorized(_))
    ));
    // The original version also cannot cover a current key below the floor.
    let mut newer = original.clone();
    newer.key_version += 1;
    db.collection::<Document>("api_keys")
        .update_one(
            doc! {"_id":&key.id},
            doc! {"$set":{"state_version":key.state_version}},
        )
        .await
        .unwrap();
    assert!(matches!(
        personal_authority(db, &newer, "assistant.service_egress", Some(&id), false).await,
        Err(AppError::Unauthorized(_))
    ));
    db.drop().await.unwrap();
}

#[tokio::test]
async fn shared_model_consent_rejects_confirmation_mode_change() {
    use crate::services::{
        assistant_settings_service as settings, org_agent_tests, shared_agent_tests,
    };
    let f = org_agent_tests::Fixture::new("shared_model_mode").await;
    let agent = shared_agent_tests::publish(&f, false).await;
    let (chat, id) = shared_agent_tests::shared_service_chat(&f, &agent).await;
    assert!(is_shared_chat(&chat));
    let db = &f.state.db;
    let set_mode = async |mode| {
        settings::update(
            db,
            &f.outsider,
            settings::Update {
                access_mode: Some(mode),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    };
    set_mode(AccessMode::Autopilot).await;
    let stored = connection_binding(db, &id, &chat.api_key_id).await.unwrap();
    let consent = ModelConsent::Stored(stored.clone());
    let (binding, _) = authority::admission_bindings(db, &chat, &id, &consent, false)
        .await
        .unwrap();
    assert_eq!(binding, stored);
    let before = authority::model_resolution_digest(db, &id, &chat, true)
        .await
        .unwrap();
    assert_eq!(before, stored);
    assert!(
        authority::model_bindings_match(db, &id, &chat, &[&stored])
            .await
            .unwrap()
    );
    set_mode(AccessMode::Nyxmode).await;
    assert_ne!(
        authority::model_resolution_digest(db, &id, &chat, true)
            .await
            .unwrap(),
        before
    );
    assert!(
        !authority::model_bindings_match(db, &id, &chat, &[&stored])
            .await
            .unwrap()
    );
    assert_ne!(
        connection_binding(db, &id, &chat.api_key_id).await.unwrap(),
        stored
    );
    assert!(matches!(
        authority::admission_bindings(db, &chat, &id, &consent, false).await,
        Err(AppError::AssistantModelAuthorityChanged)
    ));
    db.drop().await.unwrap();
}

fn route_node(n: i32, catalog: &str, owner: &str) -> Document {
    doc! {"_id": format!("route-{n}"),"node_id":format!("node-{n}"),
    "service_id":catalog,"user_id":owner,"is_active":true,"priority":n,
    "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}
}

#[tokio::test]
async fn joined_execution_checks_current_user_credential_and_stored_consent() {
    use crate::services::user_api_key_service::{CreateApiKeyParams, create_api_key};
    let f = orchestrator_fixture("joined_user_credential").await;
    let catalog = catalog(&f).await;
    let id = connection(&f, &f.owner, "catalog-key", Some(&catalog)).await;
    let credential = create_api_key(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        CreateApiKeyParams {
            label: "model route",
            credential_type: "bearer",
            credential: "test-only-model-key",
            access_token: None,
            refresh_token: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: None,
            connection_id: None,
            oauth_client_id: None,
            oauth_client_secret: None,
            status: "active",
            source: None,
            source_id: None,
        },
    )
    .await
    .unwrap();
    f.state.db.collection::<Document>("user_services").update_one(doc! {"_id":&id},
        doc! {"$set":{"api_key_id":&credential.id,"auth_method":"bearer","credential_binding":"user"}}).await.unwrap();
    let db = &f.state.db;
    let stored = connection_binding(db, &id, &f.chat.api_key_id)
        .await
        .unwrap();
    // Check actual commands for the user-credential comparison, independently
    // of whether the two digest calculations happen to agree.
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::{Arc, Mutex};
    let counts = Arc::new(Mutex::new([0usize; 5]));
    let observed = counts.clone();
    let mut options =
        mongodb::options::ClientOptions::parse(test_utils::selected_test_database_uri())
            .await
            .unwrap();
    options.command_event_handler = Some(EventHandler::callback(move |event| {
        if let CommandEvent::Started(e) = event {
            let mut n = observed.lock().unwrap();
            match (
                e.command_name.as_str(),
                e.command.get_str(&e.command_name).unwrap_or(""),
            ) {
                ("aggregate", "user_services") => n[3] += 1,
                ("find", "user_services") => n[4] += 1,
                ("aggregate", "downstream_services") => n[0] += 1,
                ("find", "user_api_keys") => n[1] += 1,
                (
                    "find",
                    "user_endpoints"
                    | "agent_service_bindings"
                    | "node_service_bindings"
                    | "downstream_services",
                ) => n[2] += 1,
                _ => {}
            }
        }
    }));
    let observed_db = mongodb::Client::with_options(options)
        .unwrap()
        .database(db.name());
    // Exercise both comparisons around real resolution and the independent
    // admission check. The catalog default disagrees with each connection.
    let verify_reader = async |connection_id: &str, expected_joins: usize| {
        let held = Box::pin(target(&f, connection_id)).await;
        assert_eq!(held.service.requires_user_credential, expected_joins == 1);
        assert_eq!(held.auth_method, "bearer");
        let operation = json!({"kind":"raw_inference","method":"POST","path":"/v1/chat/completions",
            "provider":held.service.id,"model":"m","input_admission":"original"});
        let decision = check(
            db,
            &f.state.node_ws_manager,
            &f.chat,
            connection_id,
            &f.owner,
            &operation,
            acks::ActionFacts::of(acks::OwnerActionClass::Read),
            None,
            "Model use",
            false,
            Some(&held),
            false,
            None,
        )
        .await
        .unwrap();
        let admission = decision.admission.unwrap();
        *counts.lock().unwrap() = [0; 5];
        Box::pin(super::super::http::verify_resolved_projected_inner(
            &observed_db,
            &f.state.encryption_keys,
            &f.chat,
            connection_id,
            &held,
            "POST",
            "/v1/chat/completions",
            &HttpProjection::default(),
            true,
            None,
        ))
        .await
        .unwrap();
        assert_eq!(counts.lock().unwrap()[3], 2 * expected_joins);
        *counts.lock().unwrap() = [0; 5];
        admission
            .revalidate(&observed_db, connection_id, Some(&held))
            .await
            .unwrap();
        let observed = *counts.lock().unwrap();
        assert_eq!(observed[3], expected_joins);
        assert_eq!(observed[4], 1 - expected_joins);
    };
    Box::pin(verify_reader(&id, 0)).await;

    let mut model = test_utils::test_auto_connected_catalog_service();
    model.slug = "platform-model".into();
    model.requires_user_credential = true;
    model.auth_method = "bearer".into();
    model.platform_key =
        Some(serde_json::from_value(json!({"enabled":true,"audience":"public"})).unwrap());
    crate::handlers::credential_record_fixtures::set_catalog_credential(
        &f.state.encryption_keys,
        &mut model,
        b"test-platform-key",
    )
    .await;
    db.collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .insert_one(&model)
        .await
        .unwrap();
    let platform = connection(&f, &f.owner, "platform-model", Some(&model.id)).await;
    db.collection::<Document>("user_services")
        .update_one(
            doc! {"_id":&platform},
            doc! {"$set":{"credential_binding":"platform","auth_method":"bearer"}},
        )
        .await
        .unwrap();
    Box::pin(verify_reader(&platform, 1)).await;
    *counts.lock().unwrap() = [0; 5];
    assert!(
        authority::model_bindings_match(&observed_db, &id, &f.chat, &[&stored])
            .await
            .unwrap()
    );
    assert_eq!(*counts.lock().unwrap(), [1, 1, 0, 0, 1]);
    let consent = ModelConsent::Stored(stored.clone());
    assert_eq!(
        authority::admission_bindings(db, &f.chat, &id, &consent, false)
            .await
            .unwrap(),
        (stored.clone(), stored.clone())
    );
    // The bounded join must fall back without losing the actor's credential
    // or ignoring routes beyond the first 64 entries.
    let nodes = db.collection::<Document>("node_service_bindings");
    nodes
        .insert_many((1..=65).map(|n| route_node(n, &catalog, &f.owner)))
        .await
        .unwrap();
    *counts.lock().unwrap() = [0; 5];
    let full = connection_binding(db, &id, &f.chat.api_key_id)
        .await
        .unwrap();
    assert_ne!(full, stored);
    assert!(
        authority::model_bindings_match(&observed_db, &id, &f.chat, &[&full])
            .await
            .unwrap()
    );
    assert_eq!(*counts.lock().unwrap(), [1, 1, 4, 0, 1]);
    let overflow_consent = ModelConsent::Stored(full.clone());
    authority::admission_bindings(db, &f.chat, &id, &overflow_consent, false)
        .await
        .unwrap();
    nodes
        .update_one(
            doc! {"_id":"route-65"},
            doc! {"$set":{"node_id":"last-replaced"}},
        )
        .await
        .unwrap();
    assert_ne!(
        connection_binding(db, &id, &f.chat.api_key_id)
            .await
            .unwrap(),
        full
    );
    assert!(matches!(
        authority::admission_bindings(db, &f.chat, &id, &overflow_consent, false).await,
        Err(AppError::AssistantModelAuthorityChanged)
    ));
    nodes.delete_many(doc! {"user_id":&f.owner}).await.unwrap();
    assert_eq!(
        connection_binding(db, &id, &f.chat.api_key_id)
            .await
            .unwrap(),
        stored
    );
    let keys = db.collection::<Document>("user_api_keys");
    keys.update_one(
        doc! {"_id":&credential.id},
        doc! {"$inc":{"credential_epoch":1_i64}},
    )
    .await
    .unwrap();
    assert!(matches!(
        authority::admission_bindings(db, &f.chat, &id, &consent, false).await,
        Err(AppError::AssistantModelAuthorityChanged)
    ));
    keys.update_one(
        doc! {"_id":&credential.id},
        doc! {"$set":{"user_id":"other-owner"}},
    )
    .await
    .unwrap();
    assert!(matches!(
        connection_binding(db, &id, &f.chat.api_key_id).await,
        Err(AppError::NotFound(_))
    ));
    db.drop().await.unwrap();
}

#[tokio::test]
async fn joined_model_inputs_preserve_binding_and_recheck_routes() {
    let f = orchestrator_fixture("joined_model_inputs").await;
    let db = &f.state.db;
    let key = &f.chat.api_key_id;
    let catalog = catalog(&f).await;
    let id = connection(&f, &f.owner, "model", Some(&catalog)).await;
    db.collection::<Document>("user_services")
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"credential_binding":"platform"}},
        )
        .await
        .unwrap();
    let bindings = db.collection::<Document>("agent_service_bindings");
    bindings
        .insert_one(doc! {"_id":"agent-binding","api_key_id":key,
        "user_service_id":&id,"user_id":&f.owner,"execution_dispatch_fence":1})
        .await
        .unwrap();
    let nodes = db.collection::<Document>("node_service_bindings");
    let node = |n| route_node(n, &catalog, &f.owner);
    nodes.insert_many([node(2), node(1)]).await.unwrap();
    let legacy = connection_binding(db, &id, key).await.unwrap();
    let before = authority::model_resolution_digest(db, &id, &f.chat, true)
        .await
        .unwrap();
    bindings
        .update_one(
            doc! {"_id":"agent-binding"},
            doc! {"$inc":{"execution_dispatch_fence":1}},
        )
        .await
        .unwrap();
    assert!(
        authority::model_bindings_match(db, &id, &f.chat, &[&legacy])
            .await
            .unwrap()
    );
    nodes
        .update_one(doc! {"_id":"route-2"}, doc! {"$set":{"priority":0}})
        .await
        .unwrap();
    assert!(
        !authority::model_bindings_match(db, &id, &f.chat, &[&legacy])
            .await
            .unwrap()
    );
    assert_ne!(
        before,
        authority::model_resolution_digest(db, &id, &f.chat, true)
            .await
            .unwrap()
    );

    // Beyond the joined read's bound all routes must still enter the digest.
    nodes.insert_many((3..=65).map(node)).await.unwrap();
    let full = connection_binding(db, &id, key).await.unwrap();
    assert!(
        authority::model_bindings_match(db, &id, &f.chat, &[&full])
            .await
            .unwrap()
    );
    nodes
        .update_one(
            doc! {"_id":"route-65"},
            doc! {"$set":{"node_id":"last-replaced"}},
        )
        .await
        .unwrap();
    assert!(
        !authority::model_bindings_match(db, &id, &f.chat, &[&full])
            .await
            .unwrap()
    );
    nodes.delete_many(doc! {"user_id":&f.owner}).await.unwrap();
    bindings
        .delete_one(doc! {"_id":"agent-binding"})
        .await
        .unwrap();
    let service = db
        .collection::<UserService>("user_services")
        .find_one(doc! {"_id":&id})
        .await
        .unwrap()
        .unwrap();
    db.collection::<Document>("user_endpoints")
        .update_one(
            doc! {"_id":&service.endpoint_id},
            doc! {"$set":{"user_id":"different-owner"}},
        )
        .await
        .unwrap();
    assert!(matches!(
        authority::model_resolution_digest(db, &id, &f.chat, true).await,
        Err(AppError::NotFound(_))
    ));
    db.drop().await.unwrap();
}

#[tokio::test]
async fn joined_model_thread_rejects_a_destroyed_agent() {
    let f = orchestrator_fixture("joined_model_thread").await;
    let db = &f.state.db;
    let key = crate::services::key_service::get_api_key(db, &f.owner, &f.chat.api_key_id)
        .await
        .unwrap();
    let current = acks::chat_for_model_revalidation(db, &key, key.state_version)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.conversation_id, f.row.id);
    assert_eq!(current.agent_id, f.chat.agent_id);
    db.collection::<Document>("assistant_agents")
        .update_one(
            doc! {"_id":&current.agent_id},
            doc! {"$set":{"destroyed_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    assert!(matches!(
        acks::chat_for_model_revalidation(db, &key, key.state_version).await,
        Err(AppError::NotFound(_))
    ));
    db.drop().await.unwrap();
}
