//! Per-exchange detail. Allocate only for candidate assistant model calls.
//! Publish with the existing successful direct SSE milestone.
use super::{Jobs, PHASES, mongo};
use std::time::Duration;
use tokio::time::Instant;

#[derive(Default)]
struct Sample {
    elapsed: Option<Duration>,
    db: mongo::Usage,
}

impl Sample {
    fn add(&mut self, elapsed: Duration, start: mongo::Usage) {
        *self.elapsed.get_or_insert(Duration::ZERO) += elapsed;
        self.db.add(start.since());
    }
}

macro_rules! details {
    ($($variant:ident => $name:ident),+ $(,)?) => {
        #[derive(Default)]
        pub(super) struct Details {
            $( $name: Sample, )+
            model_route: Sample,
            send: SendTimes,
            send_db: mongo::Usage,
            validation_db: mongo::Usage,
            permit_db: mongo::Usage,
        }

        #[derive(Clone, Copy)]
        pub(crate) enum Admission { $( $variant, )+ }

        impl Admission {
            pub(crate) fn start(self) -> Option<Timer> {
                active().then(|| Timer(self, Instant::now(), mongo::Usage::current()))
            }

            pub(crate) async fn measure<F: Future>(self, future: F) -> F::Output {
                let _timer = self.start();
                future.await
            }
        }

        pub(crate) struct Timer(Admission, Instant, mongo::Usage);

        impl Drop for Timer {
            fn drop(&mut self) {
                update(|d| {
                    let sample = match self.0 { $(Admission::$variant => &mut d.$name,)+ };
                    sample.add(self.1.elapsed(), self.2);
                });
            }
        }

        impl Details {
            fn publish(&self, jobs: &Jobs, total: Duration) {
                $(
                    if let Some(t) = self.$name.elapsed {
                        jobs.assistant.$name.observe(t);
                        jobs.mongodb.phases.$name.observe(self.$name.db);
                    }
                )+
                let m = &jobs.assistant;
                let db = &jobs.mongodb.phases;
                if let Some(elapsed) = self.model_route.elapsed {
                    m.model_route.observe(elapsed);
                    db.model_route.observe(self.model_route.db);
                }
                db.model_headers.observe(self.send_db.since());
                if self.send.validation.is_some() {
                    db.model_final_revalidate.observe(self.validation_db);
                }
                if self.send.permit.is_some() {
                    db.model_dispatch_permit.observe(self.permit_db);
                }
                let mut other = total;
                for (time, timer) in [
                    (self.send.validation, &m.model_final_revalidate),
                    (self.send.permit, &m.model_dispatch_permit),
                    (self.send.http, &m.model_http_headers),
                ] {
                    if let Some(t) = time {
                        timer.observe(t);
                        other = other.saturating_sub(t);
                    }
                }
                // A cached response has no transport sample.
                if self.send.http.is_some() {
                    m.model_send_other.observe(other);
                }
            }
        }
    };
}

details! {
    RequestPrepare => model_request_prepare,
    Approval => model_approval,
    Identity => model_identity,
    DispatchPrepare => model_dispatch_prepare,
    MarkForwarded => model_mark_forwarded,
    Rollout => billing_rollout,
    Wallet => billing_wallet,
    Meter => billing_meter,
    Entitlements => billing_entitlements,
    Rates => billing_rates,
    Period => billing_period,
    Tax => billing_tax,
    WalletWait => billing_wallet_wait,
    FundingPrepare => billing_funding_prepare,
    Retry => billing_retry,
}

#[derive(Default, Clone, Copy)]
pub(crate) struct SendTimes {
    pub(crate) validation: Option<Duration>,
    pub(crate) permit: Option<Duration>,
    pub(crate) http: Option<Duration>,
    pub(crate) attempts: u32,
}

pub(crate) fn begin(candidate: bool) {
    let _ = PHASES.try_with(|p| p.details.replace(candidate.then(Box::default)));
}

/// Resolve the first interval retroactively once the request is classified.
/// Later intervals are measured inline and published at the same SSE gate.
pub(crate) fn resolved(start: std::time::Instant) {
    let _ = PHASES.try_with(|p| {
        if let Some(d) = p.details.borrow_mut().as_deref_mut() {
            d.model_route
                .add(start.elapsed(), p.exchange_db_start.get());
        }
    });
}

fn active() -> bool {
    PHASES
        .try_with(|p| p.details.borrow().is_some())
        .unwrap_or(false)
}

fn update(f: impl FnOnce(&mut Details)) {
    let _ = PHASES.try_with(|p| {
        if let Some(d) = p.details.borrow_mut().as_deref_mut() {
            f(d);
        }
    });
}

pub(crate) fn start_forwarding() {
    update(|d| {
        d.send = SendTimes::default();
        d.send_db = mongo::Usage::current();
        d.validation_db = mongo::Usage::default();
        d.permit_db = mongo::Usage::default();
    });
}

pub(crate) fn send_times() -> Option<SendTimes> {
    PHASES
        .try_with(|p| p.details.borrow().as_ref().map(|d| d.send))
        .ok()
        .flatten()
}

pub(crate) fn publish(jobs: &Jobs, total: Duration) {
    update(|d| d.publish(jobs, total));
}

pub(crate) enum SendPhase {
    Validation,
    Permit,
    Http,
}

impl SendPhase {
    pub(crate) async fn measure<F: Future>(self, future: F) -> F::Output {
        let start = active().then(|| (Instant::now(), mongo::Usage::current()));
        let result = future.await;
        if let Some((start, db)) = start {
            let elapsed = start.elapsed();
            update(|d| {
                let target = match self {
                    Self::Validation => {
                        d.validation_db.add(db.since());
                        &mut d.send.validation
                    }
                    Self::Permit => {
                        d.permit_db.add(db.since());
                        &mut d.send.permit
                    }
                    Self::Http => {
                        d.send.attempts += 1;
                        &mut d.send.http
                    }
                };
                *target.get_or_insert(Duration::ZERO) += elapsed;
            });
        }
        result
    }
}
