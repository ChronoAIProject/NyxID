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
    mw::auth::AuthUser,
    services::assistant_workspaces::{
        Person,
        operations::{self, Change, Error, Read},
    },
};

fn private(response: Response) -> Response {
    crate::mw::browser_cookies::private_response(response)
}

fn reply(result: Result<Value, Error>) -> Response {
    let error = match result {
        Ok(value) => return private(Json(value).into_response()),
        Err(error) => error,
    };
    let (status, key) = match error {
        Error::Reason(status, reason) => (status, reason),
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
    reply(operations::change(&state, person, change).await)
}

/// Browsers drop an event without data, so one without a position says `none`.
fn frame(
    notice: crate::services::assistant_workspaces::stream::Notice,
) -> axum::response::sse::Event {
    use crate::services::assistant_workspaces::stream::Notice;
    let (name, position) = match notice {
        Notice::Live => ("live", None),
        Notice::Changed(seq) => ("changed", Some(seq)),
        Notice::Gap(seq) => ("gap", seq),
        Notice::Refused => ("refused", None),
        Notice::Retry => ("retry", None),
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
    async fn every_notice_has_data_so_browsers_deliver_it() {
        let notices = [
            Notice::Live,
            Notice::Changed(Sequence::new(5).unwrap()),
            Notice::Gap(Sequence::new(8)),
            Notice::Gap(None),
            Notice::Refused,
            Notice::Retry,
        ];
        let frames =
            futures::stream::iter(notices.map(|n| Ok::<_, std::convert::Infallible>(frame(n))));
        let body = axum::response::Sse::new(frames).into_response().into_body();
        let bytes = axum::body::to_bytes(body, 4096).await.unwrap();
        assert_eq!(
            std::str::from_utf8(&bytes).unwrap(),
            "event: live\ndata: none\n\n\
             event: changed\ndata: 0000000000000000005\n\n\
             event: gap\ndata: 0000000000000000008\n\n\
             event: gap\ndata: none\n\n\
             event: refused\ndata: none\n\n\
             event: retry\ndata: none\n\n"
        );
    }
}
