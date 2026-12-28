//! One upstream subscription per open workspace. Forward only invalidations.
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use guild_client::contract::{common::Sequence, ids::WorkspaceId, operation::EventQuery};
use reqwest::{StatusCode, header};
use serde::Deserialize;
use tokio::{
    sync::mpsc,
    time::{Instant, sleep, sleep_until, timeout},
};

use super::{
    AppState, Person, Uuid,
    operations::{Error, call},
};
use crate::services::sse_parser::BoundedEventDecoder;

const PER_PERSON: usize = 4;
const PER_REPLICA: usize = 256;
pub(super) const RECHECK: Duration = Duration::from_secs(24);
const SILENCE: Duration = Duration::from_secs(45);
pub(super) const RENEW: Duration = Duration::from_secs(270);
static OPEN: LazyLock<Mutex<HashMap<Uuid, usize>>> = LazyLock::new(Mutex::default);

struct Slot(Uuid);

impl Slot {
    fn claim(id: Uuid) -> Result<Self, Error> {
        let mut open = OPEN.lock().map_err(|_| Error::Unavailable)?;
        if open.get(&id).copied().unwrap_or_default() >= PER_PERSON
            || open.values().sum::<usize>() >= PER_REPLICA
        {
            return Err(Error::Reason(StatusCode::TOO_MANY_REQUESTS, "stream_limit"));
        }
        *open.entry(id).or_default() += 1;
        Ok(Self(id))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = open.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                open.remove(&self.0);
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    workspace: WorkspaceId,
    after: Option<Sequence>,
}

#[derive(Deserialize)]
struct Position {
    workspaceid: WorkspaceId,
    sequence: Sequence,
    #[serde(default, rename = "type")]
    kind: String,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Notice {
    Live,
    Changed(Sequence),
    /// Only the progress of runs moved. No list or state changed.
    Progress(Sequence),
    Capacity,
    Gap(Option<Sequence>),
    Refused,
    Retry(Option<Duration>),
}

impl Query {
    fn advance(&mut self, data: &str) -> Option<Notice> {
        let Ok(position) = serde_json::from_str::<Position>(data) else {
            return Some(Notice::Gap(self.after));
        };
        if self.workspace != position.workspaceid {
            return Some(Notice::Gap(self.after));
        }
        let next = position.sequence;
        if self.after.is_some_and(|last| next <= last) {
            return None;
        }
        let previous = self.after.replace(next);
        if previous.is_some_and(|last| next.get() != last.get() + 1) {
            Some(Notice::Gap(Some(next)))
        } else if position.kind == "run.progressed" {
            Some(Notice::Progress(next))
        } else {
            Some(Notice::Changed(next))
        }
    }

    // A chunk is one invalidation. Keep the strongest refresh signal even
    // when later frames advance the cursor normally.
    fn chunk(&mut self, decoder: &mut BoundedEventDecoder, bytes: &[u8]) -> Option<Notice> {
        let start = self.after;
        let mut gap = false;
        let mut changed = false;
        for frame in decoder.push(bytes) {
            match frame.map(|frame| self.advance(&frame.data)) {
                Err(_) | Ok(Some(Notice::Gap(_))) => gap = true,
                Ok(Some(Notice::Changed(_))) => changed = true,
                Ok(_) => {}
            }
        }
        if gap {
            return Some(Notice::Gap(self.after));
        }
        let notice = if changed {
            Notice::Changed
        } else {
            Notice::Progress
        };
        self.after.filter(|&pos| Some(pos) != start).map(notice)
    }

    async fn connect(
        &self,
        state: &AppState,
        person: Person,
    ) -> Result<Option<reqwest::Response>, Error> {
        let call = call(state, "streamEvents", Some(&self.workspace), None)?;
        let request = call
            .request
            .query(&EventQuery {
                after: self.after,
                ..Default::default()
            })
            .header(header::ACCEPT, "text/event-stream")
            .header(header::AUTHORIZATION, person.bearer(state).await?);
        let response = timeout(Duration::from_secs(10), request.send())
            .await
            .map_err(|_| Error::Unavailable)?
            .map_err(|_| Error::Unavailable)?;
        if response.status() == StatusCode::GONE && self.after.is_some() {
            return Ok(None);
        }
        if response.status().as_u16() != call.success {
            let status = response.status();
            if (status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error())
                && let Some(delay) = crate::services::pool_failover::parse_retry_after(
                    response.headers(),
                    chrono::Utc::now(),
                )
            {
                return Err(if status == StatusCode::TOO_MANY_REQUESTS {
                    Error::RetryAfter(status, "busy", delay)
                } else {
                    Error::RetryAfter(StatusCode::SERVICE_UNAVAILABLE, "unavailable", delay)
                });
            }
            return Err(Error::status(status));
        }
        if !response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.split(';').next() == Some("text/event-stream"))
        {
            return Err(Error::Unavailable);
        }
        Ok(Some(response))
    }
}

pub(crate) async fn subscribe(
    state: AppState,
    person: Person,
    query: Query,
) -> Result<mpsc::Receiver<Notice>, Error> {
    start(state, person, query, RECHECK, RENEW).await
}

async fn start(
    state: AppState,
    person: Person,
    mut query: Query,
    check: Duration,
    renew: Duration,
) -> Result<mpsc::Receiver<Notice>, Error> {
    person.admit(&state).await?;
    let slot = Slot::claim(person.user)?;
    let mut capacity = state.guild.as_ref().map(|c| c.capacity.subscribe());
    let first_check = Instant::now() + check;
    let mut requested = Instant::now();
    let first = tokio::select! {
        biased;
        () = state.shutdown.intake_stopped() => return Err(Error::Unavailable),
        result = query.connect(&state, person) => result?,
    };
    let (sender, receiver) = mpsc::channel(16);
    let subscription = state.shutdown.subscription();
    tokio::spawn(async move {
        let _slot = slot;
        let _subscription = subscription;
        let run = async {
            let mut current = first;
            let mut reconnect = guild_client::Reconnect::default();
            while !sender.is_closed() {
                if let Some(mut response) = current {
                    sender
                        .try_send(Notice::Live)
                        .map_err(|_| Error::Unavailable)?;
                    let mut decoder = BoundedEventDecoder::with_max_bytes(4 << 20);
                    let renewal = Instant::now() + renew;
                    let mut silent_at = Instant::now() + SILENCE;
                    loop {
                        tokio::select! {
                            biased;
                            () = sleep_until(renewal.min(silent_at)) => break,
                            hint = async {
                                match &mut capacity {
                                    Some(rx)=>rx.recv().await,
                                    None=>std::future::pending().await,
                                }
                            } => {
                                use tokio::sync::broadcast::error::RecvError;
                                match hint {
                                    Ok(ws) if ws!=query.workspace.as_str()=>{},
                                    Err(RecvError::Closed)=>capacity=None,
                                    _=>sender.try_send(Notice::Capacity).map_err(|_|Error::Unavailable)?,
                                }
                            }
                            chunk = response.chunk() => {
                                let Ok(Some(bytes)) = chunk else { break };
                                if bytes.is_empty() { continue; }
                                silent_at = Instant::now() + SILENCE;
                                if let Some(change) = query.chunk(&mut decoder, &bytes) {
                                    // Bound backpressure from a slow tab, even across chunks.
                                    timeout(check, sender.send(change)).await
                                        .map_err(|_| Error::Unavailable)?
                                        .map_err(|_| Error::Unavailable)?;
                                }
                            }
                        }
                    }
                    drop(response);
                } else {
                    query.after = None;
                    sender
                        .try_send(Notice::Gap(None))
                        .map_err(|_| Error::Unavailable)?;
                }
                // A normal EOF is not a failed handshake. Count time from the
                // previous request, including when recovering a lost position.
                let delay = reconnect.ended(requested.elapsed());
                if !delay.is_zero() {
                    sleep(delay).await;
                }
                requested = Instant::now();
                current = query.connect(&state, person).await?;
            }
            Ok::<(), Error>(())
        };
        // Renewal and handshake delays must never move the authority deadline.
        let verify = async {
            let mut next = first_check;
            loop {
                sleep_until(next).await;
                next = Instant::now() + check;
                person.revalidate(&state).await.map_err(Error::from)?;
            }
        };
        let result = tokio::select! {
            biased;
            () = sender.closed() => return,
            () = state.shutdown.intake_stopped() => return,
            result = verify => result,
            result = run => result,
        };
        let notice = match result {
            Err(Error::Refused | Error::Missing) => Notice::Refused,
            Err(Error::RetryAfter(_, _, after)) => Notice::Retry(Some(after)),
            _ => Notice::Retry(None),
        };
        let _ = sender.try_send(notice);
    });
    Ok(receiver)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{WS, fixture};
    use super::*;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, query_param},
    };

    fn query() -> Query {
        Query {
            workspace: WS.to_string().try_into().unwrap(),
            after: Sequence::new(4),
        }
    }

    #[test]
    fn detects_gaps_and_deduplicates_resume_and_releases_slots() {
        let user = Uuid::new_v4();
        let slots: Vec<_> = (0..PER_PERSON)
            .map(|_| Slot::claim(user).unwrap())
            .collect();
        assert!(matches!(
            Slot::claim(user),
            Err(Error::Reason(StatusCode::TOO_MANY_REQUESTS, "stream_limit"))
        ));
        drop(slots);
        assert!(Slot::claim(user).is_ok());
        let mut q = query();
        let message = |n: u64| format!(r#"{{"workspaceid":"{WS}","sequence":"{n:019}"}}"#);
        assert_eq!(q.advance(&message(4)), None);
        assert_eq!(
            q.advance(&message(5)),
            Some(Notice::Changed(Sequence::new(5).unwrap()))
        );
        assert_eq!(q.advance(&message(8)), Some(Notice::Gap(Sequence::new(8))));
        assert_eq!(q.advance("bad"), Some(Notice::Gap(Sequence::new(8))));
    }

    #[test]
    fn progress_alone_is_not_a_change_and_never_hides_one() {
        let event = |n: u64, kind: &str| {
            format!(
                "data: {{\"workspaceid\":\"{WS}\",\"sequence\":\"{n:019}\",\"type\":\"{kind}\"}}\n\n"
            )
        };
        let mut decoder = BoundedEventDecoder::with_max_bytes(4 << 20);
        let mut q = query();
        let mut read = |text: String| q.chunk(&mut decoder, text.as_bytes());
        let progress = "run.progressed";
        assert_eq!(
            read(event(5, progress) + &event(6, progress)),
            Sequence::new(6).map(Notice::Progress)
        );
        assert_eq!(
            read(event(7, "run.succeeded") + &event(8, progress)),
            Sequence::new(8).map(Notice::Changed)
        );
        assert_eq!(read(event(8, progress)), None);
        assert_eq!(
            read(event(10, progress)),
            Some(Notice::Gap(Sequence::new(10)))
        );
    }

    #[test]
    fn event_burst_advances_once_and_preserves_an_early_gap() {
        for first in [5, 6] {
            let events: String = (first..106)
                .map(|n| format!("data: {{\"workspaceid\":\"{WS}\",\"sequence\":\"{n:019}\"}}\n\n"))
                .collect();
            let mut decoder = BoundedEventDecoder::with_max_bytes(4 << 20);
            let mut q = query();
            let last = Sequence::new(105).unwrap();
            let expected = if first == 5 {
                Notice::Changed(last)
            } else {
                Notice::Gap(Some(last))
            };
            assert_eq!(q.chunk(&mut decoder, events.as_bytes()), Some(expected));
            assert_eq!(q.after, Some(last));
            assert_eq!(q.chunk(&mut decoder, events.as_bytes()), None);
        }
    }

    #[tokio::test]
    async fn renews_in_memory_resumes_position_and_stops_on_session_loss() {
        let server = MockServer::start().await;
        let (state, auth) = fixture(&server.uri()).await;
        let person = Person::authenticated(&auth).unwrap();
        let event = format!(
            "data: {{\"workspaceid\":\"{WS}\",\"sequence\":\"0000000000000000005\",\"text\":\"private\"}}\n\n"
        );
        for n in [4, 5] {
            Mock::given(method("GET"))
                .and(query_param("after", format!("{n:019}")))
                .respond_with(
                    ResponseTemplate::new(200).set_body_raw(event.clone(), "text/event-stream"),
                )
                .mount(&server)
                .await;
        }
        let mut rx = subscribe(state.clone(), person, query()).await.unwrap();
        assert_eq!(rx.recv().await, Some(Notice::Live));
        assert_eq!(
            rx.recv().await,
            Some(Notice::Changed(Sequence::new(5).unwrap()))
        );
        assert_eq!(
            timeout(Duration::from_secs(8), rx.recv()).await.unwrap(),
            Some(Notice::Live)
        );
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].headers["authorization"] != requests[1].headers["authorization"]);
        state
            .db
            .collection::<bson::Document>(crate::models::session::COLLECTION_NAME)
            .update_one(
                bson::doc! {"_id": person.sid.to_string()},
                bson::doc! {"$set":{"revoked":true}},
            )
            .await
            .unwrap();
        assert_eq!(
            timeout(Duration::from_secs(8), rx.recv()).await.unwrap(),
            Some(Notice::Refused)
        );
        assert_eq!(rx.recv().await, None);
    }

    #[tokio::test]
    async fn removed_workspace_member_is_refused_on_upstream_reconnect() {
        let server = MockServer::start().await;
        let (state, auth) = fixture(&server.uri()).await;
        let member = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        Mock::given(method("GET"))
            .respond_with(move |_: &wiremock::Request| {
                if member.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    ResponseTemplate::new(200).insert_header("content-type", "text/event-stream")
                } else {
                    ResponseTemplate::new(403)
                }
            })
            .mount(&server)
            .await;
        let mut rx = subscribe(state, Person::authenticated(&auth).unwrap(), query())
            .await
            .unwrap();
        assert_eq!(rx.recv().await, Some(Notice::Live));
        assert_eq!(
            timeout(Duration::from_secs(8), rx.recv()).await.unwrap(),
            Some(Notice::Refused)
        );
        assert_eq!(rx.recv().await, None);
    }

    #[tokio::test]
    async fn handshake_and_live_renewal_respect_retry_after() {
        let server = MockServer::start().await;
        let (state, auth) = fixture(&server.uri()).await;
        let person = Person::authenticated(&auth).unwrap();
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_raw("", "text/event-stream"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(503).insert_header("Retry-After", "42"))
            .mount(&server)
            .await;
        let mut rx = subscribe(state.clone(), person, query()).await.unwrap();
        assert_eq!(rx.recv().await, Some(Notice::Live));
        assert_eq!(
            rx.recv().await,
            Some(Notice::Retry(Some(Duration::from_secs(42))))
        );
        let response = crate::handlers::assistant_workspaces::events(
            axum::extract::State(state),
            auth,
            Ok(axum::extract::Query(query())),
        )
        .await;
        assert_eq!(response.status(), 503);
        assert_eq!(response.headers()["retry-after"], "42");
    }

    #[tokio::test]
    async fn drain_returns_unavailable_for_stream_reconnect() {
        use axum::{extract::State, http::StatusCode};

        let server = MockServer::start().await;
        let (state, auth) = fixture(&server.uri()).await;
        let shutdown = state.shutdown.clone();
        Mock::given(method("GET"))
            .respond_with(move |_: &wiremock::Request| {
                shutdown.begin_drain();
                ResponseTemplate::new(403).set_delay(Duration::from_secs(5))
            })
            .mount(&server)
            .await;
        // Drain interrupts the first handshake. The next attempt reaches
        // the same replica after intake has already closed.
        for _ in 0..2 {
            let response = crate::handlers::assistant_workspaces::events(
                State(state.clone()),
                auth.clone(),
                Ok(axum::extract::Query(query())),
            )
            .await;
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(state.shutdown.counts().subscriptions, 0);
        }
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn drain_and_loss_of_authority_close_an_idle_stream() {
        use axum::{
            Router,
            response::{Sse, sse::Event},
            routing::get,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(get(|| async {
            Sse::new(futures::stream::pending::<
                Result<Event, std::convert::Infallible>,
            >())
        }));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for loss in [
            "flag",
            "membership",
            "session",
            "person",
            "erasure",
            "drain",
        ] {
            use crate::{
                models::{org_membership, user},
                services::feature_flag_service as flags,
            };
            let (state, auth) = fixture(&base).await;
            let owner = auth.user_id.to_string();
            let memberships = state
                .db
                .collection::<bson::Document>(org_membership::COLLECTION_NAME);
            if loss == "membership" {
                // Workspaces follows Guild here. Losing the granting role
                // must be noticed even with the same session and flags.
                crate::services::security_readiness_service::ready_test_replica(&state.db).await;
                let org = Uuid::new_v4().to_string();
                state
                    .db
                    .collection(user::COLLECTION_NAME)
                    .insert_one(crate::test_utils::test_user(&org, user::UserType::Org))
                    .await
                    .unwrap();
                memberships
                    .insert_one(bson::doc! {
                        "_id":Uuid::new_v4().to_string(),"member_user_id":&owner,"org_user_id":&org,
                        "role":"admin","created_at":bson::DateTime::now(),"revoked_at":null
                    })
                    .await
                    .unwrap();
                flags::clear_platform_override(
                    &state.db,
                    flags::WORKSPACES_FLAG_KEY,
                    &flags::FlagTarget::User(owner.clone()),
                )
                .await
                .unwrap();
                flags::set_platform_org_override(
                    &state.db,
                    &org,
                    flags::ASSISTANT_GUILD_FLAG_KEY,
                    true,
                    &owner,
                )
                .await
                .unwrap();
            }
            let mut rx = start(
                state.clone(),
                Person::authenticated(&auth).unwrap(),
                query(),
                Duration::from_millis(100),
                RENEW,
            )
            .await
            .unwrap();
            assert_eq!(rx.recv().await, Some(Notice::Live));
            assert_eq!(state.shutdown.counts().subscriptions, 1);
            if loss == "drain" {
                state.shutdown.begin_drain();
            } else {
                let people = state
                    .db
                    .collection::<bson::Document>(crate::models::user::COLLECTION_NAME);
                let id = bson::doc! {"_id":auth.user_id.to_string()};
                match loss {
                    "flag" => super::super::tests::flag(&state, &auth, false).await,
                    "membership" => {
                        memberships
                            .update_one(
                                bson::doc! {"member_user_id":&owner},
                                bson::doc! {"$currentDate":{"revoked_at":true}},
                            )
                            .await
                            .unwrap();
                    }
                    "session" => {
                        state
                            .db
                            .collection::<bson::Document>(crate::models::session::COLLECTION_NAME)
                            .update_one(
                                bson::doc! {"_id":auth.session_id.unwrap().to_string()},
                                bson::doc! {"$set":{"revoked":true}},
                            )
                            .await
                            .unwrap();
                    }
                    "person" => {
                        people.delete_one(id).await.unwrap();
                    }
                    "erasure" => {
                        people
                            .update_one(id, bson::doc! {"$set":{"platform_personal_deleting":true}})
                            .await
                            .unwrap();
                    }
                    _ => unreachable!(),
                }
                assert_eq!(
                    timeout(Duration::from_secs(8), rx.recv()).await.unwrap(),
                    Some(Notice::Refused)
                );
            }
            if loss == "membership" {
                crate::services::security_readiness_service::stop_test_replica(&state.db).await;
            }
            assert_eq!(
                timeout(Duration::from_secs(2), rx.recv()).await.unwrap(),
                None
            );
            timeout(
                Duration::from_secs(2),
                state.shutdown.subscriptions_finished(),
            )
            .await
            .unwrap();
        }
        task.abort();
        let _ = task.await;
    }
}
