use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, HeaderValue, Request, StatusCode, header},
    middleware,
};
use mongodb::{
    Database,
    bson::{DateTime, Document, doc},
    event::{EventHandler, command::CommandEvent},
};
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

use crate::{
    models::{
        assistant_conversation, downstream_service, feature_flag_override, platform_model, user,
        user_endpoint, user_service,
    },
    mw::rate_limit,
    services::{assistant_team_service, platform_model_service, role_service, token_service},
    test_utils,
};

const ROUTES: [&str; 4] = [
    "/api/v1/users/me",
    "/api/v1/user-services",
    "/api/v1/assistant/nyxagent/settings",
    "/api/v1/assistant/nyxagent/conversations",
];

struct Fixture {
    router: Router,
    db: Database,
    auth: [HeaderMap; 2],
    person: String,
}

impl Fixture {
    async fn new(db: Database) -> Self {
        Box::pin(crate::db::ensure_indexes(&db)).await.unwrap();
        role_service::seed_system_roles(&db).await.unwrap();
        let state = test_utils::test_app_state(db.clone());
        let person = Uuid::new_v4().to_string();
        let mut actor = test_utils::test_user(&person, user::UserType::Person);
        actor.role_ids = role_service::get_default_role_ids(&db).await.unwrap();
        db.collection(user::COLLECTION_NAME)
            .insert_one(actor)
            .await
            .unwrap();

        let catalog = test_utils::test_auto_connected_catalog_service();
        let ep = test_utils::test_user_endpoint(
            "endpoint",
            &person,
            "Example",
            &catalog.base_url,
            None,
            Some(&catalog.id),
        );
        let service = test_utils::test_user_service(
            "service",
            &person,
            "example",
            &ep.id,
            Some(&catalog.id),
            None,
        );
        db.collection(downstream_service::COLLECTION_NAME)
            .insert_one(catalog)
            .await
            .unwrap();
        db.collection(user_endpoint::COLLECTION_NAME)
            .insert_one(ep)
            .await
            .unwrap();
        db.collection(user_service::COLLECTION_NAME)
            .insert_one(service)
            .await
            .unwrap();

        let now = DateTime::now();
        db.collection(feature_flag_override::COLLECTION_NAME).insert_one(doc!{
            "_id":"model-flag", "flag_key": platform_model_service::FLAG, "target_kind":"global",
            "enabled":true, "updated_by":&person, "created_at":now, "updated_at":now,
        }).await.unwrap();
        db.collection(platform_model::COLLECTION_NAME).insert_one(doc! {
            "_id":"model", "public_id":"nyxid/visible", "display_name":"Visible", "description":"",
            "family":"openai", "lifecycle":"active", "enabled":true, "revision":1i64,
            "authorization_revision":1i64, "entitlements":{"all_people":true, "rules":[]},
            "created_at":now, "updated_at":now,
        }).await.unwrap();
        assistant_team_service::ensure_nyxbot(&db, &person)
            .await
            .unwrap();
        for (n, model) in [
            "nyxid/visible",
            "nyxid/visible",
            "nyxid/missing",
            "nyxagent/default",
        ]
        .iter()
        .enumerate()
        {
            db.collection(assistant_conversation::COLLECTION_NAME).insert_one(doc!{
                "_id":Uuid::new_v4().to_string(), "user_id":&person, "model":*model, "title":format!("Thread {n}"),
                "credential_api_key_id":Uuid::new_v4().to_string(), "message_count":0i64,
                "created_at":now, "updated_at":now,
            }).await.unwrap();
        }

        let tokens = token_service::create_session_and_issue_tokens(
            &db,
            &state.config,
            &state.jwt_keys,
            &person,
            None,
            None,
        )
        .await
        .unwrap();
        let session = token_service::create_session(&db, &person, None, None)
            .await
            .unwrap();
        let mut bearer = HeaderMap::new();
        bearer.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", tokens.access_token)).unwrap(),
        );
        let mut cookie = HeaderMap::new();
        cookie.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("nyx_session={}", session.session_token)).unwrap(),
        );
        let (_, api) = super::build_router_with_state(state.clone());
        let router = api
            .with_state(state.clone())
            .layer(middleware::from_fn_with_state(
                state.clone(),
                crate::mw::csrf::browser_csrf_middleware,
            ))
            .layer(middleware::from_fn(rate_limit::rate_limit_middleware))
            .layer(Extension(rate_limit::create_rate_limiter(
                db.clone(),
                100,
                200,
            )))
            .layer(Extension(rate_limit::create_per_ip_rate_limiter(
                db.clone(),
                "global_ip",
                200,
                1,
            )))
            .layer(Extension(Arc::new(state.config.trusted_proxy_ips.clone())))
            .layer(Extension(rate_limit::RateLimitExemptIps(Arc::default())));
        Self {
            router,
            db,
            auth: [bearer, cookie],
            person,
        }
    }

    fn check(&self, route: usize, body: &Value) {
        match route {
            0 => assert_eq!(body["id"], self.person),
            1 => assert_eq!(body["services"][0]["label"], "Example"),
            2 => assert!(body["max_live_subagents"].is_number()),
            _ => {
                let rows = body["conversations"].as_array().unwrap();
                assert_eq!(rows.len(), 4);
                assert_eq!(
                    rows.iter()
                        .filter(|r| r["model"] == "nyxid/visible")
                        .count(),
                    2
                );
                assert_eq!(
                    rows.iter()
                        .filter(|r| r["model_unavailable"] == true)
                        .count(),
                    1
                );
            }
        }
    }

    async fn get(&self, route: usize, auth: usize) {
        let mut req = Request::get(ROUTES[route]).body(Body::empty()).unwrap();
        *req.headers_mut() = self.auth[auth].clone();
        req.extensions_mut().insert(ConnectInfo(
            "127.0.0.1:41000".parse::<SocketAddr>().unwrap(),
        ));
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let body: Value =
            serde_json::from_slice(&to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        self.check(route, &body);
    }
}

#[tokio::test]
async fn authenticated_get_command_budgets() {
    let commands = Arc::new(Mutex::new(None::<Vec<(String, Document)>>));
    let capture = commands.clone();
    let db = test_utils::connect_test_database_with_command_handler(
        "auth_get_counts",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(e) = event
                && let Some(records) = capture.lock().unwrap().as_mut()
            {
                records.push((e.command_name, e.command));
            }
        }),
    )
    .await
    .unwrap();
    let f = Fixture::new(db).await;
    for auth in 0..2 {
        for (route, path) in ROUTES.iter().enumerate() {
            f.get(route, auth).await;
            *commands.lock().unwrap() = Some(Vec::new());
            f.get(route, auth).await;
            let records = commands.lock().unwrap().take().unwrap();
            let mut counts = BTreeMap::<String, usize>::new();
            for (op, mut command) in records {
                let coll = command.get_str(&op).unwrap_or("-").to_owned();
                *counts.entry(format!("{op}/{coll}")).or_default() += 1;
                if std::env::var_os("NYXID_TEST_EXPLAIN_GET").is_some() {
                    for key in [
                        "lsid",
                        "txnNumber",
                        "$db",
                        "$clusterTime",
                        "$readPreference",
                        "readConcern",
                        "writeConcern",
                    ] {
                        command.remove(key);
                    }
                    let result =
                        f.db.run_command(doc! {"explain":command,"verbosity":"queryPlanner"})
                            .await
                            .unwrap();
                    let plan = result
                        .get_document("queryPlanner")
                        .map(|p| &p["winningPlan"])
                        .unwrap_or_else(|_| &result["stages"]);
                    let mut stages = Vec::new();
                    collect_stages(plan, &mut stages);
                    eprintln!("plan {auth} {route} {coll} {}", stages.join("/"));
                }
            }
            eprintln!("commands {auth} {path} {counts:?}");
            // Both credential types must perform their live authority reads and
            // both cluster admissions, even on a warm, repeated request.
            let common = [
                ("find/users", if route == 3 { 2 } else { 1 }),
                ("find/sessions", 1),
                ("findAndModify/coordination_rate_windows", 1),
                ("findAndModify/coordination_token_buckets", 1),
            ];
            let extra: &[(&str, usize)] = match route {
                0 => &[
                    ("find/roles", 2),
                    ("find/org_memberships", 1),
                    ("find/feature_flag_overrides", 1),
                    ("find/feature_flag_definitions", 1),
                ],
                1 => &[
                    ("find/org_memberships", 1),
                    ("find/user_services", 1),
                    ("find/user_endpoints", 1),
                    ("find/downstream_services", 1),
                ],
                2 => &[
                    ("find/org_memberships", 1),
                    ("find/feature_flag_overrides", 1),
                    ("find/feature_flag_definitions", 1),
                    ("find/assistant_settings", 1),
                ],
                _ => &[
                    ("find/org_memberships", 1),
                    ("find/feature_flag_overrides", 1),
                    ("find/feature_flag_definitions", 1),
                    ("find/assistant_agents", 2),
                    ("find/assistant_conversations", 1),
                    ("aggregate/assistant_acknowledgements", 1),
                    ("find/platform_models", 1),
                ],
            };
            let expected = common
                .iter()
                .chain(extra)
                .map(|&(key, n)| (key.to_owned(), n))
                .collect();
            assert_eq!(counts, expected, "auth={auth} {path}");
        }
    }
    f.db.drop().await.unwrap();
}

fn collect_stages(value: &bson::Bson, stages: &mut Vec<String>) {
    match value {
        bson::Bson::Document(doc) => {
            if let Ok(stage) = doc.get_str("stage") {
                stages.push(stage.into());
            }
            for (key, v) in doc {
                if !matches!(key.as_str(), "rejectedPlans" | "slotBasedPlan") {
                    collect_stages(v, stages);
                }
            }
        }
        bson::Bson::Array(values) => {
            for v in values {
                collect_stages(v, stages);
            }
        }
        _ => {}
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "four minutes of open-loop HTTP load on an isolated replica set"]
async fn authenticated_get_sustained_load() {
    use mongodb::event::cmap::CmapEvent;
    use tokio::{
        task::JoinSet,
        time::{Instant, sleep_until},
    };
    let db = test_utils::connect_test_database("auth_get_load")
        .await
        .unwrap();
    let mut options =
        mongodb::options::ClientOptions::parse(test_utils::selected_test_database_uri())
            .await
            .unwrap();
    options.max_pool_size = Some(test_utils::test_app_config().database_max_connections);
    let waits = Arc::new(Mutex::new(Vec::new()));
    let samples = waits.clone();
    options.cmap_event_handler = Some(EventHandler::callback(move |event| {
        if let CmapEvent::ConnectionCheckedOut(e) = event {
            samples.lock().unwrap().push(e.duration);
        }
    }));
    let client = mongodb::Client::with_options(options).unwrap();
    let f = Arc::new(Fixture::new(client.database(db.name())).await);
    let pair = if std::env::var_os("NYXID_TEST_ASSISTANT_GET_LOAD").is_some() {
        [2, 3]
    } else {
        [0, 1]
    };
    for route in pair {
        for auth in 0..2 {
            f.get(route, auth).await;
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(
        axum::serve(
            listener,
            f.router
                .clone()
                .into_make_service_with_connect_info::<SocketAddr>(),
        )
        .into_future(),
    );
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap();
    for rate in [10usize, 50] {
        let mut jobs = JoinSet::new();
        let mut windows = BTreeMap::<(usize, usize), Vec<Duration>>::new();
        waits.lock().unwrap().clear();
        let before = contention(&db).await;
        let start = Instant::now();
        for i in 0..120 * rate {
            let scheduled = start + Duration::from_millis((i * 1000 / rate) as u64);
            sleep_until(scheduled).await;
            let route = pair[i % 2];
            let headers = f.auth[(i / 2) % 2].clone();
            let f = f.clone();
            let http = http.clone();
            jobs.spawn(async move {
                let response = http
                    .get(format!("http://{addr}{}", ROUTES[route]))
                    .headers(headers)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let bytes = response.bytes().await.unwrap();
                let elapsed = scheduled.elapsed();
                f.check(route, &serde_json::from_slice(&bytes).unwrap());
                (i / (rate * 30), route, elapsed)
            });
            while let Some(job) = jobs.try_join_next() {
                let (window, route, latency) = job.unwrap();
                windows.entry((window, route)).or_default().push(latency);
            }
        }
        while let Some(job) = jobs.join_next().await {
            let (window, route, latency) = job.unwrap();
            windows.entry((window, route)).or_default().push(latency);
        }
        for ((window, route), mut times) in windows {
            times.sort();
            assert_eq!(times.len(), 15 * rate);
            eprintln!(
                "latency {rate} {window} {route} n={} p50_us={} p95_us={}",
                times.len(),
                percentile(&times, 50),
                percentile(&times, 95)
            );
        }
        sleep_until(start + Duration::from_secs(120)).await;
        let after = contention(&db).await;
        let mut samples = waits.lock().unwrap();
        samples.sort();
        eprintln!(
            "server {rate} checkout_n={} p95_us={} max_us={} conflicts={} retries={} committed={}",
            samples.len(),
            percentile(&samples, 95),
            samples.last().unwrap().as_micros(),
            after.0 - before.0,
            after.1 - before.1,
            after.2 - before.2
        );
    }
    server.abort();
    db.drop().await.unwrap();
}

fn percentile(values: &[Duration], percent: usize) -> u128 {
    values[(values.len() * percent).div_ceil(100) - 1].as_micros()
}

async fn contention(db: &Database) -> (i64, i64, i64) {
    let status = db
        .client()
        .database("admin")
        .run_command(doc! {"serverStatus":1})
        .await
        .unwrap();
    let metrics = status.get_document("metrics").unwrap();
    let tx = status.get_document("transactions").unwrap();
    (
        metrics
            .get_document("operation")
            .unwrap()
            .get_i64("writeConflicts")
            .unwrap(),
        tx.get_i64("retriedCommandsCount").unwrap(),
        tx.get_i64("totalCommitted").unwrap(),
    )
}
