use axum::{
    Json,
    extract::{
        Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::{
    AppState,
    mw::auth::{AuthMethod, AuthUser},
    services::assistant_workspaces::{
        self, Person, ShareReturn,
        operations::{self, Change, Error, Read},
    },
};

use crate::services::assistant_workspaces::setup::{self, Request, requests};
use axum::extract::Path;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct List {
    conversation_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Version {
    version: Option<i64>,
}

pub async fn post_plan(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: axum::http::HeaderMap,
    payload: Result<Json<Box<serde_json::value::RawValue>>, JsonRejection>,
) -> Response {
    let key = idempotency_key(&headers);
    let body = payload.as_ref().ok().map(|Json(raw)| raw.as_ref());
    submission(
        Box::pin(setup::plans::post(&state, &auth, key, body)).await,
        "plan",
    )
}

pub async fn post_request(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: axum::http::HeaderMap,
    payload: Result<Json<Box<serde_json::value::RawValue>>, JsonRejection>,
) -> Response {
    let key = idempotency_key(&headers);
    let body = payload.as_ref().ok().map(|Json(raw)| raw.as_ref());
    submission(
        Box::pin(requests::post(&state, &auth, key, body)).await,
        "requests",
    )
}

fn idempotency_key(headers: &axum::http::HeaderMap) -> Option<&str> {
    let values = headers.get_all("idempotency-key");
    let mut keys = values.iter();
    keys.next()
        .and_then(|v| v.to_str().ok())
        .filter(|_| keys.next().is_none())
}

fn submission(result: Result<Value, Error>, field: &str) -> Response {
    let problem = |path: &str, reason: &str| {
        private(
            (
                StatusCode::BAD_REQUEST,
                Json(setup::plans::diagnostic(path, reason)),
            )
                .into_response(),
        )
    };
    match result {
        Ok(value) => private((StatusCode::CREATED, Json(value)).into_response()),
        Err(Error::Plan { path, reason, .. }) => problem(&path, reason),
        Err(Error::Invalid) => problem(field, "invalid_value"),
        Err(e) => reply(Err(e)),
    }
}

pub async fn get_request(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> Response {
    reply(Box::pin(requests::get(&state, &auth, &id)).await)
}

pub async fn read_request(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> Response {
    let Ok(person) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    reply(Box::pin(requests::page(&state, person, &id, None)).await)
}

pub async fn decide_request(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    payload: Result<Json<requests::Decision>, JsonRejection>,
) -> Response {
    let Ok(person) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    let Ok(Json(decision)) = payload else {
        return reply(Err(Error::Invalid));
    };
    reply(Box::pin(requests::page(&state, person, &id, Some(decision))).await)
}

pub async fn get_plan(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> Response {
    reply(Box::pin(setup::plans::get(&state, &auth, &id)).await)
}

pub async fn templates(
    State(state): State<AppState>,
    auth: AuthUser,
    payload: Result<Json<setup::templates::Action>, JsonRejection>,
) -> Response {
    let Ok(person) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    let Ok(Json(body)) = payload else {
        return reply(Err(Error::Invalid));
    };
    reply(Box::pin(setup::templates::http(&state, person, body)).await)
}

async fn proposal(
    state: AppState,
    auth: AuthUser,
    id: &str,
    request: Result<Request, Error>,
) -> Response {
    let Ok(person) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    let request = match request {
        Ok(r) => r,
        Err(e) => return reply(Err(e)),
    };
    reply(Box::pin(setup::human(&state, person, id, request)).await)
}

use operations::{cma, erasure};

pub(super) async fn deletion_plan(
    state: &AppState,
    body: axum::body::Body,
    administrator: bool,
) -> erasure::Plan {
    if !erasure::enabled(state) {
        return erasure::Plan::default();
    }
    let bytes = axum::body::to_bytes(body, 512 * 1024).await;
    erasure::plan(bytes.as_deref().unwrap_or(b"?"), administrator)
}

pub async fn deletion_preview(State(state): State<AppState>, auth: AuthUser) -> Response {
    if !erasure::enabled(&state) {
        return reply(Err(Error::Missing));
    }
    let Ok(person) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    reply(Box::pin(erasure::preview(&state, person)).await)
}

#[derive(Deserialize)]
pub struct ErasurePage {
    after: Option<String>,
}

pub async fn erasures(
    State(state): State<AppState>,
    auth: AuthUser,
    query: Result<Query<ErasurePage>, QueryRejection>,
) -> Response {
    if !erasure::enabled(&state) {
        return reply(Err(Error::Missing));
    }
    let Ok(Query(query)) = query else {
        return reply(Err(Error::Invalid));
    };
    if Person::authenticated(&auth).is_err() {
        return reply(Err(Error::Refused));
    }
    if let Err(e) = super::admin_helpers::require_admin(&state, &auth).await {
        return private(e.into_response());
    }
    reply(Box::pin(erasure::list(&state, query.after)).await)
}

pub async fn manage_erasures(
    State(state): State<AppState>,
    auth: AuthUser,
    payload: Result<Json<erasure::Request>, JsonRejection>,
) -> Response {
    if !erasure::enabled(&state) {
        return reply(Err(Error::Missing));
    }
    let Ok(person) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    if let Err(e) = super::admin_helpers::require_admin(&state, &auth).await {
        return private(e.into_response());
    }
    let Ok(Json(request)) = payload else {
        return reply(Err(Error::Invalid));
    };
    reply(Box::pin(erasure::admin(&state, person, request)).await)
}

use setup::cma::create as creation;
type CreationQuery = Result<Query<creation::Query>, QueryRejection>;
pub async fn creation_options(
    State(state): State<AppState>,
    auth: AuthUser,
    q: CreationQuery,
) -> Response {
    let Ok(p) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    let Ok(Query(q)) = q else {
        return reply(Err(Error::Invalid));
    };
    let interactive = auth.auth_method == AuthMethod::Session;
    reply(Box::pin(creation::options(&state, p, q, false, interactive)).await)
}
pub async fn creation_places(
    State(state): State<AppState>,
    auth: AuthUser,
    q: CreationQuery,
) -> Response {
    let Ok(p) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    let Ok(Query(q)) = q else {
        return reply(Err(Error::Invalid));
    };
    let interactive = auth.auth_method == AuthMethod::Session;
    reply(Box::pin(creation::options(&state, p, q, true, interactive)).await)
}
pub async fn creation_jobs(
    State(state): State<AppState>,
    auth: AuthUser,
    q: Result<Query<creation::Jobs>, QueryRejection>,
) -> Response {
    let Ok(p) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    let Ok(Query(q)) = q else {
        return reply(Err(Error::Invalid));
    };
    reply(Box::pin(creation::jobs(&state, p, q)).await)
}
pub async fn creation_get(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> Response {
    let Ok(p) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    if auth.auth_method == AuthMethod::Session {
        return reply(Box::pin(creation::open_review(&state, p, &id)).await);
    }
    reply(Box::pin(creation::get(&state, p, &id, false)).await)
}
pub async fn creation_cancel(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(p) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    if !matches!(body,Ok(Json(v)) if v==json!({})) {
        return reply(Err(Error::Invalid));
    }
    reply(Box::pin(creation::get(&state, p, &id, true)).await)
}
pub async fn creation_confirm(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: axum::http::HeaderMap,
    body: Result<Json<creation::Form>, JsonRejection>,
) -> Response {
    let Ok(p) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    let (Some(key), Ok(Json(form))) = (idempotency_key(&headers), body) else {
        return reply(Err(Error::Invalid));
    };
    if form.consent_review.is_some()
        && super::oauth_app_consent::browser(&state, &auth, &headers).is_err()
    {
        return reply(Err(Error::Refused));
    }
    match Box::pin(creation::confirm(&state, p, key, form)).await {
        Ok((true, v, press)) => {
            let response = private((StatusCode::ACCEPTED, Json(v)).into_response());
            match press {
                Some(press) => {
                    super::oauth_app_consent::finish(&state, &auth, press, response).await
                }
                None => response,
            }
        }
        other => reply(other.map(|(_, v, _)| v)),
    }
}

pub async fn creation_allow(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<creation::Allow>, JsonRejection>,
) -> Response {
    let Ok(p) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    if super::oauth_app_consent::browser(&state, &auth, &headers).is_err() {
        return reply(Err(Error::Refused));
    }
    let Ok(Json(body)) = body else {
        return reply(Err(Error::Invalid));
    };
    match Box::pin(creation::allow(&state, p, &id, body)).await {
        Ok((v, press)) => {
            super::oauth_app_consent::finish(&state, &auth, press, reply(Ok(v))).await
        }
        Err(e) => reply(Err(e)),
    }
}

pub async fn creation_review(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> Response {
    let Ok(p) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    reply(Box::pin(creation::review(&state, p, &id, None)).await)
}
pub async fn creation_accept(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    body: Result<Json<creation::Accept>, JsonRejection>,
) -> Response {
    let Ok(p) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    let Ok(Json(body)) = body else {
        return reply(Err(Error::Invalid));
    };
    match Box::pin(creation::review(&state, p, &id, Some(body))).await {
        Ok(v) => private((StatusCode::ACCEPTED, Json(v)).into_response()),
        Err(e) => reply(Err(e)),
    }
}
pub async fn cma_agents(
    State(state): State<AppState>,
    auth: AuthUser,
    params: Result<Query<cma::List>, QueryRejection>,
) -> Response {
    let Ok(Query(list)) = params else {
        return reply(Err(Error::Invalid));
    };
    reply(Box::pin(cma::list(&state, &auth, list)).await)
}

pub async fn cma_change(
    State(state): State<AppState>,
    auth: AuthUser,
    payload: Result<Json<cma::Decision>, JsonRejection>,
) -> Response {
    let Ok(Json(decision)) = payload else {
        return reply(Err(Error::Invalid));
    };
    reply(Box::pin(cma::change(&state, &auth, decision)).await)
}

pub async fn cma_review(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> Response {
    reply(Box::pin(setup::cma::review(&state, &auth, &id, None)).await)
}

pub async fn cma_decide(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    payload: Result<Json<setup::cma::Accept>, JsonRejection>,
) -> Response {
    let Ok(Json(accept)) = payload else {
        return reply(Err(Error::Invalid));
    };
    reply(Box::pin(setup::cma::review(&state, &auth, &id, Some(accept))).await)
}

pub async fn proposal_cma_review(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, index)): Path<(String, usize)>,
) -> Response {
    reply(
        Box::pin(setup::cma::planning::decision(
            &state, &auth, &id, index, None,
        ))
        .await,
    )
}
pub async fn proposal_cma_decide(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, index)): Path<(String, usize)>,
    payload: Result<Json<setup::cma::planning::ConfirmLink>, JsonRejection>,
) -> Response {
    let Ok(Json(accept)) = payload else {
        return reply(Err(Error::Invalid));
    };
    reply(
        Box::pin(setup::cma::planning::decision(
            &state,
            &auth,
            &id,
            index,
            Some(accept),
        ))
        .await,
    )
}

pub async fn inventory(State(state): State<AppState>, auth: AuthUser) -> Response {
    proposal(state, auth, "", Ok(Request::Inventory)).await
}
pub async fn proposals(
    State(state): State<AppState>,
    auth: AuthUser,
    query: Result<Query<List>, QueryRejection>,
) -> Response {
    proposal(
        state,
        auth,
        "",
        query
            .map(|Query(q)| Request::List(q.conversation_id))
            .map_err(|_| Error::Invalid),
    )
    .await
}
pub async fn read_proposal(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    query: Result<Query<Version>, QueryRejection>,
) -> Response {
    proposal(
        state,
        auth,
        &id,
        query
            .map(|Query(q)| Request::Read(q.version))
            .map_err(|_| Error::Invalid),
    )
    .await
}
pub async fn edit_proposal(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    payload: Result<Json<Box<serde_json::value::RawValue>>, JsonRejection>,
) -> Response {
    proposal(
        state,
        auth,
        &id,
        payload
            .map_err(|_| Error::Invalid)
            .and_then(|Json(raw)| setup::Edit::parse(&raw).map(Request::Edit)),
    )
    .await
}
pub async fn confirm_proposal(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    payload: Result<Json<setup::Confirm>, JsonRejection>,
) -> Response {
    proposal(
        state,
        auth,
        &id,
        payload
            .map(|Json(body)| Request::Confirm(body))
            .map_err(|_| Error::Invalid),
    )
    .await
}
pub async fn approve_proposal(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    payload: Result<Json<setup::Approve>, JsonRejection>,
) -> Response {
    proposal(
        state,
        auth,
        &id,
        payload
            .map(|Json(body)| Request::Approve(body))
            .map_err(|_| Error::Invalid),
    )
    .await
}
pub async fn create_proposal(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    payload: Result<Json<setup::Create>, JsonRejection>,
) -> Response {
    proposal(
        state,
        auth,
        &id,
        payload
            .map(|Json(body)| Request::Create(body))
            .map_err(|_| Error::Invalid),
    )
    .await
}
pub async fn resume_proposal(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    payload: Result<Json<setup::JobRequest>, JsonRejection>,
) -> Response {
    proposal(
        state,
        auth,
        &id,
        payload
            .map(|Json(body)| Request::Resume(body))
            .map_err(|_| Error::Invalid),
    )
    .await
}
pub async fn stop_proposal(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    payload: Result<Json<setup::JobRequest>, JsonRejection>,
) -> Response {
    proposal(
        state,
        auth,
        &id,
        payload
            .map(|Json(body)| Request::Stop(body))
            .map_err(|_| Error::Invalid),
    )
    .await
}
pub async fn remove_hires(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    payload: Result<Json<setup::JobRequest>, JsonRejection>,
) -> Response {
    proposal(
        state,
        auth,
        &id,
        payload
            .map(|Json(body)| Request::Remove(body))
            .map_err(|_| Error::Invalid),
    )
    .await
}

pub async fn proposal_return(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> Response {
    proposal(state, auth, &id, Ok(Request::Return)).await
}

pub async fn pending(State(state): State<AppState>, auth: AuthUser) -> Response {
    proposal(state, auth, "", Ok(Request::Pending)).await
}
fn private(response: Response) -> Response {
    crate::mw::browser_cookies::private_response(response)
}

fn reply(result: Result<Value, Error>) -> Response {
    let error = match result {
        Ok(value) => return private(Json(value).into_response()),
        Err(error) => error,
    };
    let (status, key) = match error {
        Error::RetryAfter(status, reason, delay) if !delay.is_zero() => {
            let seconds = delay
                .as_secs()
                .saturating_add(u64::from(delay.subsec_nanos() > 0));
            return private(
                (
                    status,
                    [(header::RETRY_AFTER, seconds.to_string())],
                    Json(json!({"error":reason})),
                )
                    .into_response(),
            );
        }
        Error::Reason(status, reason) | Error::RetryAfter(status, reason, _) => (status, reason),
        Error::RequestBody { path, reason: "not_independent", .. } => {
            let problem = json!({"path":path,"reason":"not_independent"});
            return private((StatusCode::CONFLICT, Json(json!({"error":"not_independent","problems":[problem]}))).into_response());
        }
        Error::RequestBody { path, reason, expected } => {
            let fix = match reason {
                "missing_field" => "Supply this required field.",
                "unknown_field" => "Use only the fields in allowed_fields.",
                _ => "Use the type, choices and limits in expected.",
            };
            let problem = json!({"path":path,"reason":reason,"expected":expected,"fix":fix});
            return private((StatusCode::BAD_REQUEST, Json(json!({"error":"invalid","problems":[problem]}))).into_response());
        }
        Error::Plan { path, reason, hint } => {
            return private(
                (
                    StatusCode::BAD_REQUEST,
                    Json(setup::plan_failure("edit", &path, reason, hint)),
                )
                    .into_response(),
            );
        }
        Error::SpendCeiling(maximum) => return private((StatusCode::BAD_REQUEST,
            Json(json!({"error":"limit_spend_ceiling", "maximum_micros":maximum.map(|n|n.to_string())}))).into_response()),
        Error::Invalid => (StatusCode::BAD_REQUEST, "invalid"),
        Error::Refused => (StatusCode::FORBIDDEN, "refused"),
        Error::Missing => (StatusCode::NOT_FOUND, "missing"),
        Error::Conflict => (StatusCode::CONFLICT, "conflict"),
        Error::Changed => (StatusCode::PRECONDITION_FAILED, "changed"),
        Error::Busy => (StatusCode::TOO_MANY_REQUESTS, "busy"),
        Error::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    };
    let mut response = (status, Json(json!({"error": key}))).into_response();
    if status == StatusCode::TOO_MANY_REQUESTS {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, "5".parse().unwrap());
    }
    private(response)
}

pub async fn share_return(
    State(state): State<AppState>,
    auth: AuthUser,
    payload: Result<Json<ShareReturn>, JsonRejection>,
) -> Response {
    let Ok(person) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    let pair = payload.ok().map(|Json(body)| body);
    match assistant_workspaces::share_return(&state, person, pair).await {
        Ok(link) => private(Json(link).into_response()),
        Err(error) => reply(Err(error)),
    }
}

pub async fn read(
    State(state): State<AppState>,
    auth: AuthUser,
    params: Result<Query<Read>, QueryRejection>,
) -> Response {
    let Ok(person) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    let Ok(Query(query)) = params else {
        return reply(Err(Error::Invalid));
    };
    reply(operations::read(&state, person, query).await)
}

pub async fn change(
    axum::Extension(policy): axum::Extension<
        crate::services::billing::route_inventory::BillingRoutePolicy,
    >,
    State(state): State<AppState>,
    auth: AuthUser,
    payload: Result<Json<Change>, JsonRejection>,
) -> Response {
    let Ok(person) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    let Ok(Json(change)) = payload else {
        return reply(Err(Error::Invalid));
    };
    reply(operations::change(&state, person, change.with_route(Some(policy))).await)
}

/// Browsers drop an event without data, so one without a position says `none`.
fn frame(
    notice: crate::services::assistant_workspaces::stream::Notice,
) -> axum::response::sse::Event {
    use crate::services::assistant_workspaces::stream::Notice;
    let (name, position) = match notice {
        Notice::Live => ("live", None),
        Notice::Capacity => ("capacity", None),
        Notice::Changed(seq, hints) => {
            let event = axum::response::sse::Event::default().event("changed");
            let event = if !hints.is_empty()
                && let Ok(id) = serde_json::to_string(&hints)
            {
                event.id(id)
            } else {
                event
            };
            return event.data(String::from(seq));
        }
        Notice::Progress(seq) => ("progress", Some(seq)),
        Notice::Gap(seq) => ("gap", seq),
        Notice::Refused => ("refused", None),
        Notice::Retry(Some(delay)) => {
            return axum::response::sse::Event::default()
                .event("retry")
                .data(delay.as_millis().to_string());
        }
        Notice::Retry(None) => ("retry", None),
    };
    axum::response::sse::Event::default()
        .event(name)
        .data(position.map_or_else(|| "none".to_owned(), String::from))
}

pub async fn events(
    State(state): State<AppState>,
    auth: AuthUser,
    params: Result<Query<crate::services::assistant_workspaces::stream::Query>, QueryRejection>,
) -> Response {
    use crate::services::assistant_workspaces::stream::subscribe;
    use axum::response::{Sse, sse::KeepAlive};
    use tokio_stream::{StreamExt, wrappers::ReceiverStream};
    let Ok(person) = Person::authenticated(&auth) else {
        return reply(Err(Error::Refused));
    };
    let Ok(Query(query)) = params else {
        return reply(Err(Error::Invalid));
    };
    let receiver = match subscribe(state, person, query).await {
        Ok(receiver) => receiver,
        Err(error) => return reply(Err(error)),
    };
    let events = ReceiverStream::new(receiver)
        .map(|notice| Ok::<_, std::convert::Infallible>(frame(notice)));
    let mut response = Sse::new(events)
        .keep_alive(KeepAlive::default())
        .into_response();
    response
        .extensions_mut()
        .insert(crate::services::shutdown::RecoverableSubscription);
    response
        .headers_mut()
        .insert("x-accel-buffering", "no".parse().unwrap());
    private(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::assistant_workspaces::stream::Notice;
    use guild_client::contract::common::Sequence;

    #[tokio::test]
    async fn role_conflict_preserves_status_and_field() {
        let response = reply(Err(Error::RequestBody {
            path: "/roles/review_id".into(),
            reason: "not_independent",
            expected: Value::Null,
        }));
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"error":"not_independent","problems":[
                {"path":"/roles/review_id","reason":"not_independent"}]})
        );
    }

    #[tokio::test]
    async fn human_plan_errors_match_tools_and_never_echo_input() {
        let body = json!({"version":1,"digest":"test","plan":{
            "name":"Test","key_prefix":"TEST","goal":"Go","coordinator":"lead",
            "agents":[{"ref":"lead","kind":"connected","job":"Lead","private-text":true}],
            "departments":[]}});
        let raw = serde_json::value::to_raw_value(&body).unwrap();
        let bad = setup::Edit::parse(&raw).err().unwrap();
        assert_eq!(
            bad,
            Error::Plan {
                path: "agents[0]".into(),
                hint: None,
                reason: "unknown_field"
            }
        );
        for (path, reason) in [
            ("plan", "draft_limit"),
            ("version", "version_limit"),
            ("agents[1].services[0]", "unknown_service"),
            ("departments[0].lead", "is_coordinator"),
        ] {
            let response = reply(Err(Error::Plan {
                path: path.into(),
                reason,
                hint: None,
            }));
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let mut expected = json!({"error":"invalid","path":path,"reason":reason});
            if reason == "unknown_service" {
                expected["fix"] = setup::plan_issue("draft_workspace", path, reason)["fix"].clone();
                assert!(expected["fix"].as_str().unwrap().contains("not connected"));
            }
            assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn every_notice_has_data_so_browsers_deliver_it() {
        let notices = [
            Notice::Live,
            Notice::Capacity,
            Notice::Changed(Sequence::new(5).unwrap(), Vec::new()),
            Notice::Progress(Sequence::new(6).unwrap()),
            Notice::Gap(Sequence::new(8)),
            Notice::Gap(None),
            Notice::Refused,
            Notice::Retry(None),
            Notice::Retry(Some(std::time::Duration::from_secs(7))),
        ];
        let frames =
            futures::stream::iter(notices.map(|n| Ok::<_, std::convert::Infallible>(frame(n))));
        let body = axum::response::Sse::new(frames).into_response().into_body();
        let bytes = axum::body::to_bytes(body, 4096).await.unwrap();
        assert_eq!(
            std::str::from_utf8(&bytes).unwrap(),
            "event: live\ndata: none\n\n\
             event: capacity\ndata: none\n\n\
             event: changed\ndata: 0000000000000000005\n\n\
             event: progress\ndata: 0000000000000000006\n\n\
             event: gap\ndata: 0000000000000000008\n\n\
             event: gap\ndata: none\n\n\
             event: refused\ndata: none\n\n\
             event: retry\ndata: none\n\n\
             event: retry\ndata: 7000\n\n"
        );
    }
}
