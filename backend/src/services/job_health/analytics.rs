//! Fixed-cardinality pipeline observations, independent of exported properties.
use std::{
    fmt::Write,
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
};

#[derive(Clone, Copy)]
pub(crate) enum Stream {
    Pageview,
    Custom,
}

#[derive(Clone, Copy)]
pub(crate) enum Stage {
    EligiblePreference,
    Offer,
    Received,
    Rejected,
    AdmissionDenied,
    AdmissionDropped,
    Queued,
    DispatchDropped,
    Dispatch,
    Accepted,
    HttpFailed,
    TransportUncertain,
    SettlementUncertain,
}

impl Stage {
    const ALL: [Self; 13] = [
        Self::EligiblePreference,
        Self::Offer,
        Self::Received,
        Self::Rejected,
        Self::AdmissionDenied,
        Self::AdmissionDropped,
        Self::Queued,
        Self::DispatchDropped,
        Self::Dispatch,
        Self::Accepted,
        Self::HttpFailed,
        Self::TransportUncertain,
        Self::SettlementUncertain,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::EligiblePreference => "eligible_preference",
            Self::Offer => "offer",
            Self::Received => "received",
            Self::Rejected => "rejected",
            Self::AdmissionDenied => "admission_denied",
            Self::AdmissionDropped => "admission_dropped",
            Self::Queued => "queued",
            Self::DispatchDropped => "dispatch_dropped",
            Self::Dispatch => "dispatch",
            Self::Accepted => "accepted",
            Self::HttpFailed => "http_failed",
            Self::TransportUncertain => "transport_uncertain",
            Self::SettlementUncertain => "settlement_uncertain",
        }
    }
}

#[derive(Default)]
pub(crate) struct Analytics {
    enabled: AtomicBool,
    counts: [[AtomicU64; Stage::ALL.len()]; 2],
}

impl Analytics {
    pub(crate) fn enable(&self) {
        self.enabled.store(true, Relaxed);
    }

    pub(crate) fn record(&self, stream: Stream, stage: Stage) {
        self.counts[stream as usize][stage as usize].fetch_add(1, Relaxed);
    }

    pub(super) fn render(&self, text: &mut String) {
        writeln!(text, "# HELP nyxid_analytics_enabled Whether this replica initialized its optional analytics relay.\n# TYPE nyxid_analytics_enabled gauge\nnyxid_analytics_enabled {}", u8::from(self.enabled.load(Relaxed))).unwrap();
        writeln!(text, "# HELP nyxid_analytics_pipeline_total Analytics flow observations; stages are not additive.\n# TYPE nyxid_analytics_pipeline_total counter").unwrap();
        for (stream, label) in [(Stream::Pageview, "pageview"), (Stream::Custom, "custom")] {
            for stage in Stage::ALL {
                if matches!(stream, Stream::Custom)
                    && matches!(stage, Stage::Offer | Stage::EligiblePreference)
                {
                    continue;
                }
                let value = self.counts[stream as usize][stage as usize].load(Relaxed);
                writeln!(
                    text,
                    "nyxid_analytics_pipeline_total{{stream=\"{label}\",stage=\"{}\"}} {value}",
                    stage.label()
                )
                .unwrap();
            }
        }
    }
}
