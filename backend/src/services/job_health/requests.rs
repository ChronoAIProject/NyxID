//! Per-process HTTP series. Only first admission of a label pair can grow the registry.
use axum::http::StatusCode;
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

const MAX_SERIES: usize = 1_000;
const EXACT_SERIES: usize = 900;
const OTHER: &str = "_other";
pub(crate) const LARGE_BODY_BYTES: u64 = 1 << 20;

#[derive(Default)]
pub(crate) struct Requests(RwLock<Series>);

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
            let series = self.0.read().unwrap();
            let (route, service) = series.labels(route, service);
            if let Some(counters) = series.get(route, service) {
                return counters.clone();
            }
        }

        let mut series = self.0.write().unwrap();
        let (route, service) = series.labels(route, service);
        if let Some(counters) = series.get(route, service) {
            return counters.clone();
        }
        let escape = |s: &str| {
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n")
        };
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

    pub(crate) fn admit(&self, route: &str, service: &str) -> InFlight {
        let counters = self.counters(route, service);
        counters.requests_total.fetch_add(1, Relaxed);
        counters.requests_in_flight.fetch_add(1, Relaxed);
        InFlight {
            counters,
            bytes: Cell::new(0),
        }
    }

    pub(crate) fn render(&self, text: &mut String) {
        let series: Vec<_> = self
            .0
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
            counters.render_header_histogram(text);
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
    header_bins: [AtomicU64; HEADER_BOUNDS_MS.len() + 1],
    response_header_microseconds_total: AtomicU64,
}

impl Counters {
    fn render_header_histogram(&self, text: &mut String) {
        let labels = &self.labels;
        let mut count = 0;
        for (ms, bin) in HEADER_BOUNDS_MS.iter().zip(&self.header_bins) {
            count += bin.load(Relaxed);
            let seconds = *ms as f64 / 1000.0;
            writeln!(
                text,
                r#"{HEADER_HISTOGRAM}_bucket{{{labels},le="{seconds}"}} {count}"#
            )
            .unwrap();
        }
        // Derive +Inf and _count from the same scan even when new responses arrive.
        count += self.header_bins[HEADER_BOUNDS_MS.len()].load(Relaxed);
        let sum = self.response_header_microseconds_total.load(Relaxed) as f64 / 1_000_000.0;
        writeln!(
            text,
            r#"{HEADER_HISTOGRAM}_bucket{{{labels},le="+Inf"}} {count}"#
        )
        .unwrap();
        writeln!(text, "{HEADER_HISTOGRAM}_sum{{{labels}}} {sum}").unwrap();
        writeln!(text, "{HEADER_HISTOGRAM}_count{{{labels}}} {count}").unwrap();
    }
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
        |c| &c.response_header_microseconds_total,
    ),
];

pub(crate) struct InFlight {
    counters: Arc<Counters>,
    bytes: Cell<u64>,
}

tokio::task_local! {
    // The reader also accepts bodies whose handlers have already split off the request parts.
    pub(crate) static CURRENT: InFlight;
}

impl InFlight {
    pub(crate) fn response(&self, elapsed: Duration, status: StatusCode) {
        self.counters.responses_total.fetch_add(1, Relaxed);
        if status.is_client_error() {
            self.counters.client_errors_total.fetch_add(1, Relaxed);
            if status == StatusCode::TOO_MANY_REQUESTS {
                self.counters.too_many_requests_total.fetch_add(1, Relaxed);
            }
        } else if status.is_server_error() {
            self.counters.server_errors_total.fetch_add(1, Relaxed);
        }
        let bin = HEADER_BOUNDS_MS.partition_point(|&ms| elapsed > Duration::from_millis(ms));
        self.counters.header_bins[bin].fetch_add(1, Relaxed);
        self.counters
            .response_header_microseconds_total
            .fetch_add(elapsed.as_micros() as u64, Relaxed);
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
