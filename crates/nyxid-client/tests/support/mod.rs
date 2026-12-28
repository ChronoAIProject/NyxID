//! A stand-in for NyxID. It signs like NyxID and answers what each test tells it to.
#![allow(dead_code, reason = "each test file uses a part of it")]

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use nyxid_client::{Builder, Client, Error, NoAnswer, NyxId, ResponseFuture, Service, Transport};
use serde_json::{Value, json};

pub const ISSUER: &str = "https://nyxid.test";
pub const PERSON: &str = "11111111-1111-4111-8111-111111111111";
pub const OWNER: &str = "33333333-3333-4333-8333-333333333333";

#[derive(Clone)]
pub struct Key {
    pub id: String,
    private: EncodingKey,
    public: Value,
}

fn openssl(command: &str, input: &[u8]) -> Vec<u8> {
    use std::{io::Write, process::Stdio};
    let mut process = std::process::Command::new("openssl");
    process
        .args(command.split(' '))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = process.spawn().expect("openssl is installed");
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap().stdout
}

impl Key {
    fn new(id: &str) -> Self {
        let pem = openssl("genrsa 2048", b"");
        let modulus = String::from_utf8(openssl("rsa -noout -modulus", &pem)).unwrap();
        let modulus = modulus.trim().strip_prefix("Modulus=").unwrap();
        let modulus: Vec<u8> = (0..modulus.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&modulus[at..at + 2], 16).unwrap())
            .collect();
        let public = json!({
            "kty": "RSA", "use": "sig", "alg": "RS256", "kid": id,
            "n": URL_SAFE_NO_PAD.encode(modulus), "e": "AQAB",
        });
        Self {
            id: id.into(),
            private: EncodingKey::from_rsa_pem(&pem).unwrap(),
            public,
        }
    }

    /// The same few keys for every test in a file, because a new one takes a moment.
    pub fn first() -> Self {
        static KEY: OnceLock<Key> = OnceLock::new();
        KEY.get_or_init(|| Self::new("first")).clone()
    }

    pub fn second() -> Self {
        static KEY: OnceLock<Key> = OnceLock::new();
        KEY.get_or_init(|| Self::new("second")).clone()
    }

    pub fn jwks(&self) -> Vec<u8> {
        serde_json::to_vec(&json!({"keys": [&self.public]})).unwrap()
    }

    pub fn sign(&self, claims: &Value) -> String {
        self.sign_as(Some("JWT"), claims)
    }

    pub fn sign_as(&self, kind: Option<&str>, claims: &Value) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(self.id.clone());
        header.typ = kind.map(str::to_owned);
        jsonwebtoken::encode(&header, claims, &self.private).unwrap()
    }

    /// The same key under another name or algorithm.
    pub fn sign_with(&self, id: Option<&str>, algorithm: Algorithm, claims: &Value) -> String {
        let mut header = Header::new(algorithm);
        header.kid = id.map(str::to_owned);
        jsonwebtoken::encode(&header, claims, &self.private).unwrap()
    }
}

/// One request that the stand-in got.
#[derive(Clone)]
pub struct Asked {
    pub path: String,
    pub uri: Uri,
    pub form: BTreeMap<String, String>,
    pub json: Value,
    pub authorization: Option<String>,
    pub agent: Option<String>,
}

#[derive(Default)]
struct Known {
    keys: Vec<Value>,
    answers: BTreeMap<String, (u16, String)>,
    asked: Vec<Asked>,
    slow: BTreeMap<String, Duration>,
}

#[derive(Clone)]
pub struct StandIn {
    pub url: String,
    known: Arc<Mutex<Known>>,
}

impl StandIn {
    pub async fn start() -> Self {
        let known = Arc::new(Mutex::new(Known {
            keys: vec![Key::first().public],
            ..Known::default()
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new().fallback(answer).with_state(known.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self { url, known }
    }

    pub fn nyxid(&self) -> NyxId {
        self.named(&[ISSUER], &[ISSUER])
    }

    /// With all names that NyxID has as issuer and as audience.
    pub fn named(&self, issuers: &[&str], audiences: &[&str]) -> NyxId {
        let builder = self.builder().issuers(issuers.iter().copied());
        let builder = builder.audiences(audiences.iter().copied());
        builder.build().unwrap()
    }

    /// With the transport of the library if it has one.
    pub fn builder(&self) -> Builder {
        let builder = NyxId::builder(&self.url);
        #[cfg(not(feature = "reqwest"))]
        let builder = builder.transport(self.clone());
        builder
    }

    /// From now on, this path gets this answer.
    pub fn answer(&self, path: &str, status: u16, body: impl ToString) {
        self.known
            .lock()
            .unwrap()
            .answers
            .insert(path.into(), (status, body.to_string()));
    }

    /// From now on, this path has its usual answer again.
    pub fn recover(&self, path: &str) {
        self.known.lock().unwrap().answers.remove(path);
    }

    pub fn publish(&self, keys: &[Key]) {
        self.known.lock().unwrap().keys = keys.iter().map(|key| key.public.clone()).collect();
    }

    pub fn publish_raw(&self, keys: Vec<Value>) {
        self.known.lock().unwrap().keys = keys;
    }

    /// From now on, this path takes that long to answer.
    pub fn slow(&self, path: &str, time: Duration) {
        self.known.lock().unwrap().slow.insert(path.into(), time);
    }

    pub fn asked(&self, path: &str) -> Vec<Asked> {
        self.known
            .lock()
            .unwrap()
            .asked
            .iter()
            .filter(|asked| asked.path == path)
            .cloned()
            .collect()
    }
}

// The same handler serves real HTTP with reqwest and in-process requests without it.
impl Transport for StandIn {
    fn send(&self, request: http::Request<Vec<u8>>, limit: usize) -> ResponseFuture<'_> {
        assert_eq!(limit, 1024 * 1024);
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            if let Some(value) = parts.headers.get("authorization") {
                assert!(value.is_sensitive());
            }
            let response = answer(
                State(self.known.clone()),
                parts.uri,
                parts.headers,
                body.into(),
            )
            .await;
            let (parts, body) = response.into_parts();
            let bytes = axum::body::to_bytes(body, limit)
                .await
                .map_err(|_| NoAnswer::Status(parts.status))?;
            Ok(http::Response::from_parts(parts, bytes.to_vec()))
        })
    }
}

async fn answer(
    State(known): State<Arc<Mutex<Known>>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (answer, slow) = {
        let mut known = known.lock().unwrap();
        let text = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let form = text("content-type").is_some_and(|kind| kind.contains("form"));
        known.asked.push(Asked {
            path: uri.path().into(),
            uri: uri.clone(),
            form: if form {
                serde_urlencoded::from_bytes(&body).unwrap()
            } else {
                BTreeMap::new()
            },
            json: serde_json::from_slice(&body).unwrap_or_default(),
            authorization: text("authorization"),
            agent: text("user-agent"),
        });
        let answer = match (known.answers.get(uri.path()), uri.path()) {
            (Some(answer), _) => answer.clone(),
            (None, "/.well-known/jwks.json") => (200, json!({ "keys": known.keys }).to_string()),
            (None, _) => (404, String::new()),
        };
        let slow = known.slow.get(uri.path()).copied().unwrap_or_default();
        (answer, slow)
    };
    tokio::time::sleep(slow).await;
    let status = StatusCode::from_u16(answer.0).unwrap();
    if status.is_redirection() {
        return (status, [("location", answer.1)]).into_response();
    }
    (status, answer.1).into_response()
}

/// The outage of a NyxID that answers with this status and nothing that helps.
pub fn useless(status: u16) -> Error {
    NoAnswer::Status(StatusCode::from_u16(status).unwrap()).into()
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// An example of the contract, with times that count now.
pub fn example(path: &str) -> Value {
    let all: Value = serde_json::from_str(include_str!("../../contract/claims.json")).unwrap();
    let mut example = all
        .pointer(path)
        .unwrap_or_else(|| panic!("no example {path}"))
        .clone();
    if example.get("exp").is_some() {
        example["exp"] = (now() + 60).into();
        example["iat"] = now().into();
    }
    example
}

/// An example with other values. A value of null takes a field away.
pub fn changed(path: &str, changes: &Value) -> Value {
    let mut example = example(path);
    for (name, value) in changes.as_object().unwrap() {
        match value {
            Value::Null => drop(example.as_object_mut().unwrap().remove(name)),
            value => example[name] = value.clone(),
        }
    }
    example
}

pub fn service() -> Service {
    Service {
        id: "service".into(),
        audience: "https://app.test".into(),
    }
}

pub fn client() -> Client {
    Client::confidential("app", "app-secret")
}
