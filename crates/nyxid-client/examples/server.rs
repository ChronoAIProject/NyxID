//! A small server that people sign in to and that agents call through NyxID.
//!
//! ```sh
//! NYXID_URL=https://nyx-api.example.com NYXID_CLIENT_ID=... NYXID_CLIENT_SECRET=... \
//! NYXID_SERVICE_ID=... NYXID_SERVICE_AUDIENCE=https://app.example.com \
//!     cargo run --example server
//! ```
//!
//! It listens on port 8080. `GET /me` says who calls. `/sign-in` signs somebody in with a browser; the
//! client in NyxID must have the redirect address `http://localhost:8080/callback`.
//!
//! It remembers used identity tokens in its own memory, which is right for one replica only.

use std::{env, sync::Arc};

use axum::{
    Router,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use nyxid_client::{
    Accepted, Callback, Client, Error, InMemory, NyxId, Refusal, Service, SignInMemory,
    SignInRequest, bearer, identity_token, is_agent_key,
};

const BACK: &str = "http://localhost:8080/callback";

struct App {
    nyxid: NyxId,
    client: Client,
    service: Service,
    accepted: Accepted,
    seen: InMemory,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let id = env::var("NYXID_CLIENT_ID")?;
    let app = App {
        nyxid: NyxId::builder(env::var("NYXID_URL")?)
            .product("example-server", "1.0")
            .build()?,
        accepted: Accepted::clients([id.clone()]),
        client: Client::confidential(id, env::var("NYXID_CLIENT_SECRET")?),
        service: Service {
            id: env::var("NYXID_SERVICE_ID")?,
            audience: env::var("NYXID_SERVICE_AUDIENCE")?,
        },
        seen: InMemory::default(),
    };
    // A wrong secret would look as if everybody had signed out, so find out now. An outage ends by itself, so
    // start anyway.
    if let Err(error @ Error::Misconfigured) = app.nyxid.check_client(&app.client).await {
        return Err(error.into());
    }
    let router = Router::new()
        .route("/me", get(me))
        .route("/sign-in", get(sign_in))
        .route("/callback", get(callback))
        .with_state(Arc::new(app));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:8080").await?;
    Ok(axum::serve(listener, router).await?)
}

/// Who calls. Every other route would begin like this.
async fn who(app: &App, headers: &HeaderMap) -> Result<String, Error> {
    // Through NyxID's proxy.
    if let Some(token) = identity_token(headers)? {
        // Two identities in one request could name two callers.
        if headers.contains_key(header::AUTHORIZATION) {
            return Err(Refusal::Malformed.into());
        }
        let caller = app
            .nyxid
            .identity(std::slice::from_ref(&app.service), token)
            .await?
            .once(&app.seen)
            .await?;
        return Ok(match caller.person() {
            Some(person) => format!("person {person}"),
            None => format!("{:?} with the account {}", caller.caller, caller.subject),
        });
    }
    match bearer(headers)? {
        Some(key) if is_agent_key(key) => {
            let key = app.nyxid.agent_key(&app.client, &app.service, key).await?;
            Ok(format!("{:?}", key.agent))
        }
        Some(token) => {
            let token = app.nyxid.access_token(&app.accepted, token).await?;
            app.nyxid.confirm(&app.client, &token).await?;
            Ok(format!("{:?} {}", token.holder, token.subject))
        }
        None => Ok("nobody".into()),
    }
}

async fn me(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    who(&app, &headers)
        .await
        .map_or_else(refuse, IntoResponse::into_response)
}

fn refuse(error: Error) -> Response {
    // The reason goes to the log, and never to the caller.
    eprintln!("{error}");
    match error {
        Error::Refused(_) => StatusCode::UNAUTHORIZED,
        Error::Unavailable(_) | Error::Busy | Error::Misconfigured | Error::Store => {
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
    .into_response()
}

async fn sign_in(State(app): State<Arc<App>>) -> Response {
    let request = SignInRequest::new(BACK).scopes(&["profile", "email"]);
    let sign_in = app.nyxid.start_sign_in(&app.client, &request);
    let memory = serde_json::to_vec(&sign_in.memory).expect("it is plain text");
    let response = Redirect::to(sign_in.address.as_str()).into_response();
    remember(response, &URL_SAFE_NO_PAD.encode(memory), 600)
}

/// A real server has https, and adds `Secure` and the name `__Host-sign_in`.
fn remember(mut response: Response, value: &str, seconds: u32) -> Response {
    let cookie = format!("sign_in={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={seconds}");
    response
        .headers_mut()
        .insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
    response
}

async fn callback(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(query): Query<Callback>,
) -> Response {
    let cookies = headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let memory = cookies
        .split("; ")
        .find_map(|cookie| cookie.strip_prefix("sign_in="))
        .and_then(|cookie| URL_SAFE_NO_PAD.decode(cookie).ok())
        .and_then(|bytes| serde_json::from_slice::<SignInMemory>(&bytes).ok());
    let Some(memory) = memory else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let response = match app.nyxid.finish_sign_in(&app.client, memory, query).await {
        // Here a real server starts its own session and keeps `tokens`, encrypted.
        Ok(signed_in) => format!(
            "Hello {}",
            signed_in.person.name.unwrap_or(signed_in.person.subject)
        )
        .into_response(),
        Err(error) => refuse(error),
    };
    // The sign-in is over, whatever came of it.
    remember(response, "", 0)
}
