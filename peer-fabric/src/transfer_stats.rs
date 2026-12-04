//! Observed NAR transfer performance per source (TASK-337, owner 2026-12-04).
//!
//! nix-p2p should ask a LAN peer only when that is expected to be FASTER than the upstream
//! cache. Both sides are measured: the upstream ([`UPSTREAM`]) by the daemon's HTTP path, each
//! peer (keyed by its provider [`NodeId`](crate::NodeId) hex) by the fabric that fetched from
//! it. Each source keeps its last [`SAMPLES_PER_SOURCE`] transfers; a summary gives min / max /
//! average / median of time-to-first-byte and bandwidth, and [`TransferStats::estimate_ms`]
//! predicts a transfer of a given size as `median TTFB + size / median bandwidth`.
//!
//! Integers only (project no-floats rule): milliseconds and bytes per second.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

/// The key the upstream binary cache is recorded under.
pub const UPSTREAM: &str = "upstream";
/// Transfers kept per source (a sliding window: old samples age out as new ones arrive).
pub const SAMPLES_PER_SOURCE: usize = 64;
/// Most sources tracked; past this the table is cleared (peers come and go).
pub const MAX_SOURCES: usize = 1024;

/// One completed transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// Request start to the first body byte (response headers for HTTP).
    pub ttfb_ms: u64,
    /// Body bytes received.
    pub bytes: u64,
    /// Request start to the last body byte.
    pub total_ms: u64,
}

impl Sample {
    /// Body bandwidth in bytes per second, measured over the body phase only (after TTFB),
    /// so latency and bandwidth are separate inputs to the estimate.
    pub fn bytes_per_s(&self) -> u64 {
        let body_ms = self.total_ms.saturating_sub(self.ttfb_ms).max(1);
        self.bytes.saturating_mul(1000) / body_ms
    }
}

/// min / max / average / median of one quantity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Spread {
    pub min: u64,
    pub max: u64,
    pub avg: u64,
    pub median: u64,
}

impl Spread {
    fn of(mut values: Vec<u64>) -> Spread {
        if values.is_empty() {
            return Spread::default();
        }
        values.sort_unstable();
        let sum: u128 = values.iter().map(|&v| u128::from(v)).sum();
        Spread {
            min: values[0],
            max: values[values.len() - 1],
            avg: (sum / values.len() as u128) as u64,
            median: values[values.len() / 2],
        }
    }
}

/// Summary of one source's recent transfers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Summary {
    pub samples: usize,
    pub ttfb_ms: Spread,
    pub bytes_per_s: Spread,
}

/// Recent transfer samples per source. Cheap to share (`Arc`); every method takes a short lock.
#[derive(Debug, Default)]
pub struct TransferStats {
    sources: Mutex<HashMap<String, VecDeque<Sample>>>,
}

impl TransferStats {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a completed transfer from `source`.
    pub fn record(&self, source: &str, sample: Sample) {
        let mut sources = self.sources.lock().expect("transfer stats poisoned");
        if sources.len() >= MAX_SOURCES && !sources.contains_key(source) {
            sources.clear();
        }
        let window = sources.entry(source.to_string()).or_default();
        if window.len() == SAMPLES_PER_SOURCE {
            window.pop_front();
        }
        window.push_back(sample);
    }

    /// Summary of `source`, or `None` if it has no samples.
    pub fn summary(&self, source: &str) -> Option<Summary> {
        let sources = self.sources.lock().expect("transfer stats poisoned");
        let window = sources.get(source).filter(|w| !w.is_empty())?;
        Some(Summary {
            samples: window.len(),
            ttfb_ms: Spread::of(window.iter().map(|s| s.ttfb_ms).collect()),
            bytes_per_s: Spread::of(window.iter().map(Sample::bytes_per_s).collect()),
        })
    }

    /// Every source with its summary, sorted by key (for the periodic stats log).
    pub fn summaries(&self) -> Vec<(String, Summary)> {
        let keys: Vec<String> = {
            let sources = self.sources.lock().expect("transfer stats poisoned");
            sources.keys().cloned().collect()
        };
        let mut out: Vec<(String, Summary)> = keys
            .into_iter()
            .filter_map(|k| self.summary(&k).map(|s| (k, s)))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Predicted milliseconds to fetch `bytes` from `source`: median TTFB plus `bytes` at the
    /// median bandwidth. `None` without samples.
    pub fn estimate_ms(&self, source: &str, bytes: u64) -> Option<u64> {
        let s = self.summary(source)?;
        let bw = s.bytes_per_s.median.max(1);
        Some(s.ttfb_ms.median + bytes.saturating_mul(1000) / bw)
    }

    /// Is fetching `bytes` from `peer` expected to be faster than from the upstream? `true`
    /// when either side has no samples yet, so a peer gets tried and both sides get measured.
    pub fn peer_beats_upstream(&self, peer: &str, bytes: u64) -> bool {
        match (
            self.estimate_ms(peer, bytes),
            self.estimate_ms(UPSTREAM, bytes),
        ) {
            (Some(p), Some(u)) => p < u,
            _ => true,
        }
    }
}

/// The process-wide instance: the daemon's upstream path and its peer fetches record here and
/// the raw-serve decision reads it. One per process because both stacks (daemon-core and the
/// fabric) see it without a new constructor parameter at every layer.
pub fn global() -> &'static TransferStats {
    static STATS: std::sync::OnceLock<TransferStats> = std::sync::OnceLock::new();
    STATS.get_or_init(TransferStats::new)
}

/// One `key=value` log line for a summary, for operators and measurement runs.
pub fn summary_line(source: &str, s: &Summary) -> String {
    format!(
        "TRANSFER-STATS source={source} samples={} ttfb_ms min={} median={} avg={} max={} \
         bw_bytes_per_s min={} median={} avg={} max={}",
        s.samples,
        s.ttfb_ms.min,
        s.ttfb_ms.median,
        s.ttfb_ms.avg,
        s.ttfb_ms.max,
        s.bytes_per_s.min,
        s.bytes_per_s.median,
        s.bytes_per_s.avg,
        s.bytes_per_s.max,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ttfb_ms: u64, bytes: u64, total_ms: u64) -> Sample {
        Sample {
            ttfb_ms,
            bytes,
            total_ms,
        }
    }

    #[test]
    fn summary_has_min_max_avg_median() {
        let stats = TransferStats::new();
        for (ttfb, total) in [(10, 20), (30, 40), (20, 30)] {
            stats.record("p", sample(ttfb, 10_000, total));
        }
        let s = stats.summary("p").unwrap();
        assert_eq!(s.samples, 3);
        assert_eq!(
            s.ttfb_ms,
            Spread {
                min: 10,
                max: 30,
                avg: 20,
                median: 20
            }
        );
        // Each body took 10 ms for 10 000 bytes.
        assert_eq!(s.bytes_per_s.median, 1_000_000);
        assert_eq!(stats.summary("other"), None);
    }

    #[test]
    fn window_keeps_the_most_recent_samples() {
        let stats = TransferStats::new();
        for i in 0..(SAMPLES_PER_SOURCE as u64 + 10) {
            stats.record("p", sample(i, 1, i + 1));
        }
        let s = stats.summary("p").unwrap();
        assert_eq!(s.samples, SAMPLES_PER_SOURCE);
        assert_eq!(s.ttfb_ms.min, 10);
    }

    /// The peer is chosen only when its estimate beats the upstream's; unknown sides try it.
    #[test]
    fn peer_beats_upstream_compares_estimates() {
        let stats = TransferStats::new();
        assert!(
            stats.peer_beats_upstream("p", 1_000_000),
            "no data: try the peer"
        );
        // Upstream: 50 ms TTFB, 20 MB/s. Peer: 5 ms, 100 MB/s -> peer wins.
        stats.record(UPSTREAM, sample(50, 1_000_000, 100));
        stats.record("p", sample(5, 1_000_000, 15));
        assert!(stats.peer_beats_upstream("p", 1_000_000));
        // A busy peer: 400 ms TTFB -> upstream wins.
        stats.record("busy", sample(400, 1_000_000, 410));
        assert!(!stats.peer_beats_upstream("busy", 1_000_000));
        // 50 ms TTFB + 1 MB at 20 MB/s (50 ms).
        assert_eq!(stats.estimate_ms(UPSTREAM, 1_000_000), Some(100));
    }
}
