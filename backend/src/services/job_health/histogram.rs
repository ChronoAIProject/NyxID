//! A single disjoint bin per observation. Build cumulative buckets only at scrape time.
use std::{
    fmt::Write,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Duration,
};

pub(super) struct Histogram<const N: usize> {
    bins: [AtomicU64; N],
    overflow: AtomicU64,
    pub(super) sum: AtomicU64,
}

impl<const N: usize> Default for Histogram<N> {
    fn default() -> Self {
        Self {
            bins: [const { AtomicU64::new(0) }; N],
            overflow: AtomicU64::new(0),
            sum: AtomicU64::new(0),
        }
    }
}

impl<const N: usize> Histogram<N> {
    pub(super) fn observe(&self, bounds_ms: &[u64; N], elapsed: Duration) {
        let bin = bounds_ms.partition_point(|&ms| elapsed > Duration::from_millis(ms));
        self.record(bin, elapsed.as_micros() as u64);
    }

    pub(super) fn observe_count(&self, bounds: &[u64; N], value: u64) {
        self.record(bounds.partition_point(|&bound| value > bound), value);
    }

    fn record(&self, bin: usize, value: u64) {
        self.bins
            .get(bin)
            .unwrap_or(&self.overflow)
            .fetch_add(1, Relaxed);
        self.sum.fetch_add(value, Relaxed);
    }

    pub(super) fn render(
        &self,
        text: &mut String,
        name: &str,
        labels: &str,
        bounds_ms: &[u64; N],
    ) -> u64 {
        self.render_scaled(text, name, labels, bounds_ms, 1000., 1_000_000.)
    }

    pub(super) fn render_count(
        &self,
        text: &mut String,
        name: &str,
        labels: &str,
        bounds: &[u64; N],
    ) {
        self.render_scaled(text, name, labels, bounds, 1., 1.);
    }

    fn render_scaled(
        &self,
        text: &mut String,
        name: &str,
        labels: &str,
        bounds: &[u64; N],
        bucket_scale: f64,
        sum_scale: f64,
    ) -> u64 {
        let mut count = 0;
        for (bound, bin) in bounds.iter().zip(&self.bins) {
            count += bin.load(Relaxed);
            let upper = *bound as f64 / bucket_scale;
            writeln!(text, r#"{name}_bucket{{{labels},le="{upper}"}} {count}"#).unwrap();
        }
        // Derive +Inf and _count from the same scan even when new observations arrive.
        count += self.overflow.load(Relaxed);
        let sum = self.sum.load(Relaxed) as f64 / sum_scale;
        writeln!(text, r#"{name}_bucket{{{labels},le="+Inf"}} {count}"#).unwrap();
        writeln!(text, "{name}_sum{{{labels}}} {sum}").unwrap();
        writeln!(text, "{name}_count{{{labels}}} {count}").unwrap();
        count
    }
}
