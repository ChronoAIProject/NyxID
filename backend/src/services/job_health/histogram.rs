//! A single disjoint bin per observation. Build cumulative buckets only at scrape time.
use std::{
    fmt::Write,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Duration,
};

pub(super) struct Histogram<const N: usize> {
    bins: [AtomicU64; N],
    overflow: AtomicU64,
    pub(super) micros: AtomicU64,
}

impl<const N: usize> Default for Histogram<N> {
    fn default() -> Self {
        Self {
            bins: [const { AtomicU64::new(0) }; N],
            overflow: AtomicU64::new(0),
            micros: AtomicU64::new(0),
        }
    }
}

impl<const N: usize> Histogram<N> {
    pub(super) fn observe(&self, bounds_ms: &[u64; N], elapsed: Duration) {
        let bin = bounds_ms.partition_point(|&ms| elapsed > Duration::from_millis(ms));
        self.bins
            .get(bin)
            .unwrap_or(&self.overflow)
            .fetch_add(1, Relaxed);
        self.micros.fetch_add(elapsed.as_micros() as u64, Relaxed);
    }

    pub(super) fn render(&self, text: &mut String, name: &str, labels: &str, bounds_ms: &[u64; N]) {
        let mut count = 0;
        for (ms, bin) in bounds_ms.iter().zip(&self.bins) {
            count += bin.load(Relaxed);
            let seconds = *ms as f64 / 1000.0;
            writeln!(text, r#"{name}_bucket{{{labels},le="{seconds}"}} {count}"#).unwrap();
        }
        // Derive +Inf and _count from the same scan even when new observations arrive.
        count += self.overflow.load(Relaxed);
        let sum = self.micros.load(Relaxed) as f64 / 1_000_000.0;
        writeln!(text, r#"{name}_bucket{{{labels},le="+Inf"}} {count}"#).unwrap();
        writeln!(text, "{name}_sum{{{labels}}} {sum}").unwrap();
        writeln!(text, "{name}_count{{{labels}}} {count}").unwrap();
    }
}
