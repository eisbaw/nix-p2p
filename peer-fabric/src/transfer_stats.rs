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
//!
//! ## Peer or upstream, per NAR (TASK-341)
//!
//! [`peer_is_faster`] is the decision: the peer is used for a NAR only when
//!
//! ```text
//! peer latency + raw NarSize / peer bandwidth  <  upstream TTFB + FileSize / upstream bandwidth
//! ```
//!
//! because a peer serves the raw NAR while the upstream serves the compressed file (2.5-3.3x
//! smaller on cache.nixos.org). Inputs ([`LinkEstimate`]): peer latency is its median TTFB,
//! or [`PEER_FETCH_ROUND_TRIPS`] x its measured RTT before any transfer from it; upstream
//! latency is its median TTFB, or [`UNMEASURED_UPSTREAM_TTFB_MS`]; bandwidths are medians.
//! FileSize comes from the upstream narinfo when one was seen for that NarHash, else the
//! raw size scaled by the compression ratio of the upstream narinfos seen so far
//! ([`TransferStats::upstream_wire_bytes`]).
//!
//! Defaults before measurements:
//! * a bandwidth not measured on either side: compare latencies alone (no basis to weigh
//!   bytes). So a LAN peer at 1 ms is tried (3 ms vs ~50 ms) and gets measured, and a
//!   WireGuard peer at 20-100 ms (60-300 ms vs ~50 ms) is not used until it is shown faster;
//! * a peer with neither an RTT nor a transfer sample (a non-LAN provider): tried, as before
//!   this rule, so it gets measured.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

/// The key the upstream binary cache is recorded under.
pub const UPSTREAM: &str = "upstream";
/// Transfers kept per source (a sliding window: old samples age out as new ones arrive).
pub const SAMPLES_PER_SOURCE: usize = 64;
/// Most sources tracked; past this the table is cleared (peers come and go).
pub const MAX_SOURCES: usize = 1024;
/// Round trips before a peer NAR's first byte, for a peer with an RTT but no transfer
/// sample yet: provider lookup, stream open and request, first verified chunk.
pub const PEER_FETCH_ROUND_TRIPS: u64 = 3;
/// Upstream time to first byte assumed before any upstream transfer was measured: a CDN
/// round trip from a home network (the VM tournament shapes cache.nixos.org to 46 ms).
pub const UNMEASURED_UPSTREAM_TTFB_MS: u64 = 50;
/// Most NarHashes whose upstream FileSize is remembered; past this the map is cleared and
/// the compression ratio estimate stands in (an estimate input, never a decision).
pub const MAX_WIRE_SIZES: usize = 65_536;

/// What one source is predicted to cost: latency to the first byte and, once measured,
/// body bandwidth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkEstimate {
    pub latency_ms: u64,
    /// `None` until a transfer from the source was measured.
    pub bytes_per_s: Option<u64>,
}

impl LinkEstimate {
    /// A peer from its transfer samples and its measured round trip; `None` when it has
    /// neither (nothing to predict from).
    pub fn peer(summary: Option<&Summary>, rtt_ms: Option<u64>) -> Option<LinkEstimate> {
        match (summary, rtt_ms) {
            (Some(s), _) => Some(LinkEstimate::of(s)),
            (None, Some(rtt)) => Some(LinkEstimate {
                latency_ms: rtt.saturating_mul(PEER_FETCH_ROUND_TRIPS),
                bytes_per_s: None,
            }),
            (None, None) => None,
        }
    }

    /// The upstream from its transfer samples, or the unmeasured default.
    pub fn upstream(summary: Option<&Summary>) -> LinkEstimate {
        summary.map_or(
            LinkEstimate {
                latency_ms: UNMEASURED_UPSTREAM_TTFB_MS,
                bytes_per_s: None,
            },
            LinkEstimate::of,
        )
    }

    fn of(s: &Summary) -> LinkEstimate {
        LinkEstimate {
            latency_ms: s.ttfb_ms.median,
            bytes_per_s: Some(s.bytes_per_s.median),
        }
    }

    /// Predicted milliseconds for `bytes`; `None` without a bandwidth measurement.
    pub fn predict_ms(&self, bytes: u64) -> Option<u64> {
        let bw = self.bytes_per_s?.max(1);
        Some(
            self.latency_ms
                .saturating_add(bytes.saturating_mul(1000) / bw),
        )
    }
}

/// Is a NAR of `raw_bytes` (its NarSize) expected to arrive sooner from the peer than its
/// `wire_bytes` (the upstream FileSize) from the upstream? See the module docs. `peer`
/// `None` (nothing known about it) tries the peer so it gets measured.
pub fn peer_is_faster(
    peer: Option<LinkEstimate>,
    raw_bytes: u64,
    upstream: LinkEstimate,
    wire_bytes: u64,
) -> bool {
    let Some(peer) = peer else {
        return true;
    };
    match (peer.predict_ms(raw_bytes), upstream.predict_ms(wire_bytes)) {
        (Some(p), Some(u)) => p < u,
        // A bandwidth not measured yet gives no basis to weigh bytes: latency decides.
        _ => peer.latency_ms < upstream.latency_ms,
    }
}

/// Wire bytes per raw byte of the upstream narinfos seen, as running totals.
#[derive(Debug, Default)]
struct WireSizes {
    /// Upstream FileSize per signed NarHash (raw sha256 bytes).
    by_nar: HashMap<[u8; 32], u64>,
    file_total: u128,
    nar_total: u128,
}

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
    wire: Mutex<WireSizes>,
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

    /// Remember an upstream narinfo's sizes: its FileSize for this NarHash, and the running
    /// compression ratio used for NARs whose upstream narinfo was not seen.
    pub fn observe_upstream_narinfo(
        &self,
        nar_hash_sha256: [u8; 32],
        nar_size: u64,
        file_size: u64,
    ) {
        if nar_size == 0 || file_size == 0 {
            return;
        }
        let mut wire = self.wire.lock().expect("transfer stats poisoned");
        if wire.by_nar.len() >= MAX_WIRE_SIZES && !wire.by_nar.contains_key(&nar_hash_sha256) {
            wire.by_nar.clear();
        }
        if wire.by_nar.insert(nar_hash_sha256, file_size).is_none() {
            wire.file_total += u128::from(file_size);
            wire.nar_total += u128::from(nar_size);
        }
    }

    /// The upstream's wire bytes for a NAR of `nar_size`: the FileSize its upstream narinfo
    /// declared, else `nar_size` scaled by the ratio seen so far, else `nar_size` (no
    /// compression assumed before any upstream narinfo).
    pub fn upstream_wire_bytes(&self, nar_hash_sha256: &[u8; 32], nar_size: u64) -> u64 {
        let wire = self.wire.lock().expect("transfer stats poisoned");
        if let Some(&file_size) = wire.by_nar.get(nar_hash_sha256) {
            return file_size;
        }
        if wire.nar_total == 0 {
            return nar_size;
        }
        (u128::from(nar_size) * wire.file_total / wire.nar_total) as u64
    }

    /// [`peer_is_faster`] from this table: `peer`'s samples and `peer_rtt_ms` against the
    /// upstream's, for the NAR with this NarHash and NarSize.
    pub fn peer_beats_upstream(
        &self,
        peer: &str,
        peer_rtt_ms: Option<u64>,
        nar_hash_sha256: &[u8; 32],
        nar_size: u64,
    ) -> bool {
        let wire_bytes = self.upstream_wire_bytes(nar_hash_sha256, nar_size);
        peer_is_faster(
            LinkEstimate::peer(self.summary(peer).as_ref(), peer_rtt_ms),
            nar_size,
            LinkEstimate::upstream(self.summary(UPSTREAM).as_ref()),
            wire_bytes,
        )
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

    const NAR: [u8; 32] = [7; 32];

    fn link(latency_ms: u64, bytes_per_s: Option<u64>) -> LinkEstimate {
        LinkEstimate {
            latency_ms,
            bytes_per_s,
        }
    }

    /// A fast peer wins, a slow one loses, measured on both sides.
    #[test]
    fn measured_fast_peer_wins_and_slow_peer_loses() {
        let upstream = link(46, Some(8_500_000));
        let fast = link(3, Some(30_000_000));
        let slow = link(300, Some(2_000_000));
        assert!(peer_is_faster(Some(fast), 10_000_000, upstream, 10_000_000));
        assert!(!peer_is_faster(
            Some(slow),
            10_000_000,
            upstream,
            10_000_000
        ));
        // A small NAR from a high-latency peer loses on latency alone.
        assert!(!peer_is_faster(
            Some(link(300, Some(100_000_000))),
            1_000,
            upstream,
            1_000
        ));
    }

    /// The peer moves raw bytes, the upstream compressed ones: the VM tournament's largest
    /// mpv NAR (143 MB raw at 13 MB/s from the peer vs 56.6 MB xz at 8.5 MB/s) goes
    /// upstream, though the peer link is faster per byte.
    #[test]
    fn compressed_vs_raw_size_decides() {
        let peer = link(3, Some(13_100_000));
        let upstream = link(46, Some(8_500_000));
        assert!(!peer_is_faster(
            Some(peer),
            143_000_000,
            upstream,
            56_600_000
        ));
        // Incompressible: the same NAR is the same size on both wires and the peer wins.
        assert!(peer_is_faster(
            Some(peer),
            143_000_000,
            upstream,
            143_000_000
        ));
    }

    /// Before measurements: latency alone decides, and an unknown peer is tried.
    #[test]
    fn no_measurements_yet() {
        let upstream = LinkEstimate::upstream(None);
        assert_eq!(upstream.latency_ms, UNMEASURED_UPSTREAM_TTFB_MS);
        let lan = LinkEstimate::peer(None, Some(1));
        let wg20 = LinkEstimate::peer(None, Some(20));
        let wg100 = LinkEstimate::peer(None, Some(100));
        assert!(peer_is_faster(lan, 100_000_000, upstream, 1_000));
        assert!(!peer_is_faster(wg20, 1_000, upstream, 1_000));
        assert!(!peer_is_faster(wg100, 1_000, upstream, 1_000));
        assert!(
            peer_is_faster(None, 1_000, upstream, 1_000),
            "unknown peer: try it"
        );
        // Peer bandwidth known, upstream not: still latency alone.
        let measured_peer = Some(link(3, Some(1_000)));
        assert!(peer_is_faster(measured_peer, 100_000_000, upstream, 1_000));
    }

    /// A failing peer (zero-byte samples) loses once the upstream is measured.
    #[test]
    fn a_failing_peer_loses() {
        let stats = TransferStats::new();
        stats.record(UPSTREAM, sample(50, 1_000_000, 100));
        stats.record("p", sample(5, 0, 5));
        assert!(!stats.peer_beats_upstream("p", Some(1), &NAR, 1_000_000));
    }

    /// FileSize: exact for a NarHash whose upstream narinfo was seen, else the running
    /// ratio, else the raw size.
    #[test]
    fn upstream_wire_bytes_from_narinfos_seen() {
        let stats = TransferStats::new();
        assert_eq!(stats.upstream_wire_bytes(&NAR, 3_000), 3_000);
        stats.observe_upstream_narinfo(NAR, 3_000, 1_000);
        stats.observe_upstream_narinfo([8; 32], 1_000, 1_000);
        assert_eq!(stats.upstream_wire_bytes(&NAR, 3_000), 1_000);
        // Ratio over both: 2 000 wire / 4 000 raw.
        assert_eq!(stats.upstream_wire_bytes(&[9; 32], 4_000), 2_000);
        // A repeat does not count twice.
        stats.observe_upstream_narinfo(NAR, 3_000, 1_000);
        assert_eq!(stats.upstream_wire_bytes(&[9; 32], 4_000), 2_000);
    }

    /// End to end through the table, with the medians the module docs describe.
    #[test]
    fn peer_beats_upstream_from_the_table() {
        let stats = TransferStats::new();
        assert!(
            stats.peer_beats_upstream("p", None, &NAR, 1_000_000),
            "no data: try it"
        );
        assert!(!stats.peer_beats_upstream("p", Some(20), &NAR, 1_000_000));
        // Upstream: 50 ms TTFB, 20 MB/s. Peer: 5 ms, 100 MB/s -> peer wins.
        stats.record(UPSTREAM, sample(50, 1_000_000, 100));
        stats.record("p", sample(5, 1_000_000, 15));
        assert!(stats.peer_beats_upstream("p", Some(1), &NAR, 1_000_000));
        // A busy peer: 400 ms TTFB -> upstream wins.
        stats.record("busy", sample(400, 1_000_000, 410));
        assert!(!stats.peer_beats_upstream("busy", Some(1), &NAR, 1_000_000));
        // 50 ms TTFB + 1 MB at 20 MB/s (50 ms).
        assert_eq!(stats.estimate_ms(UPSTREAM, 1_000_000), Some(100));
        // Even with the upstream file 10x smaller (50 + 5 ms) the peer's 5 + 10 ms wins.
        stats.observe_upstream_narinfo(NAR, 1_000_000, 100_000);
        assert!(stats.peer_beats_upstream("p", Some(1), &NAR, 1_000_000));
    }
}
