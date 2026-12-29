//! One set of transport contracts on both supported targets.

use http::{Request, Response, StatusCode};
use nyxid_api::*;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use tokio::test as run;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use wasm_bindgen_test::wasm_bindgen_test as run;

type Answer = Result<Response<Vec<u8>>, NoAnswer>;

#[derive(Clone, Default)]
struct StandIn {
    requests: Arc<Mutex<VecDeque<Request<Vec<u8>>>>>,
    answers: Arc<Mutex<VecDeque<Answer>>>,
}

impl Transport for StandIn {
    fn send(&self, mut request: Request<Vec<u8>>, limit: usize) -> ResponseFuture<'_> {
        request.extensions_mut().insert(limit);
        self.requests.lock().unwrap().push_back(request);
        let response = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected repeat");
        Box::pin(async { response })
    }
}

impl StandIn {
    fn client(&self) -> Client {
        Client::new(
            "https://example.test/gateway/",
            self.clone(),
            Credential::Bearer("test-bearer".into()),
        )
        .unwrap()
    }

    fn answer(&self, status: u16, body: Value) {
        self.push(Ok(Response::builder()
            .status(status)
            .body(serde_json::to_vec(&body).unwrap())
            .unwrap()));
    }

    fn push(&self, answer: Answer) {
        self.answers.lock().unwrap().push_back(answer);
    }

    fn sent(&self) -> Request<Vec<u8>> {
        self.requests.lock().unwrap().pop_front().unwrap()
    }
}

fn input<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

#[run]
async fn one_request_per_call_and_a_lost_creation_can_be_identified() {
    let t = StandIn::default();
    let api = t.client();
    let key = IdempotencyKey::new("attempt-1").unwrap();
    let node = input(json!({"name":"station"}));
    t.push(Err(NoAnswer::Lost));
    let error = api
        .node_create_registration_token(&node, &key)
        .await
        .unwrap_err();
    assert!(error.outcome_unknown());
    assert_eq!(t.requests.lock().unwrap().len(), 1);

    for (reason, uncertain) in [
        ("idempotency_unsettled", true),
        ("idempotency_mismatch", false),
        ("idempotency_completed", false),
    ] {
        t.answer(
            409,
            json!({"error":"conflict","error_code":1004,"message":"private","details":{
            "reason":reason,"resource_id":"original","secret_unavailable":true}}),
        );
        let error = api
            .node_create_registration_token(&node, &key)
            .await
            .unwrap_err();
        assert_eq!(error.outcome_unknown(), uncertain);
        let Error::Http(refusal) = error else {
            panic!()
        };
        match (reason, refusal.creation.unwrap()) {
            (
                "idempotency_completed",
                CreationConflict::Completed {
                    resource_id,
                    secret_unavailable,
                },
            ) => {
                assert_eq!(resource_id, "original");
                assert!(secret_unavailable);
            }
            ("idempotency_mismatch", CreationConflict::Mismatch)
            | ("idempotency_unsettled", CreationConflict::Unsettled) => {}
            _ => panic!(),
        }
    }
    for _ in 0..4 {
        let sent = t.sent();
        assert_eq!(sent.uri().path(), "/gateway/api/v1/nodes/register-token");
        assert_eq!(sent.method(), "POST");
        assert_eq!(sent.headers()["idempotency-key"], "attempt-1");
        assert!(sent.headers()["idempotency-key"].is_sensitive());
        assert_eq!(sent.headers()["authorization"], "Bearer test-bearer");
        assert!(sent.headers()["authorization"].is_sensitive());
        assert_eq!(sent.body(), br#"{"name":"station"}"#);
    }
}

#[run]
async fn status_and_error_key_survive_unfamiliar_envelopes() {
    let t = StandIn::default();
    let api = t.client();
    for status in [401, 403, 404, 409, 429, 500, 503] {
        t.answer(status,json!({"error":"new-private-key","error_code":12900,"message":"private","extra":"private"}));
        let error = api.list_nodes().await.unwrap_err();
        assert_eq!(error.status().unwrap().as_u16(), status);
        assert!(!format!("{error} {error:?}").contains("private"));
        let Error::Http(e) = error else { panic!() };
        assert_eq!(e.error.as_deref(), Some("new-private-key"));
        assert_eq!(e.error_code, Some(12900));
        assert!(e.creation.is_none());
    }
    t.answer(
        409,
        json!({"error":"conflict","error_code":1004,
            "details":{"reason":"future","other":"private"}}),
    );
    let err = api.list_nodes().await.unwrap_err();
    assert!(err.outcome_unknown());
    let Error::Http(e) = err else { panic!() };
    assert!(e.creation.is_none());
    assert!(!format!("{e:?} {:?}", e.details).contains("private"));
    assert_eq!(e.details.unwrap().expose()["reason"], "future");
    t.push(Ok(Response::builder()
        .status(502)
        .body(b"private".to_vec())
        .unwrap()));
    let err = api.list_nodes().await.unwrap_err();
    assert_eq!(err.status(), Some(StatusCode::BAD_GATEWAY));
    assert!(err.outcome_unknown());
    t.push(Err(NoAnswer::Connection));
    let err = api.list_nodes().await.unwrap_err();
    assert!(!err.outcome_unknown());
    assert_eq!(err.status(), None);
}

#[run]
async fn tokens_and_unknown_data_never_appear_in_debug() {
    let t = StandIn::default();
    let api = t
        .client()
        .with_credential(Credential::ApiKey("private".into()));
    let key = IdempotencyKey::new("private").unwrap();
    t.answer(200,json!({"token_id":"id","token":"private","name":"station","expires_at":"soon","new_field":"private"}));
    let answer = api
        .node_create_registration_token(&input(json!({"name":"station"})), &key)
        .await
        .unwrap();
    assert_eq!(answer.body.token.expose(), "private");
    assert_eq!(answer.body.extra["new_field"], "private");
    assert!(!format!("{api:?} {key:?} {answer:?} {:?}", answer.body).contains("private"));
    let sent = t.sent();
    assert!(sent.headers()["x-api-key"].is_sensitive());
    assert!(!sent.headers().contains_key("authorization"));
    assert!(!sent.uri().to_string().contains("private"));
    let managed: ChannelManagedCompleteRequest =
        input(json!({"label":"private","new_platform_secret":"private"}));
    assert_eq!(managed.extra["new_platform_secret"].expose(), "private");
    assert!(!format!("{managed:?}").contains("private"));
}

#[run]
async fn binary_attachment_keeps_media_type_and_checks_the_transport_limit() {
    let t = StandIn::default();
    let api = t.client().with_limits(Duration::from_secs(30), 3);
    for _ in 0..2 {
        t.push(Ok(Response::builder()
            .header("content-type", "image/webp")
            .body(vec![255, 0, 1])
            .unwrap()));
    }
    let attachment = api
        .channel_relay_attachment("a/b?#%", 3)
        .await
        .unwrap()
        .body;
    assert_eq!(attachment.content_type.as_deref(), Some("image/webp"));
    assert_eq!(attachment.bytes, vec![255, 0, 1]);
    let sent = t.sent();
    assert_eq!(
        sent.uri().path(),
        "/gateway/api/v1/channel-relay/messages/a%2Fb%3F%23%25/attachments/3"
    );
    assert_eq!(sent.headers()["accept"], "*/*");
    assert_eq!(sent.extensions().get::<usize>(), Some(&3));
    let error = api
        .with_limits(Duration::from_secs(30), 2)
        .channel_relay_attachment("m", 0)
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(StatusCode::OK));
    assert!(error.outcome_unknown());
}

#[run]
async fn invalid_inputs_never_reach_the_transport() {
    let t = StandIn::default();
    for root in [
        "http://example.test",
        "https://user@example.test",
        "https://example.test/?q",
        "https://example.test/#x",
    ] {
        assert!(Client::new(root, t.clone(), Credential::Anonymous).is_err());
    }
    for key in ["", "white space", "bad\n", &"k".repeat(129)] {
        assert!(IdempotencyKey::new(key).is_err());
    }
    for id in ["", ".", "..", "bad\n"] {
        assert!(matches!(t.client().get_node(id).await, Err(Error::Request)));
    }
    let bad = t
        .client()
        .with_credential(Credential::Bearer("bad\r\n".into()));
    assert!(matches!(bad.list_nodes().await, Err(Error::Request)));
    assert!(t.requests.lock().unwrap().is_empty());
}

#[run]
async fn bot_reuse_and_both_delete_results_remain_visible() {
    let t = StandIn::default();
    let api = t.client();
    for code in [200, 201] {
        t.answer(
            code,
            json!({
                "id":"id","label":"label","platform":"future","platform_bot_username":"example",
                "credential_source":"new","connection_id":null,"managed_setup":null,
                "webhook_secret_label":null,"webhook_url":"private","webhook_secret":"private",
                "webhook_ingestion":true,"status":"new_status","setup_instructions":[],"new":true
            }),
        );
        let bot = api
            .create_channel_bot(&input(json!({"platform":"future","bot_token":"private"})))
            .await
            .unwrap();
        assert_eq!(bot.status.as_u16(), code);
        assert_eq!(bot.body.status, "new_status");
        assert_eq!(bot.body.webhook_secret.unwrap().expose(), "private");
        assert!(!t.sent().headers().contains_key("idempotency-key"));
    }
    t.answer(200, json!({"webhook_cleanup":null}));
    assert!(api.delete_channel_bot("id").await.unwrap().body.is_some());
    t.push(Ok(Response::builder().status(204).body(vec![]).unwrap()));
    assert!(api.delete_channel_bot("id").await.unwrap().body.is_none());
}

#[run]
async fn relay_claim_stays_in_json_and_edits_have_their_own_receipt() {
    let t = StandIn::default();
    let api = t
        .client()
        .with_credential(Credential::ApiKey("test".into()));
    let send = input(
        json!({"conversation_id":"c","message":{"text":"private"},"idempotency_key":"stable"}),
    );
    t.answer(200, json!({"message_id":"m"}));
    assert_eq!(
        api.channel_relay_send(&send).await.unwrap().body.message_id,
        "m"
    );
    let sent = t.sent();
    assert!(!sent.headers().contains_key("idempotency-key"));
    assert_eq!(
        serde_json::from_slice::<Value>(sent.body()).unwrap()["idempotency_key"],
        "stable"
    );
    assert!(!format!("{send:?}").contains("private"));
    t.answer(200, json!({"upstream_message_id":"p","edited_at":"today"}));
    let edit = input(json!({"message_id":"p","reply":{"text":"updated"}}));
    assert_eq!(
        api.channel_relay_update_reply(&edit)
            .await
            .unwrap()
            .body
            .upstream_message_id,
        "p"
    );
}

#[run]
async fn unexpected_response_does_not_trigger_a_repeat() {
    let t = StandIn::default();
    let api = t.client();
    t.answer(200, json!({"stage":"starting"}));
    let err = api
        .channel_managed_complete("future", &input(json!({"label":"test"})))
        .await
        .unwrap_err();
    assert!(err.outcome_unknown());
    assert_eq!(t.sent().headers()["accept"], "application/json");
    t.answer(200, json!({"nodes":null}));
    assert!(api.list_nodes().await.unwrap_err().outcome_unknown());
    t.answer(302, json!({}));
    assert_eq!(
        api.list_nodes().await.unwrap_err().status(),
        Some(StatusCode::FOUND)
    );
}

#[run]
async fn open_variants_and_required_nullable_fields() {
    let value = json!({"mode":"future","added":"data"});
    let variant: Ingestion = input(value.clone());
    assert!(matches!(variant, Ingestion::Unknown(_)));
    assert_eq!(serde_json::to_value(variant).unwrap(), value);
    assert!(serde_json::from_value::<DeleteChannelBotResponse>(json!({})).is_err());
    let receipt: DeleteChannelBotResponse = input(json!({"webhook_cleanup":null}));
    assert!(receipt.webhook_cleanup.is_none());
    let patch: UpdateTriggerRequest = input(json!({"label":null}));
    assert_eq!(patch.label, Some(None));
    assert!(patch.status.is_none());
    assert_eq!(serde_json::to_value(patch).unwrap(), json!({"label":null}));
}

#[run]
async fn proxy_models_and_send_futures() {
    fn shared<T: Send + Sync>() {}
    fn send<T: Send>(value: T) -> T {
        value
    }
    shared::<Client>();
    let t = StandIn::default();
    let api = t
        .client()
        .with_credential(Credential::ApiKey("test-agent".into()));
    t.answer(200, json!({"data":[{"id":"model-x","future":true}]}));
    let reply = send(api.models("demo")).await.unwrap();
    assert_eq!(reply.body.data[0].id, "model-x");
    let request = t.sent();
    assert_eq!(request.uri().path(), "/gateway/api/v1/proxy/s/demo/models");
    assert_eq!(request.headers()["x-api-key"], "test-agent");
    drop(send(api.list_nodes()));
    assert!(t.requests.lock().unwrap().is_empty());
}

#[run]
async fn deadline_drops_the_transport_future() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Slow(Arc<AtomicBool>);
    struct Guard(Arc<AtomicBool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    impl Transport for Slow {
        fn send(&self, _: Request<Vec<u8>>, _: usize) -> ResponseFuture<'_> {
            let guard = Guard(self.0.clone());
            Box::pin(async move {
                let _guard = guard;
                std::future::pending().await
            })
        }
    }
    let dropped = Arc::new(AtomicBool::new(false));
    let api = Client::new(
        "https://example.test",
        Slow(dropped.clone()),
        Credential::Anonymous,
    )
    .unwrap()
    .with_limits(Duration::from_millis(5), 1024);
    let err = api.list_nodes().await.unwrap_err();
    assert!(matches!(err, Error::Unavailable(NoAnswer::TooSlow)));
    assert!(dropped.load(Ordering::Acquire));
}

#[run]
async fn typed_agent_key_creation_and_provisioning() {
    let t = StandIn::default();
    let api = t.client();
    let key = IdempotencyKey::new("create-worker").unwrap();
    t.answer(200,json!({
        "id":"a","name":"worker","description":null,"key_prefix":"prefix","full_key":"private",
        "scopes":"proxy","created_at":"today","expires_at":null,"rotation_predecessor_id":null,
        "updated_at":"today","state_version":1,"allowed_service_ids":[],"allowed_node_ids":[],
        "allow_all_services":false,"allow_auto_connected_services":false,"allow_all_nodes":false,
        "purpose":"future","scheduled_write_enabled":false
    }));
    let body = CreateApiKeyRequest {
        name: "worker".into(),
        scopes: Some(Some("proxy".into())),
        callback_url: Some(Some("https://example.test/private".into())),
        ..Default::default()
    };
    let created = api.create_api_key(&body, &key).await.unwrap();
    assert_eq!(created.body.full_key.expose(), "private");
    assert!(!format!("{body:?} {:?}", created.body).contains("private"));
    let sent = t.sent();
    assert_eq!(sent.headers()["idempotency-key"], "create-worker");
    assert_eq!(
        serde_json::from_slice::<Value>(sent.body()).unwrap(),
        json!({
            "name":"worker","scopes":"proxy","callback_url":"https://example.test/private"
        })
    );
    t.answer(200, json!({"keys":[],"future":{}}));
    assert!(
        api.list_api_keys(&Default::default())
            .await
            .unwrap()
            .body
            .keys
            .is_empty()
    );
    assert!(t.sent().uri().query().is_none());
    t.answer(200, json!({"keys":[]}));
    api.provision_and_list_keys(&Default::default())
        .await
        .unwrap();
    assert_eq!(t.sent().uri().path(), "/gateway/api/v1/keys");
}

#[run]
async fn connection_and_trigger_creation_always_carry_a_key() {
    let t = StandIn::default();
    let api = t.client();
    let key = IdempotencyKey::new("same-key").unwrap();
    let service = input(json!({"label":"demo","node_id":"node","service_slug":"demo"}));
    let trigger = input(json!({"label":"notify","delivery":{"type":"notification"}}));
    t.push(Err(NoAnswer::Lost));
    t.push(Err(NoAnswer::TooSlow));
    assert!(
        api.create_key(&service, &key)
            .await
            .unwrap_err()
            .outcome_unknown()
    );
    assert!(
        api.create_trigger(&trigger, &key)
            .await
            .unwrap_err()
            .outcome_unknown()
    );
    for path in ["keys", "triggers"] {
        let request = t.sent();
        assert_eq!(request.uri().path(), format!("/gateway/api/v1/{path}"));
        assert_eq!(request.headers()["idempotency-key"], "same-key");
    }
    let update: UpdateApiKeyRequest = input(json!({"callback_url":null}));
    assert!(matches!(update.callback_url, Some(None)));
    assert_eq!(
        serde_json::to_value(update).unwrap(),
        json!({"callback_url":null})
    );
}

#[run]
async fn hosted_links_only_key_custom_requests() {
    let t = StandIn::default();
    let api = t.client();
    for _ in 0..2 {
        t.answer(
            200,
            json!({"id":"l","connect_url":"https://example.test/private","expires_at":"today"}),
        );
    }
    let link = api
        .create_catalog_link(&input(json!({"service_slug":"demo"})))
        .await
        .unwrap();
    assert!(link.body.connect_url.expose().ends_with("private"));
    assert!(!format!("{:?}", link.body).contains("private"));
    assert!(!t.sent().headers().contains_key("idempotency-key"));
    let custom = input(
        json!({"custom":{"name":"demo","endpoint_url":"https://example.test/","auth_method":"bearer"}}),
    );
    api.create_custom_link(&custom, &IdempotencyKey::new("custom-1").unwrap())
        .await
        .unwrap();
    assert_eq!(t.sent().headers()["idempotency-key"], "custom-1");
}

#[run]
async fn provider_query_is_encoded_once_and_preserves_scope_override() {
    let t = StandIn::default();
    let api = t.client();
    t.answer(
        200,
        json!({"authorization_url":"https://example.test/private"}),
    );
    let query = input(json!({"key_id":"a+b","scope_override":"s1 s2&extra"}));
    let answer = api
        .initiate_oauth_connect("provider", &query)
        .await
        .unwrap();
    assert!(answer.body.authorization_url.expose().ends_with("private"));
    let sent = t.sent();
    let query = sent.uri().query().unwrap();
    assert!(query.contains("key_id=a%2Bb"));
    assert!(query.contains("scope_override=s1+s2%26extra"));
    assert!(!query.contains("private"));
}

#[run]
async fn service_account_metadata_and_new_credential_sources() {
    let t = StandIn::default();
    let api = t.client();
    let metadata = json!({
        "catalog_service_id":null, "catalog_service_name":null, "catalog_service_slug":null,
        "id":"id", "is_active":true, "name":"demo", "label":"demo", "service_type":"future",
        "recommended_skill_refs":null, "recommended_skills":null, "skills_revision":null,
        "skills_manifest_digest":"digest", "slug":"demo", "future_field":"new"
    });
    t.answer(200, metadata.clone());
    t.answer(200, json!({"keys":[metadata]}));
    let KeyReadResponse::KeyMetadataResponse(item) = api.get_key("id").await.unwrap().body else {
        panic!("expected metadata");
    };
    assert_eq!(item.service_type, "future");
    let list = api
        .provision_and_list_keys(&Default::default())
        .await
        .unwrap();
    let KeyListReadResponse::KeyMetadataListResponse(inventory) = list.body else {
        panic!("expected metadata list");
    };
    assert_eq!(inventory.keys[0].id, "id");
    t.answer(200, json!({"services":[{
        "admin_only":false, "auth_key_name":"key", "auth_method":"new", "created_at":"today",
        "credential_source":{"type":"future","name":"private"}, "delegation_token_scope":"",
        "endpoint_id":"e", "forward_access_token":false, "id":"s",
        "identity_include_email":false, "identity_include_name":false, "identity_include_user_id":false,
        "identity_propagation_mode":"off", "inject_delegation_token":false, "is_active":true,
        "node_priority":1, "resource_uri":"uri", "slug":"service", "ssh_auth_mode":"future",
        "ssh_node_keys_stale":false, "state_version":1, "updated_at":"today", "ws_frame_injections":[]
    }]}));
    let services = api.list_user_services().await.unwrap().body.services;
    let source = &services[0].credential_source;
    assert!(matches!(source, CredentialSourceResponse::Unknown(_)));
    assert!(!format!("{source:?}").contains("private"));
}

#[run]
async fn platform_discovery_keeps_new_capabilities() {
    let t = StandIn::default();
    t.answer(
        200,
        json!({"platforms":[{
            "activities":[], "enabled":true, "display_name":"New", "platform":"new",
            "capabilities":{"edit":true,"initiated_send":true,"reply_to":true,
                "media":{"inbound":["future"],"outbound":[]}, "thread":true,"thread_follow":false,
                "thread_history":true,"thread_reply":false,"new_capability":true},
            "ingestion":{"mode":"poll","min_interval_secs":12}, "managed_onboarding":null,
            "managed_only":false,"managed_only_message":"", "platform_credentials":null,
            "registration":{"automatic_webhook":false,"create_response_status":"new",
                "documentation_url":null,"extra_fields":[],"fields":[],"required_suffix":"",
                "setup_instructions":["start"],"token_fields":[],"webhook_ingestion":false,
                "webhook_secret_label":null},
            "webhook_path":null
        }]}),
    );
    let reply = t.client().channel_list_platforms().await.unwrap();
    let new = &reply.body.platforms[0];
    assert_eq!(new.capabilities.extra["new_capability"], true);
    assert_eq!(new.capabilities.media.inbound[0], "future");
    assert_eq!(new.registration.setup_instructions[0], "start");
    assert!(matches!(
        new.ingestion,
        Ingestion::Poll {
            min_interval_secs: 12
        }
    ));
}

#[run]
async fn flattened_rules_and_schedules_serialize_exactly_once() {
    let schedule: ScheduleDto = input(json!({"kind":"at","at":"later","end":null}));
    assert!(matches!(schedule.timing, ScheduleTimingDto::At { .. }));
    assert_eq!(
        serde_json::to_string(&schedule).unwrap(),
        r#"{"kind":"at","at":"later","end":null}"#
    );
    let constraint: DurableParameterConstraint =
        input(json!({"type":"exact","value":null,"required":true}));
    assert!(matches!(
        constraint.rule,
        DurableValueConstraint::Exact { .. }
    ));
    assert_eq!(
        serde_json::to_string(&constraint).unwrap(),
        r#"{"type":"exact","value":null,"required":true}"#
    );
    let reply: AsyncReplyBody = input(json!({"metadata":{"nested":"private"}}));
    assert_eq!(
        reply.metadata.as_ref().unwrap().expose()["nested"],
        "private"
    );
    assert!(!format!("{:?}", reply.metadata).contains("private"));
}

#[run]
async fn account_reads_distinguish_a_profile_from_an_agent_key() {
    let t = StandIn::default();
    let api = t.client();
    t.answer(200, json!({
        "id":"person", "user_type":"person", "email":"person@example.test",
        "email_verified":true, "is_active":true, "mfa_enabled":true, "has_password":false,
        "is_admin":false, "is_operator":false, "role":"user", "created_at":"then", "updated_at":"now",
        "capabilities":{
            "billing_available":false, "create_feature_flags":false, "enabled_features":[],
            "manage_all_feature_flags":false, "manage_catalog":false, "manage_credit_grants":false,
            "manage_tools":false, "read_admin_usage":false, "read_feature_flags":false
        },
        "profile_config":{"analytics":{"prompt_seen":false}, "onboarding":{},
                          "security":{"skip_mfa_for_approved_sign_ins":false}}
    }));
    let CurrentIdentityResponse::UserProfileResponse(person) =
        api.get_me(&Default::default()).await.unwrap().body
    else {
        panic!()
    };
    assert!(person.is_active && person.user_type == "person");
    assert_eq!(
        t.sent().uri().path_and_query().unwrap(),
        "/gateway/api/v1/users/me"
    );

    t.answer(
        200,
        json!({"id":"person", "is_active":true, "mfa_enabled":true,
        "display_name_length":null, "avatar_url_length":null, "updated_at":"now"}),
    );
    let account = api.get_account_authorization().await.unwrap().body;
    assert_eq!(account.id, person.id);
    assert!(account.is_active);
    assert_eq!(
        t.sent().uri().path(),
        "/gateway/api/v1/users/me/authorization"
    );

    t.answer(200, json!({"id":"person", "credential_type":"agent_key", "agent_key_id":"key",
        "scopes":["proxy"], "allow_all_services":false, "allowed_service_ids":[], "status":"active"}));
    let agent = api.with_credential(Credential::ApiKey("test-key".into()));
    let query = GetMeQuery {
        view: Some("identity".into()),
    };
    let CurrentIdentityResponse::AgentKeyIdentityResponse(key) =
        agent.get_me(&query).await.unwrap().body
    else {
        panic!()
    };
    assert_eq!(key.agent_key_id, "key");
    let request = t.sent();
    assert_eq!(request.headers()["x-api-key"], "test-key");
    assert_eq!(request.uri().query(), Some("view=identity"));
}

#[run]
async fn organization_and_service_account_reads_keep_role_revocation_and_owner() {
    let t = StandIn::default();
    let api = t.client();
    t.answer(
        200,
        json!({"orgs":[{"id":"org", "slug":"group", "display_name":null,
        "avatar_url":null, "contact_email":null, "your_role":"admin", "created_at":"then"}]}),
    );
    let orgs = api.list_orgs().await.unwrap().body.orgs;
    assert_eq!(orgs[0].your_role, "admin");
    t.answer(
        200,
        json!({"id":"org", "your_role":"admin", "member_count":2, "is_primary":false,
        "active_invite_count":0, "remote_credential_integrity_verification_opt_out":false,
        "created_at":"then", "updated_at":"now"}),
    );
    let org = api.get_org_authorization(&orgs[0].id).await.unwrap().body;
    assert_eq!(org.your_role, orgs[0].your_role);
    let mut membership = json!({"membership_id":"m", "user_id":"u/v", "role":"member",
        "scope_source":"role", "allowed_service_ids":null, "effective_allowed_service_ids":[],
        "created_at":"then", "revoked_at":"now"});
    t.answer(200, membership.clone());
    let member = api
        .get_member_authorization(&org.id, "u/v")
        .await
        .unwrap()
        .body;
    assert_eq!(member.role, "member");
    assert_eq!(member.revoked_at.as_deref(), Some("now"));

    t.answer(200, json!({"id":"sa", "owner_id":"org", "purpose":"general", "is_active":true,
        "catalog_scope_authorized":false, "platform_protected":false, "credential_generation":1,
        "curation_grant":null, "name":"worker", "description":null, "client_id":"client",
        "secret_prefix":"private", "allowed_scopes":"proxy", "role_ids":[], "rate_limit_override":null,
        "created_by":"person", "created_at":"then", "updated_at":"now", "last_authenticated_at":null}));
    let service = api.get_service_account("sa").await.unwrap().body;
    assert_eq!(service.owner_id, org.id);
    assert!(service.is_active);
    assert!(!format!("{service:?} {:?}", service.secret_prefix).contains("private"));
    for path in [
        "orgs",
        "orgs/org/authorization",
        "orgs/org/members/u%2Fv/authorization",
        "admin/service-accounts/sa",
    ] {
        let sent = t.sent();
        assert_eq!(sent.method(), "GET");
        assert_eq!(sent.uri().path(), format!("/gateway/api/v1/{path}"));
        assert_eq!(sent.headers()["authorization"], "Bearer test-bearer");
    }

    membership.as_object_mut().unwrap().remove("revoked_at");
    t.answer(200, membership);
    assert!(matches!(
        api.get_member_authorization("org", "u").await,
        Err(Error::Unavailable(NoAnswer::Status(StatusCode::OK)))
    ));
}

#[run]
async fn membership_refusals_are_distinct_from_outages() {
    let t = StandIn::default();
    let api = t.client();
    for status in [403, 404, 503] {
        t.answer(status, json!({}));
        let error = api
            .get_member_authorization("org", "person")
            .await
            .unwrap_err();
        assert_eq!(error.status().unwrap().as_u16(), status);
        assert_eq!(error.outcome_unknown(), status == 503);
        assert!(matches!(error, Error::Http(_)));
    }
    t.push(Err(NoAnswer::Lost));
    assert!(matches!(
        api.get_member_authorization("org", "person").await,
        Err(Error::Unavailable(NoAnswer::Lost))
    ));
}
