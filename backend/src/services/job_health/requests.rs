//! Per-process HTTP series. Only first admission of a label pair can grow the registry.
use super::{
    histogram::Histogram,
    product::{Milestone, Operation, Operations},
};
use axum::http::{Method, StatusCode};
use std::{
    cell::Cell,
    collections::BTreeMap,
    fmt::Write,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};

// Record one disjoint bin per response. Only the scrape builds cumulative buckets.
const HEADER_BOUNDS_MS: [u64; 14] = [
    5, 10, 25, 50, 100, 200, 300, 500, 1_000, 2_000, 5_000, 10_000, 30_000, 60_000,
];
const HEADER_HISTOGRAM: &str = "nyxid_http_response_header_seconds";
fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

#[derive(Default)]
pub(crate) struct Discovery {
    counters: std::sync::Mutex<BTreeMap<(&'static str, String), u64>>,
    logs: crate::config::domain_aliases::LogWindow,
}

impl Discovery {
    pub(crate) fn record(&self, document: &'static str, origin: &str, agent: &str) {
        *self
            .counters
            .lock()
            .unwrap()
            .entry((document, origin.to_owned()))
            .or_default() += 1;
        let agent: String = agent
            .chars()
            .take(120)
            .filter(|c| !c.is_control())
            .collect();
        if self.logs.admit(origin, &agent, 600) {
            tracing::info!(document, origin, user_agent = %agent, "OIDC discovery");
        }
    }

    pub(super) fn render(&self, text: &mut String) {
        let name = "nyxid_oidc_discovery_requests_total";
        writeln!(
            text,
            "# HELP {name} Discovery responses by configured API origin."
        )
        .unwrap();
        writeln!(text, "# TYPE {name} counter").unwrap();
        for ((document, origin), count) in self.counters.lock().unwrap().iter() {
            writeln!(
                text,
                r#"{name}{{document="{document}",origin="{}"}} {count}"#,
                escape(origin)
            )
            .unwrap();
        }
    }
}

const MAX_SERIES: usize = 1_000;
const EXACT_SERIES: usize = 900;
const OTHER: &str = "_other";
pub(crate) const LARGE_BODY_BYTES: u64 = 1 << 20;

#[derive(Default)]
pub(crate) struct Requests {
    series: RwLock<Series>,
    operations: Arc<Operations>,
}

#[derive(Default)]
struct Series {
    routes: BTreeMap<Box<str>, BTreeMap<Box<str>, Arc<Counters>>>,
    count: usize,
}

impl Series {
    fn get(&self, route: &str, service: &str) -> Option<&Arc<Counters>> {
        self.routes.get(route)?.get(service)
    }

    fn labels<'a>(&self, route: &'a str, service: &'a str) -> (&'a str, &'a str) {
        if self.count < EXACT_SERIES || self.get(route, service).is_some() {
            (route, service)
        } else if self.count < MAX_SERIES - 1 || self.get(route, OTHER).is_some() {
            (route, OTHER)
        } else {
            (OTHER, OTHER)
        }
    }
}

impl Requests {
    fn counters(&self, route: &str, service: &str) -> Arc<Counters> {
        {
            let series = self.series.read().unwrap();
            let (route, service) = series.labels(route, service);
            if let Some(counters) = series.get(route, service) {
                return counters.clone();
            }
        }

        let mut series = self.series.write().unwrap();
        let (route, service) = series.labels(route, service);
        if let Some(counters) = series.get(route, service) {
            return counters.clone();
        }

        let counters = Arc::new(Counters {
            labels: format!(r#"route="{}",service="{}""#, escape(route), escape(service)),
            ..Default::default()
        });
        series
            .routes
            .entry(route.into())
            .or_default()
            .insert(service.into(), counters.clone());
        series.count += 1;
        counters
    }

    pub(crate) fn admit(&self, route: &str, service: &str, method: &Method) -> InFlight {
        let counters = self.counters(route, service);
        counters.requests_total.fetch_add(1, Relaxed);
        counters.requests_in_flight.fetch_add(1, Relaxed);
        InFlight {
            counters,
            operation: Operation::for_route(route, method),
            operations: self.operations.clone(),
            bytes: Cell::new(0),
        }
    }

    pub(crate) fn record_milestone(&self, milestone: Milestone) {
        self.operations.milestone(milestone);
    }

    #[cfg(test)]
    pub(crate) fn milestone_count(&self, milestone: Milestone) -> u64 {
        self.operations.milestone_count(milestone)
    }

    pub(crate) fn render(&self, text: &mut String) {
        self.operations.render(text);
        let series: Vec<_> = self
            .series
            .read()
            .unwrap()
            .routes
            .values()
            .flat_map(|services| services.values().cloned())
            .collect();
        for (name, kind, help, field) in FAMILIES {
            writeln!(
                text,
                "# HELP nyxid_http_{name} {help}\n# TYPE nyxid_http_{name} {kind}"
            )
            .unwrap();
            for counters in &series {
                writeln!(
                    text,
                    "nyxid_http_{name}{{{}}} {}",
                    counters.labels,
                    field(counters).load(Relaxed)
                )
                .unwrap();
            }
        }
        writeln!(text, "# HELP {HEADER_HISTOGRAM} Seconds from admission to response headers.\n# TYPE {HEADER_HISTOGRAM} histogram").unwrap();
        for counters in &series {
            counters
                .headers
                .render(text, HEADER_HISTOGRAM, &counters.labels, &HEADER_BOUNDS_MS);
        }
    }
}

#[derive(Default)]
struct Counters {
    labels: String,
    requests_in_flight: AtomicU64,
    body_bytes_in_flight: AtomicU64,
    body_bytes_total: AtomicU64,
    large_bodies_total: AtomicU64,
    requests_total: AtomicU64,
    responses_total: AtomicU64,
    client_errors_total: AtomicU64,
    too_many_requests_total: AtomicU64,
    server_errors_total: AtomicU64,
    headers: Histogram<{ HEADER_BOUNDS_MS.len() }>,
}

type Family = (
    &'static str,
    &'static str,
    &'static str,
    fn(&Counters) -> &AtomicU64,
);
const FAMILIES: [Family; 10] = [
    (
        "requests_in_flight",
        "gauge",
        "Admitted requests with an unfinished response.",
        |c| &c.requests_in_flight,
    ),
    (
        "request_body_bytes_in_flight",
        "gauge",
        "Request-body bytes read by the shared reader for unfinished requests.",
        |c| &c.body_bytes_in_flight,
    ),
    (
        "request_body_bytes_total",
        "counter",
        "Request-body bytes read by the shared reader.",
        |c| &c.body_bytes_total,
    ),
    (
        "large_request_bodies_total",
        "counter",
        "Bodies reaching one MiB in the shared reader.",
        |c| &c.large_bodies_total,
    ),
    ("requests_total", "counter", "Requests admitted.", |c| {
        &c.requests_total
    }),
    (
        "responses_total",
        "counter",
        "Responses with headers ready, including streams.",
        |c| &c.responses_total,
    ),
    (
        "client_errors_total",
        "counter",
        "Responses with HTTP 4xx status, including 429.",
        |c| &c.client_errors_total,
    ),
    (
        "too_many_requests_total",
        "counter",
        "Responses with HTTP 429 status.",
        |c| &c.too_many_requests_total,
    ),
    (
        "server_errors_total",
        "counter",
        "Responses with HTTP 5xx status.",
        |c| &c.server_errors_total,
    ),
    (
        "response_header_microseconds_total",
        "counter",
        "Cumulative microseconds from admission to response headers.",
        |c| &c.headers.sum,
    ),
];

pub(crate) struct InFlight {
    counters: Arc<Counters>,
    operation: Option<Operation>,
    operations: Arc<Operations>,
    bytes: Cell<u64>,
}

tokio::task_local! {
    // The reader also accepts bodies whose handlers have already split off the request parts.
    pub(crate) static CURRENT: InFlight;
}

impl InFlight {
    pub(crate) fn response(&self, elapsed: Duration, status: StatusCode) {
        self.counters.responses_total.fetch_add(1, Relaxed);
        if let Some(operation) = self.operation {
            self.operations.response(operation, status);
        }
        if status.is_client_error() {
            self.counters.client_errors_total.fetch_add(1, Relaxed);
            if status == StatusCode::TOO_MANY_REQUESTS {
                self.counters.too_many_requests_total.fetch_add(1, Relaxed);
            }
        } else if status.is_server_error() {
            self.counters.server_errors_total.fetch_add(1, Relaxed);
        }
        self.counters.headers.observe(&HEADER_BOUNDS_MS, elapsed);
    }

    pub(crate) fn read(&self, bytes: u64, crossed_large_threshold: bool) {
        self.bytes.set(self.bytes.get() + bytes);
        self.counters.body_bytes_in_flight.fetch_add(bytes, Relaxed);
        self.counters.body_bytes_total.fetch_add(bytes, Relaxed);
        if crossed_large_threshold {
            self.counters.large_bodies_total.fetch_add(1, Relaxed);
        }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.counters
            .body_bytes_in_flight
            .fetch_sub(self.bytes.get(), Relaxed);
        self.counters.requests_in_flight.fetch_sub(1, Relaxed);
    }
}
