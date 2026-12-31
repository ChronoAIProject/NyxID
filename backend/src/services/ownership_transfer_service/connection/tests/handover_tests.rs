use super::*;
use crate::{
    handlers::{assistant_team, keys},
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
use chrono::Utc;

mod takeover_tests;

struct Bundle {
    f: Fixture,
    recipient: AuthUser,
    agent: String,
    bot: String,
}

use crate::services::{connect_link_service as links, ownership_transfer_service::reconnect as rc};

impl Bundle {
    async fn restrict_grant(&self) {
        let f = &self.f;
        f.state.db.collection::<Document>(AGENTS).update_one(doc!{"_id":&self.agent},doc!{"$set":{
            format!("guest_access.{}",f.svc.id):"read",
            format!("operation_scopes.{}",f.svc.id):{"revision":3_i64,"catalog_service_id":&f.svc.catalog_service_id,"operations":[]},
            format!("guest_operation_scopes.{}",f.svc.id):{"revision":2_i64,"catalog_service_id":&f.svc.catalog_service_id,"operations":[]}
        }}).await.unwrap();
    }

    async fn dropped(&self) -> (String, String) {
        self.restrict_grant().await;
        self.accept_without_connection().await
    }

    async fn accept_without_connection(&self) -> (String, String) {
        let f = &self.f;
        let mut exclude = vec![format!("connection:{}", f.svc.id)];
        if f.destination != f.recipient {
            flags::set_platform_override(
                &f.state.db,
                "assistant:org-agents",
                &flags::FlagTarget::Global,
                true,
                &f.owner,
            )
            .await
            .unwrap();
            exclude.extend([
                format!("automation:{}", self.trigger_id().await),
                format!("channel_bot:{}", self.bot),
            ]);
        }
        let preview = self.preview(exclude).await.unwrap();
        let invitation = self.send(preview).await.unwrap();
        let receipt = self.accept(&invitation).await.unwrap().handover.unwrap();
        let actions = serde_json::to_value(receipt.checklist).unwrap();
        let slot = actions
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["action"] == "reconnect")
            .unwrap();
        assert_eq!(slot["resolved"], false);
        (invitation, slot["slot"].as_str().unwrap().into())
    }
    async fn review_slot(&self, i: &str, s: &str) -> AppResult<serde_json::Value> {
        Ok(
            serde_json::to_value(rc::review(&self.f.state.db, &self.f.recipient, i, s).await?)
                .unwrap(),
        )
    }
    async fn confirm_slot(
        &self,
        i: &str,
        s: &str,
        version: &str,
        connection_id: Option<String>,
    ) -> AppResult<Option<links::CreatedLink>> {
        rc::confirm(
            &self.f.state.db,
            &self.f.recipient,
            &self.recipient.session_id.unwrap().to_string(),
            i,
            s,
            rc::Confirm {
                version: version.into(),
                connection_id,
            },
        )
        .await
    }
    async fn mint(&self, i: &str, s: &str) -> links::CreatedLink {
        let review = self.review_slot(i, s).await.unwrap();
        self.confirm_slot(i, s, review["version"].as_str().unwrap(), None)
            .await
            .unwrap()
            .unwrap()
    }
    async fn complete_slot(
        &self,
        created: &links::CreatedLink,
    ) -> AppResult<links::CompleteResult> {
        let f = &self.f;
        let value = zeroize::Zeroizing::new(format!("{}:{}", rand::random::<u32>(), id()));
        Box::pin(links::complete(
            &f.state.db,
            &f.state.encryption_keys,
            &f.recipient,
            &created.raw_token,
            links::CompleteInput {
                credential: (created.link.service_slug == "api-telegram-bot")
                    .then_some(value.as_str()),
                name: None,
                use_platform_key: None,
                endpoint_url: None,
                oauth_client_id: None,
                oauth_client_secret: None,
            },
            false,
        ))
        .await
    }
}

#[tokio::test]
async fn reconnect_hosted_oauth_and_device_retry_denial_grace_and_recovery() {
    for device in [false, true] {
        let b = Box::pin(Bundle::new(1)).await;
        let (i, s) = b.dropped().await;
        let f = &b.f;
        let db = &f.state.db;
        let mut provider = links::tests::test_oauth_provider();
        provider.id = id();
        provider.slug = format!("oauth-{}", id());
        provider.supports_oauth_scopes = true;
        crate::services::credential_test_fixtures::provider_client(
            &f.state.encryption_keys,
            &mut provider,
            &id(),
            Some(&id()),
        )
        .await;
        if device {
            provider.provider_type = "device_code".into();
            provider.device_code_url = Some("https://example.invalid/device".to_owned());
        }
        let catalog = links::tests::insert_scope_catalog(db, &provider).await;
        db.collection::<Document>(RECEIPTS).update_one(doc!{"invitation_id":&i},doc!{"$set":{
            "handover.reconnect.0.catalog":&catalog.id,"handover.reconnect.0.provider":&provider.id,
            "handover.reconnect.0.scopes":["read"],
            "handover.reconnect.0.grants.0.operations.catalog_service_id":&catalog.id,
            "handover.reconnect.0.grants.0.guest_operations.catalog_service_id":&catalog.id,
        }}).await.unwrap();
        let providers = db.collection::<Document>(crate::models::provider_config::COLLECTION_NAME);
        let unsupported = if device {
            doc! {"device_code_format":"openai"}
        } else {
            doc! {"supports_oauth_scopes":false}
        };
        providers
            .update_one(doc! {"_id":&provider.id}, doc! {"$set":unsupported})
            .await
            .unwrap();
        let review = b.review_slot(&i, &s).await.unwrap();
        assert_eq!(review["unsupported"], true);
        assert!(
            b.confirm_slot(&i, &s, review["version"].as_str().unwrap(), None)
                .await
                .is_err()
        );
        providers
            .update_one(
                doc! {"_id":&provider.id},
                doc! {"$set":{"device_code_format":"rfc8628","supports_oauth_scopes":true}},
            )
            .await
            .unwrap();
        let first = b.mint(&i, &s).await;
        let connection = match b.complete_slot(&first).await.unwrap() {
            links::CompleteResult::OauthRequired { connection_id, .. } if !device => connection_id,
            links::CompleteResult::DeviceCodeRequired { connection_id, .. } if device => {
                connection_id
            }
            _ => panic!("expected authorization"),
        };
        let rows = db.collection::<Document>("connect_links");
        let pinned = rows
            .find_one(doc! {"_id":&first.link.id})
            .await
            .unwrap()
            .unwrap();
        let service = pinned.get_str("completed_user_service_id").unwrap();
        assert!(
            links::record_provider_error(
                db,
                &first.link.id,
                &f.recipient,
                "provider_access_denied"
            )
            .await
            .unwrap()
        );
        crate::services::user_api_key_service::fail_oauth_placeholders(
            db,
            &f.recipient,
            &provider.id,
            Some(&connection),
            "access_denied",
        )
        .await
        .unwrap();
        let expired = bson::DateTime::from_chrono(Utc::now() - chrono::Duration::hours(1));
        rows.update_one(
            doc! {"_id":&first.link.id},
            doc! {"$set":{"expires_at":expired}},
        )
        .await
        .unwrap();
        assert!(b.complete_slot(&first).await.is_err());
        let second = b.mint(&i, &s).await;
        assert_eq!(
            second.link.completed_user_service_id.as_deref(),
            Some(service)
        );
        // The first submission has provisioned the placeholder and still owns the pin.
        let claim = id();
        rows.update_one(
            doc! {"_id":&second.link.id},
            doc! {
            "$set":{"completion_claim_id":&claim,"completion_claim_at":bson::DateTime::now()},
            "$unset":{"completed_user_service_id":"","handover.key_id":"","handover.epoch":""}},
        )
        .await
        .unwrap();
        assert!(matches!(
            b.complete_slot(&second).await,
            Err(AppError::ConnectLinkCompletionInProgress)
        ));
        // Only after that exact claim becomes stale can the next submission recover.
        assert_eq!(rows.update_one(doc!{"_id":&second.link.id,"completion_claim_id":claim,"completed_user_service_id":null},
            doc!{"$set":{"completion_claim_at":expired}}).await.unwrap().matched_count,1);
        assert!(b.complete_slot(&second).await.is_ok());
        assert_eq!(
            db.collection::<Document>(SERVICES)
                .count_documents(doc! {"user_id":&f.recipient,"slug":&f.svc.slug})
                .await
                .unwrap(),
            1
        );
        let keys = db.collection::<Document>(KEYS);
        let filter = doc! {"connection_id":&connection,"user_id":&f.recipient};
        keys.update_one(filter.clone(),doc!{"$set":{"status":"active","credential_epoch":2_i64,
            "access_token_encrypted":bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes:vec![0;32]}}}).await.unwrap();
        assert_eq!(b.review_slot(&i, &s).await.unwrap()["unsupported"], true);
        assert!(
            links::complete_oauth_callback(db, &second.link.id, &f.recipient, &connection)
                .await
                .is_err()
        );
        keys.update_one(filter, doc! {"$set":{"token_scopes":"read"}})
            .await
            .unwrap();
        rows.update_one(
            doc! {"_id":&second.link.id},
            doc! {"$set":{"expires_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
        let view = Box::pin(links::complete_oauth_callback(
            db,
            &second.link.id,
            &f.recipient,
            &connection,
        ))
        .await
        .unwrap();
        assert_eq!(
            view.link.completed_user_service_id.as_deref(),
            Some(service)
        );
        assert!(b.review_slot(&i, &s).await.is_err());
    }
}

#[tokio::test]
async fn deleting_granted_connection_clears_specialist_access() {
    let b = Box::pin(Bundle::new(1)).await;
    b.restrict_grant().await;
    let f = &b.f;
    let id = &f.svc.id;
    assert_grant_views(f, &f.owner, &b.agent, Some(id)).await;
    delete_connection(f, &f.owner, id).await;
    assert_grant_removed(f, &b.agent).await;
}

#[tokio::test]
async fn connection_transfer_removes_grant_from_retained_specialist() {
    let b = Box::pin(Bundle::new(1)).await;
    b.restrict_grant().await;
    let f = &b.f;
    assert_grant_views(f, &f.owner, &b.agent, Some(&f.svc.id)).await;
    let (_, _, invitation) = f.invite().await;
    f.accept(&invitation).await.unwrap();
    assert_grant_removed(f, &b.agent).await;
}

#[tokio::test]
async fn physical_connection_delete_removes_specialist_grant() {
    let b = Box::pin(Bundle::new(1)).await;
    b.restrict_grant().await;
    let f = &b.f;
    let result = crate::services::service_history::collection::<UserService>(&f.state.db, SERVICES)
        .delete_many(doc! {"user_id":&f.owner, "_id":&f.svc.id})
        .await
        .unwrap();
    assert_eq!(result.deleted_count, 1);
    assert_grant_removed(f, &b.agent).await;
}

async fn assert_grant_removed(f: &Fixture, specialist: &str) {
    let id = &f.svc.id;
    assert_grant_views(f, &f.owner, specialist, None).await;
    let agent = team::live_specialist(&f.state.db, &f.owner, specialist)
        .await
        .unwrap();
    assert!(agent.grants.service_ids.is_empty());
    assert!(!agent.guest_access.contains_key(id));
    assert!(!agent.operation_scopes.contains_key(id));
    assert!(!agent.guest_operation_scopes.contains_key(id));
    assert_eq!(agent.operation_scope_revisions[id], 4);
    assert_eq!(agent.guest_operation_scope_revisions[id], 3);
}

async fn delete_connection(f: &Fixture, owner: &str, id: &str) {
    let Json(result) = Box::pin(keys::delete_key(
        State(f.state.clone()),
        test_utils::test_auth_user(owner),
        Default::default(),
        Path(id.to_owned()),
        Query(Default::default()),
    ))
    .await
    .unwrap();
    assert!(result.deleted);
}

async fn assert_grant_views(f: &Fixture, owner: &str, agent: &str, expected: Option<&str>) {
    flags::set_platform_override(
        &f.state.db,
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        &flags::FlagTarget::Global,
        true,
        owner,
    )
    .await
    .unwrap();
    let state = State(f.state.clone());
    let auth = test_utils::test_auth_user(owner);
    let Json(details) = Box::pin(assistant_team::get_agent(
        state.clone(),
        auth.clone(),
        Path(agent.to_owned()),
    ))
    .await
    .unwrap();
    let slugs: Vec<_> = expected.iter().map(|_| &f.svc.slug).collect();
    assert_eq!(details["agent"]["services"], serde_json::json!(slugs));
    let Json(ordinary) = Box::pin(assistant_team::agent_operations(
        state.clone(),
        auth.clone(),
        Path(agent.to_owned()),
    ))
    .await
    .unwrap();
    let Json(guest) = Box::pin(assistant_team::guest_operations(
        state,
        auth,
        Path(agent.to_owned()),
    ))
    .await
    .unwrap();
    for options in [ordinary, guest] {
        assert_eq!(options.len(), usize::from(expected.is_some()));
        if let Some(id) = expected {
            assert_eq!(options[0].service_id, id);
            assert!(!options[0].all_operations);
        }
    }
}

#[tokio::test]
async fn reconnect_existing_then_delete_then_hosted_replaces_specialist_grant() {
    let b = Box::pin(Bundle::new(1)).await;
    let (i, s) = b.dropped().await;
    let f = &b.f;
    let db = &f.state.db;
    let mine = destination_connection(f).await;
    let review = b.review_slot(&i, &s).await.unwrap();
    let agent = review["grants"][0]["specialist"].as_str().unwrap();
    let trigger = review["automations"][0].as_str().unwrap();
    let version = review["choices"][0]["version"].as_str().unwrap();
    b.confirm_slot(&i, &s, version, Some(mine.id.clone()))
        .await
        .unwrap();
    assert_grant_views(f, &f.recipient, agent, Some(&mine.id)).await;
    delete_connection(f, &f.recipient, &mine.id).await;
    let reopened = b.review_slot(&i, &s).await.unwrap();
    assert_ne!(review["version"], reopened["version"]);
    assert!(reopened["choices"].as_array().unwrap().is_empty());
    let link = b.mint(&i, &s).await;
    let links::CompleteResult::Completed(view) = b.complete_slot(&link).await.unwrap() else {
        panic!("expected hosted completion")
    };
    let replacement = view.link.completed_user_service_id.unwrap();
    assert_ne!(replacement, mine.id);
    assert_grant_views(f, &f.recipient, agent, Some(&replacement)).await;
    let moved = team::live_specialist(db, &f.recipient, agent)
        .await
        .unwrap();
    assert_eq!(moved.grants.service_ids, std::slice::from_ref(&replacement));
    assert_eq!(moved.guest_access[&replacement].as_str(), "read");
    assert!(moved.operation_scopes[&replacement].operations.is_empty());
    assert!(
        moved.guest_operation_scopes[&replacement]
            .operations
            .is_empty()
    );
    assert!(!moved.guest_access.contains_key(&mine.id));
    assert!(!moved.operation_scopes.contains_key(&mine.id));
    assert!(!moved.guest_operation_scopes.contains_key(&mine.id));
    assert_eq!(moved.operation_scope_revisions[&mine.id], 2);
    assert_eq!(moved.guest_operation_scope_revisions[&mine.id], 2);
    assert_eq!(
        db.collection::<Document>(TRIGGERS)
            .count_documents(doc! {"_id":trigger,"user_service_id":&replacement})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn reconnect_deletion_reopens_and_drops_missing_automation() {
    let b = Box::pin(Bundle::new(1)).await;
    let (i, s) = b.dropped().await;
    let f = &b.f;
    let db = &f.state.db;
    let before = b.review_slot(&i, &s).await.unwrap();
    let id = before["automations"][0].as_str().unwrap();
    db.collection::<Document>(TRIGGERS)
        .delete_one(doc! {"_id":id})
        .await
        .unwrap();
    let after = b.review_slot(&i, &s).await.unwrap();
    assert_ne!(after["version"], before["version"]);
    assert_eq!(after["dropped"][0], id);
    let first = b.mint(&i, &s).await;
    let links::CompleteResult::Completed(view) = b.complete_slot(&first).await.unwrap() else {
        panic!("completion")
    };
    let agent = before["grants"][0]["specialist"].as_str().unwrap();
    let previous = view.link.completed_user_service_id.unwrap();
    db.collection::<Document>(SERVICES)
        .update_one(doc! {"_id":&previous}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_grant_views(f, &f.recipient, agent, Some(&previous)).await;
    // Simulate a deletion from before grant cleanup was introduced.
    db.collection::<Document>(SERVICES)
        .update_one(
            doc! {"_id":&previous},
            doc! {"$set":{"deleted_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    assert_grant_views(f, &f.recipient, agent, None).await;
    let reopened = b.review_slot(&i, &s).await.unwrap();
    assert_ne!(after["version"], reopened["version"]);
    let second = b.mint(&i, &s).await;
    let links::CompleteResult::Completed(view) = b.complete_slot(&second).await.unwrap() else {
        panic!("expected hosted completion")
    };
    let moved = team::live_specialist(db, &f.recipient, agent)
        .await
        .unwrap();
    assert_eq!(
        moved.grants.service_ids,
        [view.link.completed_user_service_id.unwrap()]
    );
    assert!(!moved.operation_scopes.contains_key(&previous));
    assert!(!moved.guest_operation_scopes.contains_key(&previous));
    assert!(!moved.guest_access.contains_key(&previous));
}

#[tokio::test]
async fn reconnect_existing_rechecks_identity_epoch_scopes_and_replay() {
    let b = Box::pin(Bundle::new(1)).await;
    let f = &b.f;
    let db = &f.state.db;
    let (i, s) = b.dropped().await;
    let initial = b.review_slot(&i, &s).await.unwrap();
    assert!(initial["choices"].as_array().unwrap().is_empty());
    assert!(
        b.confirm_slot(
            &i,
            &s,
            initial["version"].as_str().unwrap(),
            Some(f.svc.id.clone())
        )
        .await
        .is_err()
    );
    let mine = destination_connection(f).await;
    let review = b.review_slot(&i, &s).await.unwrap();
    let version = review["choices"][0]["version"].as_str().unwrap();
    for denied in [
        doc! {"credential_binding":"platform"},
        doc! {"credential_binding":"user","source":"auto_provision"},
        doc! {"source":"platform_key"},
    ] {
        db.collection::<Document>(SERVICES)
            .update_one(doc! {"_id":&mine.id}, doc! {"$set":denied})
            .await
            .unwrap();
        let hidden = b.review_slot(&i, &s).await.unwrap();
        assert!(hidden["choices"].as_array().unwrap().is_empty());
        assert!(
            b.confirm_slot(&i, &s, version, Some(mine.id.clone()))
                .await
                .is_err()
        );
    }
    db.collection::<Document>(SERVICES)
        .update_one(doc! {"_id":&mine.id}, doc! {"$unset":{"source":""}})
        .await
        .unwrap();
    let keys = db.collection::<Document>(KEYS);
    let filter = doc! {"_id":&mine.api_key_id};
    let original = keys.find_one(filter.clone()).await.unwrap().unwrap();
    let provider = original.get_str("provider_config_id").unwrap();
    for change in [
        doc! {"provider_config_id":id()},
        doc! {"provider_config_id":provider,"credential_epoch":2_i64},
    ] {
        keys.update_one(filter.clone(), doc! {"$set":change})
            .await
            .unwrap();
        assert!(
            b.confirm_slot(&i, &s, version, Some(mine.id.clone()))
                .await
                .is_err()
        );
    }
    db.collection::<Document>(SERVICES)
        .update_one(doc! {"_id":&mine.id}, doc! {"$set":{"slug":"other"}})
        .await
        .unwrap();
    assert!(
        b.review_slot(&i, &s).await.unwrap()["choices"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    db.collection::<Document>(SERVICES)
        .update_one(doc! {"_id":&mine.id}, doc! {"$set":{"slug":&f.svc.slug}})
        .await
        .unwrap();
    let receipts = db.collection::<Document>(RECEIPTS);
    receipts
        .update_one(
            doc! {"invitation_id":&i},
            doc! {"$set":{"handover.reconnect.0.scopes":["read"]}},
        )
        .await
        .unwrap();
    assert!(
        b.review_slot(&i, &s).await.unwrap()["choices"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    keys.update_one(filter, doc! {"$set":{"token_scopes":"read"}})
        .await
        .unwrap();
    let agent = initial["grants"][0]["specialist"].as_str().unwrap();
    db.collection::<Document>(AGENTS)
        .update_one(
            doc! {"_id":agent},
            doc! {"$addToSet":{"grants.service_ids":&mine.id},
            "$set":{format!("guest_access.{}",mine.id):"all"}},
        )
        .await
        .unwrap();
    let refreshed = b.review_slot(&i, &s).await.unwrap();
    assert_eq!(refreshed["choices"][0]["existing"][0]["broader"], true);
    let current = refreshed["choices"][0]["version"].as_str().unwrap();
    for _ in 0..2 {
        assert!(
            b.confirm_slot(&i, &s, current, Some(mine.id.clone()))
                .await
                .unwrap()
                .is_none()
        );
    }
    assert!(
        db.collection::<Document>(AGENTS)
            .find_one(doc! {"_id":agent,format!("guest_access.{}",mine.id):"all"})
            .await
            .unwrap()
            .is_some()
    );
}

async fn destination_connection(f: &Fixture) -> UserService {
    let db = &f.state.db;
    let value = zeroize::Zeroizing::new(format!("{}:{}", rand::random::<u32>(), id()));
    Box::pin(unified_key_service::create_key(
        db,
        &f.state.encryption_keys,
        &f.destination,
        &f.recipient,
        Some("api-telegram-bot"),
        None,
        &value,
        "My connection",
        Some(&f.svc.slug),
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
    .service
}

#[tokio::test]
async fn reconnect_org_default_guest_works_without_channels() {
    for existing in [false, true] {
        let b = Box::pin(Bundle::for_destination(1, true)).await;
        let f = &b.f;
        let (i, s) = b.accept_without_connection().await;
        assert!(
            !flags::personal_flag_enabled(
                &f.state.db,
                &f.recipient,
                crate::services::org_channel_service::FLAG
            )
            .await
            .unwrap()
        );
        let mine = if existing {
            Some(destination_connection(f).await)
        } else {
            None
        };
        let review = b.review_slot(&i, &s).await.unwrap();
        assert_eq!(review["guest_policy_blocked"], false);
        let id = if let Some(mine) = mine {
            let version = review["choices"][0]["version"].as_str().unwrap();
            assert!(
                b.confirm_slot(&i, &s, version, Some(mine.id.clone()))
                    .await
                    .unwrap()
                    .is_none()
            );
            mine.id
        } else {
            let link = b.mint(&i, &s).await;
            let links::CompleteResult::Completed(view) = b.complete_slot(&link).await.unwrap()
            else {
                panic!("expected completion")
            };
            view.link.completed_user_service_id.unwrap()
        };
        let agent=f.state.db.collection::<crate::models::assistant_agent::AssistantAgent>(AGENTS)
            .find_one(doc!{"_id":review["grants"][0]["specialist"].as_str().unwrap(),"user_id":&f.destination}).await.unwrap().unwrap();
        assert!(agent.grants.service_ids.contains(&id));
        assert_eq!(
            agent
                .guest_access
                .get(&id)
                .copied()
                .unwrap_or_default()
                .as_str(),
            "use"
        );
        assert!(!agent.guest_operation_scopes.contains_key(&id));
    }
}

#[tokio::test]
async fn reconnect_org_restricted_guest_blocks_before_mint() {
    let b = Box::pin(Bundle::for_destination(1, true)).await;
    let f = &b.f;
    let (i, s) = b.dropped().await;
    let review = b.review_slot(&i, &s).await.unwrap();
    assert_eq!(review["guest_policy_blocked"], true);
    assert_eq!(review["grants"][0]["guest_level"], "read");
    assert!(
        matches!(b.confirm_slot(&i,&s,review["version"].as_str().unwrap(),None).await,Err(AppError::Forbidden(reason)) if reason.contains("guest restrictions"))
    );
    assert_eq!(
        f.state
            .db
            .collection::<Document>("connect_links")
            .count_documents(doc! {"handover.invitation":&i})
            .await
            .unwrap(),
        0
    );
    let mine = destination_connection(f).await;
    let review = b.review_slot(&i, &s).await.unwrap();
    assert!(matches!(
        b.confirm_slot(
            &i,
            &s,
            review["choices"][0]["version"].as_str().unwrap(),
            Some(mine.id)
        )
        .await,
        Err(AppError::Forbidden(_))
    ));
}

#[tokio::test]
async fn reconnect_revoked_admin_cannot_finish() {
    let b = Box::pin(Bundle::for_destination(1, true)).await;
    let (i, s) = b.accept_without_connection().await;
    let link = b.mint(&i, &s).await;
    let f = &b.f;
    f.state
        .db
        .collection::<Document>(MEMBERS)
        .update_one(
            doc! {"org_user_id":&f.destination,"member_user_id":&f.recipient},
            doc! {"$set":{"role":"member"}},
        )
        .await
        .unwrap();
    assert!(b.complete_slot(&link).await.is_err());
}

#[tokio::test]
async fn reconnect_hosted_installs_once_and_checks_live_setup() {
    let b = Box::pin(Bundle::new(1)).await;
    let (i, s) = b.dropped().await;
    let f = &b.f;
    let db = &f.state.db;
    let review = b.review_slot(&i, &s).await.unwrap();
    let agent = review["grants"][0]["specialist"].as_str().unwrap();
    let trigger = review["automations"][0].as_str().unwrap();
    let t = db
        .collection::<Trigger>(TRIGGERS)
        .find_one(doc! {"_id":trigger})
        .await
        .unwrap()
        .unwrap();
    let denied = Box::pin(triggers::update(
        db,
        &f.state.encryption_keys,
        &t,
        triggers::UpdateInput {
            status: Some(TriggerStatus::Active),
            overlap: None,
            label: None,
            delivery: None,
            schedule: None,
        },
    ))
    .await;
    assert!(
        matches!(denied,Err(AppError::Conflict(message)) if message.contains("/orgs#handover-"))
    );
    let link = b.mint(&i, &s).await;
    let links::CompleteResult::Completed(view) = b.complete_slot(&link).await.unwrap() else {
        panic!("expected completion")
    };
    let key = view.link.completed_user_service_id.unwrap();
    assert!(b.complete_slot(&link).await.is_err());
    let moved = db
        .collection::<crate::models::assistant_agent::AssistantAgent>(AGENTS)
        .find_one(doc! {"_id":agent})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(moved.grants.service_ids, vec![key.clone()]);
    assert_eq!(moved.guest_access[&key].as_str(), "read");
    assert!(moved.operation_scopes[&key].operations.is_empty());
    assert!(moved.guest_operation_scopes[&key].operations.is_empty());
    assert_eq!(
        db.collection::<Document>(TRIGGERS)
            .update_one(
                doc! {"_id":trigger,"user_service_id":&key},
                doc! {"$set":{"schedule_state.transfer_setup.rotate_webhook":false}}
            )
            .await
            .unwrap()
            .matched_count,
        1
    );
    db.collection::<Document>(BOTS)
        .update_one(
            doc! {"_id":&b.bot},
            doc! {"$set":{"last_verification.status":"verified","last_verification.completed_at":bson::DateTime::from_millis(1)}},
        )
        .await
        .unwrap();
    let old = serde_json::to_value(h::receipts(db, &f.recipient).await.unwrap()).unwrap();
    assert!(
        old[0]["checklist"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "verify_bot" && a["resolved"] == false)
    );
    db.collection::<Document>(BOTS)
        .update_one(
            doc! {"_id":&b.bot},
            doc! {"$set":{"last_verification.completed_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    let list = serde_json::to_value(h::receipts(db, &f.recipient).await.unwrap()).unwrap();
    assert!(
        list[0]["checklist"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["resolved"] == true)
    );
}

#[tokio::test]
async fn reconnect_rejects_stale_consent_moved_agent_and_bad_callers() {
    let b = Box::pin(Bundle::new(1)).await;
    let (i, s) = b.dropped().await;
    let f = &b.f;
    assert!(b.confirm_slot(&i, &s, "stale", None).await.is_err());
    for method in [
        crate::mw::auth::AuthMethod::ApiKey,
        crate::mw::auth::AuthMethod::Delegated,
    ] {
        let mut auth = b.recipient.clone();
        auth.auth_method = method;
        assert!(
            api::reconnect_review(State(f.state.clone()), auth, Path((i.clone(), s.clone())))
                .await
                .is_err()
        );
    }
    let link = b.mint(&i, &s).await;
    let review = b.review_slot(&i, &s).await.unwrap();
    f.state
        .db
        .collection::<Document>(AGENTS)
        .update_one(
            doc! {"_id":review["grants"][0]["specialist"].as_str().unwrap()},
            doc! {"$set":{"destroyed_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    assert!(b.complete_slot(&link).await.is_err());
}

#[tokio::test]
async fn reconnect_flags_readiness_expiry_and_erasure() {
    for sender in [false, true] {
        let b = Box::pin(Bundle::new(1)).await;
        let (i, s) = b.dropped().await;
        let f = &b.f;
        let db = &f.state.db;
        let expired = b.mint(&i, &s).await;
        let links = db.collection::<Document>("connect_links");
        links
            .update_one(
                doc! {"_id":&expired.link.id},
                doc! {"$set":{"expires_at":bson::DateTime::now()}},
            )
            .await
            .unwrap();
        assert!(b.complete_slot(&expired).await.is_err());
        let link = b.mint(&i, &s).await;
        let mut tx = db.client().start_session().await.unwrap();
        tx.start_transaction().await.unwrap();
        crate::services::erasure_admission::close_in_session(
            db,
            if sender { &f.owner } else { &f.recipient },
            &mut tx,
        )
        .await
        .unwrap();
        tx.commit_transaction().await.unwrap();
        assert!(b.complete_slot(&link).await.is_err());
        assert!(
            links
                .find_one(doc! {"_id":&link.link.id,"status":"cancelled","handover":null})
                .await
                .unwrap()
                .is_some()
        );
        assert!(b.confirm_slot(&i, &s, "stale", None).await.is_err());
    }
    let b = Box::pin(Bundle::new(1)).await;
    let (i, s) = b.dropped().await;
    let f = &b.f;
    let db = &f.state.db;
    flags::set_platform_override(
        db,
        flags::COMBINED_OFFER,
        &flags::FlagTarget::Global,
        false,
        &f.owner,
    )
    .await
    .unwrap();
    assert!(b.review_slot(&i, &s).await.is_err());
    let list = serde_json::to_value(h::receipts(db, &f.recipient).await.unwrap()).unwrap();
    assert!(list[0]["checklist"][0].get("resolved").is_none());
    flags::set_platform_override(
        db,
        flags::COMBINED_OFFER,
        &flags::FlagTarget::Global,
        true,
        &f.owner,
    )
    .await
    .unwrap();
    let replica = security_readiness_service::overlapping_test_replica(db).await;
    security_readiness_service::remove_test_replica_capability(db, &replica, rc::READINESS).await;
    assert!(b.review_slot(&i, &s).await.is_err());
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
    b.restrict_grant().await;
    let f = &b.f;
    let mut retained = team::live_specialist(&f.state.db, &f.owner, &b.agent)
        .await
        .unwrap();
    retained.id = id();
    retained.name = "retained".into();
    retained.home_conversation_id = None;
    f.state
        .db
        .collection::<crate::models::assistant_agent::AssistantAgent>(AGENTS)
        .insert_one(&retained)
        .await
        .unwrap();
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
    assert_eq!(agent.guest_access[&moved.id].as_str(), "read");
    assert!(agent.operation_scopes[&moved.id].operations.is_empty());
    assert!(
        agent.guest_operation_scopes[&moved.id]
            .operations
            .is_empty()
    );
    assert_grant_removed(f, &retained.id).await;
    let archived = team::specialist(&f.state.db, &f.owner, &b.agent)
        .await
        .unwrap();
    assert!(archived.destroyed_at.is_some());
    assert_eq!(archived.operation_scopes[&f.svc.id].revision, 3);
    assert_eq!(archived.guest_operation_scopes[&f.svc.id].revision, 2);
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

#[tokio::test]
async fn reconnect_accepts_either_media_scope_for_the_same_provider() {
    let b = Box::pin(Bundle::new(1)).await;
    let (invitation, slot) = b.dropped().await;
    let db = &b.f.state.db;
    let catalog = db
        .collection::<DownstreamService>(CATALOG)
        .find_one(doc! {"slug":"api-twitter"})
        .await
        .unwrap()
        .unwrap();
    let mine = destination_connection(&b.f).await;
    db.collection::<Document>(SERVICES)
        .update_one(
            doc! {"_id": &mine.id},
            doc! {"$set": {"catalog_service_id": &catalog.id}},
        )
        .await
        .unwrap();
    let mut key = db
        .collection::<UserApiKey>(KEYS)
        .find_one(doc! {"_id": &mine.api_key_id})
        .await
        .unwrap()
        .unwrap();
    key.provider_config_id
        .clone_from(&catalog.provider_config_id);
    key.credential_type = "oauth2".into();
    key.access_token_encrypted = key.credential_encrypted.take();
    for (required, granted) in [("media.write", "media"), ("media", "media.write")] {
        db.collection::<Document>(RECEIPTS)
            .update_one(
                doc! {"invitation_id": &invitation},
                doc! {"$set": {
                    "handover.reconnect.0.catalog": &catalog.id,
                    "handover.reconnect.0.provider": &catalog.provider_config_id,
                    "handover.reconnect.0.scopes": [required],
                }},
            )
            .await
            .unwrap();
        key.token_scopes = Some(granted.into());
        db.collection::<UserApiKey>(KEYS)
            .replace_one(doc! {"_id": &key.id}, &key)
            .await
            .unwrap();
        let review = b.review_slot(&invitation, &slot).await.unwrap();
        assert_eq!(review["choices"][0]["id"], mine.id);
    }
}
