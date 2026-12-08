//! Live production routers, Mongo-backed sessions and an isolated Vite/Chromium client.
use crate::{
    AppState,
    models::session::{Session, SessionPurpose},
};
use chrono::Utc;
use serde_json::{Value, json};
use std::{net::SocketAddr, path::PathBuf, process::Stdio};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub(crate) struct LiveBrowser {
    pub public: String,
    pub private: String,
    cookie: String,
    tasks: Vec<JoinHandle<()>>,
    pub delay_history: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub history_captured: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl Drop for LiveBrowser {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}
impl LiveBrowser {
    pub async fn serve(state: &AppState, owner: &str) -> Self {
        crate::services::role_service::seed_system_roles(&state.db)
            .await
            .unwrap();
        let cookie = Uuid::new_v4().to_string();
        let now = Utc::now();
        state
            .db
            .collection::<Session>("sessions")
            .insert_one(Session {
                id: Uuid::new_v4().to_string(),
                user_id: owner.into(),
                purpose: Some(SessionPurpose::Authenticated),
                mfa_method: None,
                mfa_assured: Some(true),
                mfa_exemption: None,
                federation: None,
                token_hash: crate::crypto::token::hash_token(&cookie),
                ip_address: None,
                user_agent: None,
                expires_at: now + chrono::Duration::hours(1),
                revoked: false,
                created_at: now,
                last_active_at: now,
            })
            .await
            .unwrap();
        let (public, private) = crate::routes::build_router_with_state(state.clone());
        let delay_history = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let history_captured = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut tasks = Vec::new();
        let mut urls = Vec::new();
        for (index, router) in [public, private].into_iter().enumerate() {
            let port = if index == 1 {
                std::env::var("WS14_PRIVATE_PORT").unwrap_or_else(|_| "0".into())
            } else {
                "0".into()
            };
            let socket = tokio::net::TcpListener::bind(format!("127.0.0.1:{port}"))
                .await
                .unwrap();
            urls.push(format!("http://{}", socket.local_addr().unwrap()));
            let delay = delay_history.clone();
            let captured = history_captured.clone();
            let router = router
                .with_state(state.clone())
                .layer(axum::middleware::from_fn(
                    move |request: axum::extract::Request, next: axum::middleware::Next| {
                        let delay = delay.clone();
                        let captured = captured.clone();
                        async move {
                            let history = request.method() == http::Method::GET
                                && request.uri().path().contains("/conversations/nyxa-")
                                && !request.uri().path().ends_with("/live");
                            let response = next.run(request).await;
                            if history && delay.swap(false, std::sync::atomic::Ordering::SeqCst) {
                                captured.store(true, std::sync::atomic::Ordering::SeqCst);
                                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                            }
                            response
                        }
                    },
                ));
            tasks.push(tokio::spawn(async move {
                axum::serve(
                    socket,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .await
                .unwrap();
            }));
        }
        Self {
            public: urls[0].clone(),
            private: urls[1].clone(),
            cookie,
            tasks,
            delay_history,
            history_captured,
        }
    }
    pub async fn human_post(&self, path: &str, body: &Value) -> Value {
        let response = reqwest::Client::new()
            .post(format!("{}{path}", self.private))
            .header("cookie", format!("nyx_session={}", self.cookie))
            .header("origin", "http://localhost:3000")
            .json(body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let value: Value = response.json().await.unwrap();
        assert!(
            status.is_success(),
            "live human route {path}: {status}, {value}"
        );
        value
    }
    pub async fn run(&self, case: &str, mut info: Value) {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        let evidence = std::env::var_os("WS14_EVIDENCE_DIR")
            .map(PathBuf::from)
            .expect("WS14_EVIDENCE_DIR names this issue's isolated evidence directory");
        std::fs::create_dir_all(&evidence).unwrap();
        let port = std::env::var("WS14_VITE_PORT")
            .ok()
            .map(|value| value.parse::<u16>().unwrap())
            .unwrap_or_else(|| {
                std::net::TcpListener::bind("127.0.0.1:0")
                    .unwrap()
                    .local_addr()
                    .unwrap()
                    .port()
            });
        assert!(![3000, 4611].contains(&port));
        let base = format!("http://127.0.0.1:{port}");
        let log = std::fs::File::create(evidence.join(format!("{case}-vite.log"))).unwrap();
        let mut vite = tokio::process::Command::new(root.join("frontend/node_modules/.bin/vite"))
            .current_dir(root.join("frontend"))
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--strictPort",
            ])
            .env("BACKEND_URL", &self.private)
            .env("FRONTEND_URL", "http://localhost:3000")
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let client = reqwest::Client::new();
        tokio::time::timeout(std::time::Duration::from_secs(90), async {
            loop {
                if client
                    .get(&base)
                    .send()
                    .await
                    .is_ok_and(|r| r.status().is_success())
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        })
        .await
        .expect("isolated Vite becomes ready");
        info["base"] = json!(base);
        info["private"] = json!(self.private);
        info["public"] = json!(self.public);
        info["case"] = json!(case);
        info["evidence"] = json!(evidence);
        info["server_executable"] = json!(std::env::current_exe().unwrap());
        info["transport"] = json!(
            "nyxid-server test executable serving production routers over TCP; live MongoDB and loopback vendor fixtures; main startup and background workers excluded"
        );
        std::fs::write(
            evidence.join(format!("{case}-stack.json")),
            serde_json::to_vec_pretty(&info).unwrap(),
        )
        .unwrap();
        let result = tokio::process::Command::new("node")
            .arg("e2e/ws14-live.browser.ts")
            .current_dir(root.join("frontend"))
            .env("WS14_LIVE_INFO", info.to_string())
            .env("WS14_LIVE_SESSION", &self.cookie)
            .output()
            .await
            .unwrap();
        std::fs::write(
            evidence.join(format!("{case}-browser.log")),
            [result.stdout.as_slice(), result.stderr.as_slice()].concat(),
        )
        .unwrap();
        vite.start_kill().unwrap();
        let _ = vite.wait().await;
        assert!(
            result.status.success(),
            "{case}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}
