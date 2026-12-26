//! Per-process HTTP series. Only first admission of a label pair can grow the registry.
use std::{
    cell::Cell,
    collections::BTreeMap,
    fmt::Write,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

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
}

type Family = (
    &'static str,
    &'static str,
    &'static str,
    fn(&Counters) -> &AtomicU64,
);
const FAMILIES: [Family; 5] = [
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
