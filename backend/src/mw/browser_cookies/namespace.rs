//! Translate NyxID authentication cookies at the HTTP boundary only.
//! Keep the browser-enforced __Host- prefix outermost, including on clears.
use super::{PREFIX, SESSION_COOKIE, cookie_pairs, isolated_cookie, unique_cookie};
use crate::{
    AppState,
    handlers::auth::{REFRESH_TOKEN_COOKIE_NAME, append_set_cookie, build_cookie},
    models::session::Session,
    mw::{
        auth::{ACCESS_TOKEN_COOKIE_NAME, SESSION_COOKIE_NAME},
        cookie_domain, rate_limit,
    },
    services::{session_authority, token_service},
};
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{Extensions, HeaderMap, HeaderValue, Method, header},
    middleware::Next,
    response::Response,
};
use mongodb::bson::{DateTime, Document, doc};
use std::{
    net::SocketAddr,
    sync::{Arc, OnceLock},
};

fn split_host(name: &str) -> (&str, &str) {
    name.strip_prefix(PREFIX)
        .map_or(("", name), |name| (PREFIX, name))
}

fn owned(name: &str) -> bool {
    isolated_cookie(name)
        || matches!(
            name,
            ACCESS_TOKEN_COOKIE_NAME | REFRESH_TOKEN_COOKIE_NAME | "nyx_browser_sso"
        )
}

pub(crate) fn session_name(namespace: &str, isolated: bool) -> String {
    wire(
        namespace,
        if isolated {
            SESSION_COOKIE
        } else {
            SESSION_COOKIE_NAME
        },
    )
}

fn wire(namespace: &str, name: &str) -> String {
    let (host, logical) = split_host(name);
    format!("{host}{namespace}_{logical}")
}

// An explicit local write (even a clear) retires fallback in this browser.
// Otherwise signing into B and then signing out could silently restore A.
fn legacy_candidate<'a>(headers: &'a HeaderMap, local: &str, session: &str) -> Option<&'a str> {
    let moved = format!("{local}_moved");
    if cookie_pairs(headers).any(|(key, _)| key == local || key == moved) {
        return None;
    }
    unique_cookie(headers, session)
}

fn select_cookies(headers: &mut HeaderMap, namespace: &str, session: &str, legacy: Option<&str>) {
    let mut kept = Vec::new();
    for (name, value) in cookie_pairs(headers) {
        let (host, bare) = split_host(name);
        if let Some(logical) = bare
            .strip_prefix(namespace)
            .and_then(|s| s.strip_prefix('_'))
            && owned(logical)
        {
            kept.push(format!("{host}{logical}={value}"));
        } else if !owned(bare) {
            kept.push(format!("{name}={value}"));
        }
    }
    if let Some(token) = legacy {
        kept.push(format!("{session}={token}"));
    }
    headers.remove(header::COOKIE);
    if !kept.is_empty() {
        let mut cookie = HeaderValue::from_str(&kept.join("; ")).expect("ASCII cookie pairs");
        cookie.set_sensitive(true);
        headers.insert(header::COOKIE, cookie);
    }
}

#[derive(Clone)]
struct Migration {
    hash: String,
    expires: Arc<OnceLock<chrono::DateTime<chrono::Utc>>>,
}

/// Called only after the ordinary session, account, MFA and federation checks.
pub(crate) fn authenticated(extensions: &Extensions, session: &Session) {
    if let Some(migration) = extensions.get::<Migration>()
        && session.token_hash == migration.hash
    {
        let _ = migration.expires.set(session.expires_at);
    }
}

// A foreign cookie must not trigger CSRF or count as a second credential.
// The ordinary session extractor still grants (or refuses) authority.
async fn local_candidate(state: &AppState, hash: &str) -> crate::errors::AppResult<bool> {
    let mut filter = doc! {
        "token_hash": hash,
        "revoked": false,
        "expires_at": {"$gt": DateTime::now()},
    };
    if let Some(cutover) = state.config.browser_sso.cutover_at {
        filter.insert("created_at", doc! {"$gt": cutover});
    }
    Ok(state
        .db
        .collection::<Document>(super::SESSIONS)
        .find_one(session_authority::authenticated(filter))
        .projection(doc! {"_id": 1})
        .await?
        .is_some())
}

fn rename_writes(headers: &mut HeaderMap, namespace: &str, session: &str) -> bool {
    let mut session_written = false;
    for (key, cookie) in headers.iter_mut() {
        if key == header::SET_COOKIE
            && let Ok(text) = cookie.to_str()
            && let Some((name, rest)) = text.split_once('=')
            && owned(split_host(name).1)
        {
            session_written |= name == session;
            let value = format!("{}={rest}", wire(namespace, name));
            *cookie = HeaderValue::from_str(&value).expect("validated cookie namespace");
            cookie.set_sensitive(true);
        }
    }
    session_written
}

pub(crate) async fn middleware(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> crate::errors::AppResult<Response> {
    let config = &state.config;
    let namespace = config
        .browser_sso
        .cookie_namespace
        .as_deref()
        .expect("installed with a namespace");
    let isolated = config.browser_sso.isolated_cookies;
    let session = if isolated {
        SESSION_COOKIE
    } else {
        SESSION_COOKIE_NAME
    };
    // Ordinary reads already look the session up in AuthUser. Only a
    // credential/origin fence that runs on *presence* needs an earlier check.
    let fence = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) || request.headers().contains_key(header::UPGRADE)
        || request.headers().contains_key(header::AUTHORIZATION)
        || request.headers().contains_key("x-api-key");
    let local = wire(namespace, session);
    // Probes never authenticate or look up sessions, even with incidental credentials.
    let migration = if !matches!(request.uri().path(), "/health" | "/ready")
        && let Some(token) = legacy_candidate(request.headers(), &local, session)
    {
        let hash = token_service::browser_session_hash(token, isolated);
        if !fence || local_candidate(&state, &hash).await? {
            let expires = Arc::new(OnceLock::new());
            let token = token.to_owned();
            request.extensions_mut().insert(Migration {
                hash,
                expires: expires.clone(),
            });
            Some((token, expires))
        } else {
            None
        }
    } else {
        None
    };
    let trusted = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|ConnectInfo(peer)| {
            rate_limit::is_trusted_proxy(peer.ip(), &config.trusted_proxy_ips)
        });
    let domain = if isolated {
        None
    } else {
        cookie_domain::alias_domain(config, request.headers(), trusted).or(config.cookie_domain())
    };
    select_cookies(
        request.headers_mut(),
        namespace,
        session,
        migration.as_ref().map(|(token, _)| token.as_str()),
    );
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    let mut written = rename_writes(headers, namespace, session);
    let secure = isolated || config.use_secure_cookies();
    if !written
        && let Some((token, expires)) = migration
        && let Some(remaining) = expires
            .get()
            .map(|expiry| (*expiry - chrono::Utc::now()).num_seconds())
        && remaining > 0
    {
        append_set_cookie(
            headers,
            build_cookie(&local, &token, remaining, "/", secure, domain),
        )?;
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        written = true;
    }
    if written {
        append_set_cookie(
            headers,
            build_cookie(
                &format!("{local}_moved"),
                "1",
                token_service::SESSION_TTL_SECS,
                "/",
                secure,
                domain,
            ),
        )?;
    }
    Ok(response)
}

#[cfg(test)]
mod tests;
