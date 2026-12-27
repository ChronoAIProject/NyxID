use std::{fmt, time::Duration};

use http::{StatusCode, header};
use serde::{Deserialize, Serialize};

use super::{
    AgentCredential, DeviceError, Grant, Refusal, Requester,
    reply::{self, Problem},
};
use crate::{
    Error, NoAnswer, NyxId, Secret,
    nyxid::{About, address, read},
    platform::{self, Instant},
};

const DELIVERY: Duration = Duration::from_secs(60);
const SLOW_DOWN: Duration = Duration::from_secs(5);

/// A single private poller. Display the code first, then consume this handle with
/// [Self::wait]. Neither the handle nor the future starts a background poll.
#[must_use]
pub struct Pending<T> {
    nyxid: NyxId,
    started: Instant,
    challenge: Challenge,
    qr: Secret,
    flow: Flow<T>,
}

impl<T> fmt::Debug for Pending<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pending").finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Challenge {
    device_code: Secret,
    user_code: Secret,
    verification_uri: String,
    expires_in: u32,
    interval: u32,
}

#[derive(Serialize)]
struct Poll<'a> {
    device_code: &'a Secret,
}

// Keep each request bound to its poll route and its one successful delivery shape.
struct Flow<T> {
    request: &'static str,
    poll: &'static str,
    prefix: &'static str,
    page: &'static str,
    pending: u32,
    slow_down: u32,
    decode: fn(&[u8]) -> Result<T, DeviceError>,
}

const DEVICE: Flow<Grant> = Flow {
    request: "/api/v1/auth/device/v2/request",
    poll: "/api/v1/auth/device/v2/poll",
    prefix: "nyx_adc2_",
    page: "/login/device",
    pending: 11202,
    slow_down: 11203,
    decode: reply::grant,
};

const AGENT_KEY: Flow<AgentCredential> = Flow {
    request: "/api/v1/auth/agent-key/request",
    poll: "/api/v1/auth/agent-key/poll",
    prefix: "nyx_akl_",
    page: "/login/agent-key",
    pending: 11902,
    slow_down: 11903,
    decode: reply::agent,
};

impl NyxId {
    /// Start a v2 request. The person chooses the grant on NyxID's page.
    pub async fn request_device(
        &self,
        requester: &Requester<'_>,
    ) -> Result<Pending<Grant>, DeviceError> {
        self.start(requester, DEVICE).await
    }

    /// Request a child of an Agent Key. An account session is never accepted.
    pub async fn request_agent_key(
        &self,
        requester: &Requester<'_>,
    ) -> Result<Pending<AgentCredential>, DeviceError> {
        self.start(requester, AGENT_KEY).await
    }

    async fn start<T>(
        &self,
        requester: &Requester<'_>,
        flow: Flow<T>,
    ) -> Result<Pending<T>, DeviceError> {
        let started = Instant::now();
        let challenge: Challenge = self
            .get_json(About::SignIn, self.post(flow.request, requester, None)?)
            .await?;
        let bad = NoAnswer::Status(StatusCode::OK);
        let mut url = address(&challenge.verification_uri).map_err(|_| bad)?;
        let secret = challenge.device_code.expose();
        let code = challenge.user_code.expose();
        // The server chooses the collection by private prefix, even on /v2/poll.
        // Construct the QR from the bare link and human code only.
        if !secret
            .strip_prefix(flow.prefix)
            .is_some_and(|s| !s.is_empty())
            || !url.path().ends_with(flow.page)
            || challenge.verification_uri.contains(secret)
            || challenge.verification_uri.contains(code)
            || !valid_code(code)
            || challenge.interval == 0
            || challenge.expires_in == 0
        {
            return Err(bad.into());
        }
        url.query_pairs_mut().append_pair("user_code", code);
        Ok(Pending {
            nyxid: self.clone(),
            started,
            challenge,
            qr: Secret::new(url.to_string()),
            flow,
        })
    }
}

fn valid_code(code: &str) -> bool {
    let code = code.strip_prefix("2-").unwrap_or(code);
    let Some((a, b)) = code.split_once('-') else {
        return false;
    };
    a.len() == 4
        && b.len() == 4
        && a.bytes()
            .chain(b.bytes())
            .all(|b| b.is_ascii_alphanumeric())
}

impl<T> Pending<T> {
    /// The short code the person must compare. Never log it.
    pub fn user_code(&self) -> &Secret {
        &self.challenge.user_code
    }

    /// The bare approval page. On a terminal, show the code separately.
    pub fn verification_uri(&self) -> &str {
        &self.challenge.verification_uri
    }

    /// Encode locally for a browser-owned QR. Contains the human code.
    pub fn qr_payload(&self) -> &Secret {
        &self.qr
    }

    /// Time left to show the code. Delivery can still finish after this reaches zero.
    pub fn remaining(&self) -> Duration {
        Duration::from_secs(self.challenge.expires_in.into()).saturating_sub(self.started.elapsed())
    }

    /// Wait through pending answers and outages. Drop the future to cancel the timer or
    /// in-flight poll. An approved grant can be collected for 60 seconds after approval.
    pub async fn wait(self) -> Result<T, DeviceError> {
        let lifetime = Duration::from_secs(self.challenge.expires_in.into());
        let mut interval = Duration::from_secs(self.challenge.interval.into());
        let mut delay = interval;
        let poll = Poll {
            device_code: &self.challenge.device_code,
        };
        let left = || (lifetime + DELIVERY).saturating_sub(self.started.elapsed());
        loop {
            platform::sleep(delay.min(left())).await;
            if left().is_zero() {
                return Err(DeviceError::Refused(Refusal::Expired));
            }
            let request = self.nyxid.post(self.flow.poll, &poll, None)?;
            let response = self.nyxid.0.send(About::Poll, request).await;
            delay = interval;
            let response = match response {
                Ok(response) => response,
                // A transport can reject an oversized successful delivery before returning its body.
                Err(Error::Unavailable(NoAnswer::Status(status)))
                    if status.is_success() || status.is_redirection() =>
                {
                    return Err(NoAnswer::Status(status).into());
                }
                Err(_) => continue,
            };
            let status = response.status();
            if status == StatusCode::OK {
                // Delivery counts once, even if the response cannot be read.
                return (self.flow.decode)(response.body());
            }
            let retry = response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .map(Duration::from_secs)
                .unwrap_or_default();
            let problem = read::<Problem>(status, response.body());
            if status == StatusCode::TOO_MANY_REQUESTS {
                if problem.is_ok_and(|p| p.error_code == self.flow.slow_down) {
                    interval = interval.saturating_add(SLOW_DOWN);
                }
                delay = interval.max(retry);
                continue;
            }
            if matches!(status.as_u16(), 408 | 425 | 500..) {
                delay = interval.max(retry);
                continue;
            }
            let problem = problem?;
            if status == StatusCode::BAD_REQUEST && problem.error_code == self.flow.pending {
                if self.remaining().is_zero() {
                    return Err(DeviceError::Refused(Refusal::Expired));
                }
                continue;
            }
            return Err(problem.classify(About::Poll, status));
        }
    }
}
