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
//! A peer serves the raw NAR, the upstream the compressed file (2.5-3.3x smaller on
//! cache.nixos.org). [`peer_known_slower`] is the rule: a peer is *known slower* for a NAR
//! when both sides have a measured bandwidth and
//!
//! ```text
//! peer latency + NarSize / peer bandwidth  >=  upstream TTFB + FileSize / upstream bandwidth
//! ```
//!
//! Owner rule: only a public path whose holders are all known slower is left to the
//! upstream; without a bandwidth measurement a peer is not known slower (RTT alone is no
//! measure of bandwidth). Inputs ([`LinkEstimate`]): peer latency is its median NAR TTFB,
//! else [`PEER_FETCH_ROUND_TRIPS`] x its ping RTT (or x its calibration TTFB); peer
//! bandwidth is its aged/decayed peak rate among recent bulk NAR transfers (link capacity;
//! see [`LinkEstimate`]), else its calibrated rate (a 1 MB probe alone on the link,
//! `fabric_libp2p::calibration`); the upstream's come from real NAR fetches, restored
//! across restarts by [`TransferStats::memory`]. FileSize comes from the upstream narinfo
//! when one was seen for that NarHash, else the raw size scaled by the compression ratio
//! of the upstream narinfos seen so far, or the cold codec-family prior before any
//! upstream narinfo is observed ([`TransferStats::upstream_wire_bytes`]).

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The key the upstream binary cache is recorded under.
pub const UPSTREAM: &str = "upstream";
/// Transfers kept per source (a sliding window: old samples age out as new ones arrive).
pub const SAMPLES_PER_SOURCE: usize = 64;
/// Most sources tracked; past this the table is cleared (peers come and go).
pub const MAX_SOURCES: usize = 1024;
/// Smallest transfer whose rate counts as a bandwidth measurement. A smaller body arrives
/// from socket buffers in one burst and reads as several times the link rate (VM
/// tournament: 17 MB/s "upstream" on a 9.3 MB/s link), which made a 1 ms LAN peer look
/// slower than the upstream for the largest NARs. The 1 MB calibration probe is above it.
pub const BULK_SAMPLE_BYTES: u64 = 512 * 1024;
/// Per-bulk-sample integer decay applied to an older peak rate (`5/8` per newer bulk
/// transfer). A single slow concurrent transfer dips the estimate gently and a fast solo
/// transfer restores full capacity immediately, while a link that degrades from 100 MB/s
/// to 2 MB/s follows below 2.5 MB/s within 8 bulk transfers (exact 2 MB/s at 9) instead
/// of staying pinned at the old peak for the full 64-sample window.
pub const BULK_PEAK_DECAY_NUM: u64 = 5;
pub const BULK_PEAK_DECAY_DEN: u64 = 8;
/// Round trips before a peer NAR's first byte, for a peer with an RTT but no transfer
/// sample yet: provider lookup, stream open and request, first verified chunk.
pub const PEER_FETCH_ROUND_TRIPS: u64 = 3;
/// Most NarHashes whose upstream FileSize is remembered; past this the map is cleared and
/// the compression ratio estimate stands in (an estimate input, never a decision).
pub const MAX_WIRE_SIZES: usize = 65_536;

/// Upstream NAR compression codec family, used only as a cold wire-size prior before any
/// upstream narinfo `FileSize`/`NarSize` ratio has been observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecFamily {
    /// Compressed upstream archive (`xz`, `zstd`, `bzip2`, `gzip`, `br`/`brotli`, ...):
    /// cold prior is `1/3` of raw `NarSize`.
    Compressed,
    /// Uncompressed raw upstream archive (`none`): cold prior is `1/1` of raw `NarSize`.
    Raw,
}

impl CodecFamily {
    /// Classify a narinfo `Compression:` field value. `none` is [`Self::Raw`]; any
    /// compressed codec (`xz`, `zstd`, `bzip2`, `gzip`, `br`, `brotli`, ...) is
    /// [`Self::Compressed`].
    pub fn from_narinfo_compression(value: &str) -> Self {
        if value.trim().eq_ignore_ascii_case("none") {
            Self::Raw
        } else {
            Self::Compressed
        }
    }

    /// Cold `(numerator, denominator)` prior for `FileSize / NarSize` before any upstream
    /// narinfo has been observed.
    pub const fn cold_wire_ratio(self) -> (u64, u64) {
        match self {
            Self::Compressed => (1, 3),
            Self::Raw => (1, 1),
        }
    }

    /// Apply the cold wire-size prior to `nar_size` using integer arithmetic.
    /// Non-zero inputs keep at least 1 wire byte so tiny NARs do not round down to zero.
    pub fn prior_wire_bytes(self, nar_size: u64) -> u64 {
        if nar_size == 0 {
            return 0;
        }
        let (num, den) = self.cold_wire_ratio();
        ((u128::from(nar_size) * u128::from(num)) / u128::from(den)).max(1) as u64
    }
}

/// What one source is predicted to cost: latency to the first byte and, once measured,
/// body bandwidth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkEstimate {
    pub latency_ms: u64,
    /// `None` until a transfer from the source was measured.
    pub bytes_per_s: Option<u64>,
}

impl LinkEstimate {
    /// A peer from its NAR transfer samples, its calibration samples and its ping RTT;
    /// `None` when nothing is known about it. Latency and bandwidth are combined
    /// independently: a transfer's TTFB is the best latency once one exists, but only a
    /// bulk transfer (or the calibration, which runs alone) measures bandwidth, so a small
    /// transfer alone does not drop the calibrated rate.
    pub fn peer(
        transfers: Option<&Summary>,
        calibration: Option<&Summary>,
        rtt_ms: Option<u64>,
    ) -> Option<LinkEstimate> {
        Some(LinkEstimate {
            latency_ms: match transfers {
                Some(t) => t.ttfb_ms.median,
                None => rtt_ms
                    .or_else(|| calibration.map(|c| c.ttfb_ms.median))?
                    .saturating_mul(PEER_FETCH_ROUND_TRIPS),
            },
            bytes_per_s: Self::bandwidth(transfers, calibration),
        })
    }

    /// The peer's bandwidth: the bulk rate of its transfers (0 when most failed), else
    /// its calibrated rate — a smaller transfer reads socket buffers, not the link.
    fn bandwidth(transfers: Option<&Summary>, calibration: Option<&Summary>) -> Option<u64> {
        if let Some(t) = transfers {
            if t.bytes_per_s.median == 0 {
                return Some(0);
            }
            if let Some(bulk) = t.bulk_bytes_per_s {
                return Some(bulk);
            }
        }
        calibration.map(|c| c.bytes_per_s.median)
    }

    /// The upstream from its NAR transfer samples; `None` before any.
    pub fn upstream(transfers: Option<&Summary>) -> Option<LinkEstimate> {
        transfers.map(LinkEstimate::of)
    }

    /// Latency is the median TTFB. Bandwidth is the aged/decayed peak rate among bulk
    /// transfers (at least [`BULK_SAMPLE_BYTES`]): the link's recent capacity, comparable
    /// with a calibration (which runs alone) and with the other side (concurrent transfers
    /// share either link); 0 when most transfers failed; `None` (not measured) with no bulk
    /// transfer.
    fn of(s: &Summary) -> LinkEstimate {
        let bytes_per_s = if s.bytes_per_s.median == 0 {
            Some(0)
        } else {
            s.bulk_bytes_per_s
        };
        LinkEstimate {
            latency_ms: s.ttfb_ms.median,
            bytes_per_s,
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

/// Is the peer KNOWN to deliver a NAR of `raw_bytes` (its NarSize) no sooner than the
/// upstream delivers its `wire_bytes` (FileSize)? Only from measured bandwidths on both
/// sides; anything unmeasured is not known slower.
pub fn peer_known_slower(
    peer: Option<LinkEstimate>,
    raw_bytes: u64,
    upstream: Option<LinkEstimate>,
    wire_bytes: u64,
) -> bool {
    match (
        peer.and_then(|p| p.predict_ms(raw_bytes)),
        upstream.and_then(|u| u.predict_ms(wire_bytes)),
    ) {
        (Some(p), Some(u)) => p >= u,
        _ => false,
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
    /// Aged/decayed peak rate among transfers of at least [`BULK_SAMPLE_BYTES`]; `None`
    /// without one.
    pub bulk_bytes_per_s: Option<u64>,
}

/// Recent transfer samples per source. Cheap to share (`Arc`); every method takes a short lock.
#[derive(Debug, Default)]
pub struct TransferStats {
    sources: Mutex<HashMap<String, VecDeque<Sample>>>,
    /// Calibration probes per peer, kept apart from real transfers (other latency shape).
    calibrations: Mutex<HashMap<String, VecDeque<Sample>>>,
    wire: Mutex<WireSizes>,
    /// When the last upstream bulk transfer was measured here (a restored estimate is not a
    /// measurement), for how fresh the upstream bandwidth is.
    upstream_bulk_at: Mutex<Option<Instant>>,
}

impl TransferStats {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a completed transfer from `source`.
    pub fn record(&self, source: &str, sample: Sample) {
        if source == UPSTREAM && sample.bytes >= BULK_SAMPLE_BYTES {
            *self
                .upstream_bulk_at
                .lock()
                .expect("transfer stats poisoned") = Some(Instant::now());
        }
        push(&self.sources, source, sample);
    }

    /// Time since the upstream's bandwidth was last measured by a bulk transfer in this
    /// process; `None` if never (a restored link memory does not count).
    pub fn upstream_bulk_sample_age(&self) -> Option<Duration> {
        self.upstream_bulk_at
            .lock()
            .expect("transfer stats poisoned")
            .map(|at| at.elapsed())
    }

    /// Summary of `source`'s transfers, or `None` if it has no samples.
    pub fn summary(&self, source: &str) -> Option<Summary> {
        summarize(&self.sources, source)
    }

    /// Record a bandwidth calibration of LAN peer `source`.
    pub fn record_calibration(&self, source: &str, sample: Sample) {
        push(&self.calibrations, source, sample);
    }

    /// Summary of `source`'s calibrations, or `None` if it was never calibrated.
    pub fn calibration(&self, source: &str) -> Option<Summary> {
        summarize(&self.calibrations, source)
    }

    /// The peer's bandwidth estimate (bulk transfer rate, else calibration), for the
    /// minimum acceptable bandwidth of custom paths. `None`: not measured.
    pub fn peer_bytes_per_s(&self, peer: &str) -> Option<u64> {
        LinkEstimate::bandwidth(self.summary(peer).as_ref(), self.calibration(peer).as_ref())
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
    /// declared, else `nar_size` scaled by the ratio seen so far, else the cold compressed
    /// prior (`1/3` of `nar_size`) before any upstream narinfo is observed.
    pub fn upstream_wire_bytes(&self, nar_hash_sha256: &[u8; 32], nar_size: u64) -> u64 {
        let known = self
            .wire
            .lock()
            .expect("transfer stats poisoned")
            .by_nar
            .get(nar_hash_sha256)
            .copied();
        known.unwrap_or_else(|| self.estimated_wire_bytes(nar_size))
    }

    /// `nar_size` scaled by the FileSize/NarSize ratio of the upstream narinfos seen;
    /// before any, uses the cold [`CodecFamily::Compressed`] prior (`1/3` of `nar_size`).
    pub fn estimated_wire_bytes(&self, nar_size: u64) -> u64 {
        self.estimated_wire_bytes_for_codec(nar_size, CodecFamily::Compressed)
    }

    /// `nar_size` scaled by the observed upstream FileSize/NarSize ratio; before any
    /// upstream narinfo is observed, uses `codec`'s cold prior (`1/3` for
    /// [`CodecFamily::Compressed`], `1/1` for [`CodecFamily::Raw`]).
    pub fn estimated_wire_bytes_for_codec(&self, nar_size: u64, codec: CodecFamily) -> u64 {
        let wire = self.wire.lock().expect("transfer stats poisoned");
        if wire.nar_total == 0 {
            return codec.prior_wire_bytes(nar_size);
        }
        (u128::from(nar_size) * wire.file_total / wire.nar_total) as u64
    }

    /// Is `peer` known slower than the upstream for small NARs (1 byte: latency) or for
    /// large ones (1 GiB: bandwidth, upstream wire bytes from the compression ratio)? A
    /// consumer then asks the upstream for a public path at once, before it knows the size
    /// (TASK-341): at 20 ms the peer's 3 x RTT (60 ms) and the upstream's TTFB (50-60 ms)
    /// are too close for "slower at every size" to hold, and waiting out the head start
    /// cost every closure level about one LAN round trip. A LAN answer that arrives first is
    /// still judged for its own size.
    pub fn peer_known_slower_at_either_end(&self, peer: &str, peer_rtt_ms: Option<u64>) -> bool {
        const LARGE: u64 = 1 << 30;
        let estimate = |raw: u64| {
            peer_known_slower(
                LinkEstimate::peer(
                    self.summary(peer).as_ref(),
                    self.calibration(peer).as_ref(),
                    peer_rtt_ms,
                ),
                raw,
                LinkEstimate::upstream(self.summary(UPSTREAM).as_ref()),
                self.estimated_wire_bytes(raw),
            )
        };
        estimate(1) || estimate(LARGE)
    }

    /// What a restarted daemon should still know (TASK-341): the upstream's estimate and the
    /// compression ratio, as text. A restarted daemon decides a closure's narinfos before
    /// its first NAR arrives, so without this the upstream would be unmeasured after every
    /// restart. `None` before anything was measured.
    pub fn memory(&self) -> Option<String> {
        let upstream = LinkEstimate::upstream(self.summary(UPSTREAM).as_ref())?;
        let (file_total, nar_total) = {
            let wire = self.wire.lock().expect("transfer stats poisoned");
            (wire.file_total, wire.nar_total)
        };
        Some(format!(
            "upstream {} {}\nratio {file_total} {nar_total}\n",
            upstream.latency_ms,
            upstream.bytes_per_s.unwrap_or(0)
        ))
    }

    /// Restore what [`memory`](Self::memory) wrote: one upstream sample with that latency
    /// and bandwidth, and the ratio totals (unless some were seen already). Rejects
    /// malformed text without applying any of it.
    pub fn restore(&self, text: &str) -> Result<(), String> {
        let mut upstream = None;
        let mut ratio = None;
        for line in text.lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let num = |i: usize| -> Result<u128, String> {
                fields
                    .get(i)
                    .and_then(|f| f.parse().ok())
                    .ok_or_else(|| format!("bad link memory line {line:?}"))
            };
            match fields.first().copied() {
                Some("upstream") if fields.len() == 3 => {
                    let (ttfb_ms, bytes_per_s) = (num(1)? as u64, num(2)? as u64);
                    // Seconds of body at that rate, enough to count as a bulk transfer.
                    let secs = BULK_SAMPLE_BYTES.div_ceil(bytes_per_s.max(1)).max(1);
                    upstream = Some(Sample {
                        ttfb_ms,
                        bytes: bytes_per_s.saturating_mul(secs),
                        total_ms: ttfb_ms + 1000 * secs,
                    });
                }
                Some("ratio") if fields.len() == 3 => ratio = Some((num(1)?, num(2)?)),
                _ => return Err(format!("bad link memory line {line:?}")),
            }
        }
        if let Some(sample) = upstream {
            // Not `record`: an estimate from an earlier run is no fresh measurement.
            push(&self.sources, UPSTREAM, sample);
        }
        if let Some((file_total, nar_total)) = ratio {
            let mut wire = self.wire.lock().expect("transfer stats poisoned");
            if wire.nar_total == 0 {
                wire.file_total = file_total;
                wire.nar_total = nar_total;
            }
        }
        Ok(())
    }

    /// [`peer_known_slower`] from this table: `peer`'s samples, calibration and
    /// `peer_rtt_ms` against the upstream's, for the NAR with this NarHash and NarSize.
    pub fn peer_known_slower(
        &self,
        peer: &str,
        peer_rtt_ms: Option<u64>,
        nar_hash_sha256: &[u8; 32],
        nar_size: u64,
    ) -> bool {
        let wire_bytes = self.upstream_wire_bytes(nar_hash_sha256, nar_size);
        peer_known_slower(
            LinkEstimate::peer(
                self.summary(peer).as_ref(),
                self.calibration(peer).as_ref(),
                peer_rtt_ms,
            ),
            nar_size,
            LinkEstimate::upstream(self.summary(UPSTREAM).as_ref()),
            wire_bytes,
        )
    }
}

fn push(table: &Mutex<HashMap<String, VecDeque<Sample>>>, source: &str, sample: Sample) {
    let mut sources = table.lock().expect("transfer stats poisoned");
    if sources.len() >= MAX_SOURCES && !sources.contains_key(source) {
        sources.clear();
    }
    let window = sources.entry(source.to_string()).or_default();
    if window.len() == SAMPLES_PER_SOURCE {
        window.pop_front();
    }
    window.push_back(sample);
}

/// Apply the per-bulk-sample integer decay (`5/8` of prior estimate, floored by each
/// incoming sample) over an iterator of bulk transfer rates in bytes/sec.
fn fold_decayed_bulk_rates(rates: impl IntoIterator<Item = u64>) -> Option<u64> {
    rates.into_iter().fold(None, |acc, rate| {
        Some(match acc {
            None => rate,
            Some(prev) => {
                let decayed = ((u128::from(prev) * u128::from(BULK_PEAK_DECAY_NUM))
                    / u128::from(BULK_PEAK_DECAY_DEN)) as u64;
                rate.max(decayed)
            }
        })
    })
}

fn decayed_bulk_bytes_per_s(window: &VecDeque<Sample>) -> Option<u64> {
    fold_decayed_bulk_rates(
        window
            .iter()
            .filter(|s| s.bytes >= BULK_SAMPLE_BYTES)
            .map(Sample::bytes_per_s),
    )
}

fn summarize(table: &Mutex<HashMap<String, VecDeque<Sample>>>, source: &str) -> Option<Summary> {
    let sources = table.lock().expect("transfer stats poisoned");
    let window = sources.get(source).filter(|w| !w.is_empty())?;
    Some(Summary {
        samples: window.len(),
        ttfb_ms: Spread::of(window.iter().map(|s| s.ttfb_ms).collect()),
        bytes_per_s: Spread::of(window.iter().map(Sample::bytes_per_s).collect()),
        bulk_bytes_per_s: decayed_bulk_bytes_per_s(window),
    })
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
    fn only_a_measured_upstream_bulk_transfer_is_a_fresh_sample() {
        let stats = TransferStats::new();
        assert_eq!(stats.upstream_bulk_sample_age(), None);
        stats.restore("upstream 50 9000000\nratio 0 0\n").unwrap();
        assert!(
            stats.summary(UPSTREAM).is_some(),
            "the estimate is restored"
        );
        assert_eq!(
            stats.upstream_bulk_sample_age(),
            None,
            "but it is no measurement"
        );
        stats.record(UPSTREAM, sample(50, BULK_SAMPLE_BYTES - 1, 60));
        stats.record("peer", sample(5, 4 * BULK_SAMPLE_BYTES, 60));
        assert_eq!(
            stats.upstream_bulk_sample_age(),
            None,
            "small or not upstream"
        );
        stats.record(UPSTREAM, sample(50, BULK_SAMPLE_BYTES, 150));
        assert!(stats.upstream_bulk_sample_age().unwrap() < Duration::from_secs(5));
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

    fn link(latency_ms: u64, bytes_per_s: Option<u64>) -> Option<LinkEstimate> {
        Some(LinkEstimate {
            latency_ms,
            bytes_per_s,
        })
    }

    /// Measured on both sides: a slow peer is known slower, a fast one is not.
    #[test]
    fn slow_peer_known_slower_fast_peer_not() {
        let upstream = link(46, Some(8_500_000));
        assert!(!peer_known_slower(
            link(3, Some(30_000_000)),
            10_000_000,
            upstream,
            10_000_000
        ));
        assert!(peer_known_slower(
            link(300, Some(2_000_000)),
            10_000_000,
            upstream,
            10_000_000
        ));
        // A small NAR from a high-latency, high-bandwidth peer still loses on latency.
        assert!(peer_known_slower(
            link(300, Some(100_000_000)),
            1_000,
            upstream,
            1_000
        ));
    }

    /// The peer moves raw bytes, the upstream compressed ones: the VM tournament's largest
    /// mpv NAR (143 MB raw at 13 MB/s from the peer vs 56.6 MB xz at 8.5 MB/s) is known
    /// slower from the peer, though the peer link is faster per byte.
    #[test]
    fn compressed_vs_raw_size_decides() {
        let peer = link(3, Some(13_100_000));
        let upstream = link(46, Some(8_500_000));
        assert!(peer_known_slower(peer, 143_000_000, upstream, 56_600_000));
        assert!(!peer_known_slower(peer, 143_000_000, upstream, 143_000_000));
    }

    /// Without a bandwidth on either side nothing is known slower, whatever the RTT.
    #[test]
    fn no_measurements_yet() {
        let wg100 = LinkEstimate::peer(None, None, Some(100));
        assert_eq!(wg100.unwrap().latency_ms, 300);
        assert!(!peer_known_slower(
            wg100,
            1_000,
            link(46, Some(8_500_000)),
            1_000
        ));
        assert!(!peer_known_slower(
            link(3, Some(1_000)),
            1_000_000,
            None,
            1_000
        ));
        assert!(!peer_known_slower(None, 1_000, link(46, Some(1)), 1_000));
    }

    /// A calibration gives the bandwidth before any NAR; real transfers take over.
    #[test]
    fn calibration_then_transfers() {
        let stats = TransferStats::new();
        stats.record(UPSTREAM, sample(46, 8_500_000, 1046));
        assert!(!stats.peer_known_slower("p", Some(100), &NAR, 1_000_000));
        // 1 MB in 1 s after a 100 ms first byte: 1 MB/s.
        stats.record_calibration("p", sample(100, 1_000_000, 1100));
        assert_eq!(stats.peer_bytes_per_s("p"), Some(1_000_000));
        // 300 ms + 1 s vs 46 ms + ~118 ms.
        assert!(stats.peer_known_slower("p", Some(100), &NAR, 1_000_000));
        // Its real transfers are fast: 5 ms TTFB, 100 MB/s.
        stats.record("p", sample(5, 1_000_000, 15));
        assert!(!stats.peer_known_slower("p", Some(100), &NAR, 1_000_000));
        assert_eq!(stats.peer_bytes_per_s("p"), Some(100_000_000));
    }

    /// A small transfer measures latency but not bandwidth: the calibrated rate still
    /// decides large NARs and the custom-path minimum, so a known-slow link stays known
    /// slow after a tiny socket-buffered success.
    #[test]
    fn calibration_survives_a_small_transfer() {
        let stats = TransferStats::new();
        // The upstream: 50 ms + 9 MB/s.
        stats.record(UPSTREAM, sample(50, 9_000_000, 1050));
        stats.observe_upstream_narinfo(NAR, 20_000_000, 6_800_000);
        // A slow peer, calibrated: 100 ms + 1 MB/s.
        stats.record_calibration("p", sample(100, 1_000_000, 1100));
        assert!(stats.peer_known_slower("p", Some(1), &NAR, 20_000_000));
        // One small NAR succeeded: 64 KiB in 4 ms of body — "16 MB/s" from socket buffers.
        stats.record("p", sample(5, 65_536, 9));
        let peer = LinkEstimate::peer(
            stats.summary("p").as_ref(),
            stats.calibration("p").as_ref(),
            Some(1),
        )
        .unwrap();
        // Latency from the transfer, bandwidth still the calibrated rate.
        assert_eq!(peer.latency_ms, 5);
        assert_eq!(peer.bytes_per_s, Some(1_000_000));
        assert_eq!(stats.peer_bytes_per_s("p"), Some(1_000_000));
        // 5 ms + 20 s from the peer vs 50 ms + ~0.76 s from the upstream: still known
        // slower, so a large NAR is not fetched from it.
        assert!(stats.peer_known_slower("p", Some(1), &NAR, 20_000_000));
        assert!(stats.peer_known_slower_at_either_end("p", Some(1)));
    }

    /// A failing peer (zero-byte samples) is known slower once the upstream is measured.
    #[test]
    fn a_failing_peer_is_known_slower() {
        let stats = TransferStats::new();
        stats.record(UPSTREAM, sample(50, 1_000_000, 100));
        stats.record("p", sample(5, 0, 5));
        assert!(stats.peer_known_slower("p", Some(1), &NAR, 1_000_000));
    }

    /// FileSize: exact for a NarHash whose upstream narinfo was seen, else the running
    /// ratio, else the cold compressed prior.
    #[test]
    fn upstream_wire_bytes_from_narinfos_seen() {
        let stats = TransferStats::new();
        assert_eq!(stats.upstream_wire_bytes(&NAR, 3_000), 1_000);
        stats.observe_upstream_narinfo(NAR, 3_000, 1_000);
        stats.observe_upstream_narinfo([8; 32], 1_000, 1_000);
        assert_eq!(stats.upstream_wire_bytes(&NAR, 3_000), 1_000);
        // Ratio over both: 2 000 wire / 4 000 raw.
        assert_eq!(stats.upstream_wire_bytes(&[9; 32], 4_000), 2_000);
        // A repeat does not count twice.
        stats.observe_upstream_narinfo(NAR, 3_000, 1_000);
        assert_eq!(stats.upstream_wire_bytes(&[9; 32], 4_000), 2_000);
    }

    /// A link that degrades from 100 MB/s to 2 MB/s must not stay pinned at 100 MB/s for
    /// 63 transfers: the aged peak decays into the degraded band within 8 bulk samples
    /// (and reaches exact 2 MB/s by sample 9) while staying resilient to a single slow
    /// concurrent transfer.
    #[test]
    fn degraded_link_bulk_bandwidth_decays_within_n_samples() {
        let stats = TransferStats::new();
        // Upstream: 50 ms + 20 MB/s (wire ~= 1/3 raw -> 60 MB/s raw equivalent).
        stats.record(UPSTREAM, sample(50, 20_000_000, 1050));

        // Prime peer at 100 MB/s (1 MB in 10 ms body).
        stats.record("p", sample(5, 1_000_000, 15));
        assert_eq!(stats.peer_bytes_per_s("p"), Some(100_000_000));
        assert!(!stats.peer_known_slower("p", Some(1), &NAR, 20_000_000));

        // Burst resilience: one slow concurrent transfer (10 MB/s) does not collapse
        // capacity to 10 MB/s, and the next fast transfer restores full capacity.
        stats.record("p", sample(5, 1_000_000, 105));
        let after_one_slow = stats.peer_bytes_per_s("p").unwrap();
        assert!(
            after_one_slow >= 50_000_000,
            "one slow sample should not collapse capacity, got {after_one_slow}"
        );
        stats.record("p", sample(5, 1_000_000, 15));
        assert_eq!(stats.peer_bytes_per_s("p"), Some(100_000_000));

        // Degrade the link to 2 MB/s (1 MB in 500 ms body).
        for _ in 0..8 {
            stats.record("p", sample(5, 1_000_000, 505));
        }
        let after_8 = stats.peer_bytes_per_s("p").unwrap();
        assert!(
            after_8 <= 2_500_000,
            "expected estimate to converge near 2 MB/s within 8 samples, got {after_8}"
        );
        assert!(
            stats.peer_known_slower("p", Some(1), &NAR, 20_000_000),
            "degraded 2 MB/s peer must be known slower than 20 MB/s upstream"
        );

        // One more sample reaches the exact degraded rate.
        stats.record("p", sample(5, 1_000_000, 505));
        assert_eq!(stats.peer_bytes_per_s("p"), Some(2_000_000));
    }

    /// Before any upstream narinfo is observed, wire bytes use the codec-family prior
    /// (~1/3 for compressed codecs, 1/1 for raw) rather than a 1.0x default; observed
    /// upstream narinfo ratios take over as soon as they arrive.
    #[test]
    fn cold_compression_ratio_prior_uses_codec_family_until_observed() {
        let stats = TransferStats::new();
        assert_eq!(stats.estimated_wire_bytes(30_000_000), 10_000_000);
        assert_eq!(stats.upstream_wire_bytes(&NAR, 30_000_000), 10_000_000);
        assert_eq!(stats.estimated_wire_bytes(0), 0);
        assert_eq!(stats.estimated_wire_bytes(1), 1);

        for codec in ["xz", "zstd", "bzip2", "gzip", "br", "brotli"] {
            assert_eq!(
                stats.estimated_wire_bytes_for_codec(
                    30_000_000,
                    CodecFamily::from_narinfo_compression(codec),
                ),
                10_000_000,
                "compressed codec {codec} should use 1/3 cold prior"
            );
        }
        assert_eq!(
            stats.estimated_wire_bytes_for_codec(
                30_000_000,
                CodecFamily::from_narinfo_compression("none"),
            ),
            30_000_000,
            "uncompressed codec should use 1/1 cold prior"
        );

        // Cold decision bite: upstream 50 ms + 10 MB/s, peer 5 ms + 20 MB/s.
        // At 1.0x (old default) peer looks faster for 30 MB (1505 ms vs 3050 ms),
        // but under the 1/3 compressed prior upstream is 1050 ms -> peer is known slower.
        stats.record(UPSTREAM, sample(50, 10_000_000, 1050));
        stats.record("p", sample(5, 20_000_000, 1005));
        assert!(stats.peer_known_slower("p", Some(1), &NAR, 30_000_000));

        // Once real upstream narinfos are observed (here incompressible 9/10), the observed
        // ratio supersedes the cold prior.
        stats.observe_upstream_narinfo([9; 32], 10_000_000, 9_000_000);
        assert_eq!(stats.estimated_wire_bytes(30_000_000), 27_000_000);
        assert_eq!(
            stats.estimated_wire_bytes_for_codec(30_000_000, CodecFamily::Compressed),
            27_000_000
        );
        assert!(!stats.peer_known_slower("p", Some(1), &NAR, 30_000_000));
    }

    #[test]
    fn memory_round_trips_and_rejects_garbage() {
        let stats = TransferStats::new();
        assert_eq!(stats.memory(), None);
        stats.record(UPSTREAM, sample(46, 925_600, 146));
        stats.observe_upstream_narinfo(NAR, 3_000, 1_000);
        let text = stats.memory().unwrap();
        assert_eq!(text, "upstream 46 9256000\nratio 1000 3000\n");
        let restored = TransferStats::new();
        restored.restore(&text).unwrap();
        assert_eq!(restored.memory().as_deref(), Some(text.as_str()));
        assert_eq!(restored.estimated_wire_bytes(3_000), 1_000);
        for bad in ["upstream 46", "upstream x 1\n", "speed 1 2\n"] {
            let fresh = TransferStats::new();
            assert!(fresh.restore(bad).is_err(), "{bad:?}");
            assert_eq!(fresh.memory(), None);
        }
    }

    /// The 1 ms VM tournament regression: small upstream bodies read as 17 MB/s on a
    /// 9.3 MB/s link and made the 40 MB/s calibrated peer "known slower" for the largest
    /// NARs. Only bulk transfers measure bandwidth.
    #[test]
    fn small_bodies_do_not_measure_bandwidth() {
        let stats = TransferStats::new();
        // 64 KiB arriving 4 ms after the headers: "16 MB/s".
        for _ in 0..10 {
            stats.record(UPSTREAM, sample(52, 65_536, 56));
        }
        assert_eq!(
            LinkEstimate::upstream(stats.summary(UPSTREAM).as_ref())
                .unwrap()
                .bytes_per_s,
            None
        );
        stats.record(UPSTREAM, sample(52, 9_300_000, 1052));
        let upstream = LinkEstimate::upstream(stats.summary(UPSTREAM).as_ref()).unwrap();
        assert_eq!(upstream.bytes_per_s, Some(9_300_000));
        stats.record_calibration("p", sample(4, 1_000_000, 29));
        stats.observe_upstream_narinfo(NAR, 20_000_000, 6_800_000);
        // 3 ms + 0.5 s from the peer vs 52 ms + 0.73 s from the upstream.
        assert!(!stats.peer_known_slower("p", Some(1), &NAR, 20_000_000));
        assert!(!stats.peer_known_slower_at_either_end("p", Some(1)));
    }

    /// The 20 ms VM tournament: the WireGuard peer's 3 x RTT (60 ms) equals the upstream's
    /// TTFB, so it is not slower for a 1-byte NAR, but at 8 MB/s raw vs 9 MB/s compressed it
    /// is slower for large ones: a public path is asked of the upstream at once.
    #[test]
    fn a_wireguard_peer_slower_for_large_nars_skips_the_head_start() {
        let stats = TransferStats::new();
        stats.record(UPSTREAM, sample(61, 9_000_000, 1061));
        stats.observe_upstream_narinfo(NAR, 3_000_000, 1_000_000);
        stats.record_calibration("wg", sample(42, 1_000_000, 167));
        assert!(!stats.peer_known_slower("wg", Some(20), &[3; 32], 1));
        assert!(stats.peer_known_slower_at_either_end("wg", Some(20)));
        // A fast LAN peer is slower at neither end.
        stats.record_calibration("lan", sample(4, 1_000_000, 29));
        assert!(!stats.peer_known_slower_at_either_end("lan", Some(1)));
        // Unmeasured: never.
        assert!(!stats.peer_known_slower_at_either_end("new", Some(20)));
    }

    /// A remembered slow upstream still restores as a bulk measurement.
    #[test]
    fn a_slow_upstream_restores_as_measured() {
        let stats = TransferStats::new();
        stats.restore("upstream 80 200000\nratio 0 0\n").unwrap();
        let upstream = LinkEstimate::upstream(stats.summary(UPSTREAM).as_ref()).unwrap();
        assert_eq!(upstream.bytes_per_s, Some(200_000));
        assert_eq!(upstream.latency_ms, 80);
    }

    /// The remembered FileSize decides a NAR the peer would win raw-for-raw.
    #[test]
    fn remembered_file_size_decides() {
        let stats = TransferStats::new();
        // Upstream 50 ms + 20 MB/s; peer 5 ms + 10 MB/s.
        stats.record(UPSTREAM, sample(50, 1_000_000, 100));
        stats.record("p", sample(5, 1_000_000, 105));
        // 10 MB raw: peer 1005 ms vs upstream 550 ms with no compression known: slower.
        assert!(stats.peer_known_slower("p", Some(1), &NAR, 10_000_000));
        // 1 MB the upstream serves as 100 kB: 105 ms vs 55 ms: slower.
        stats.observe_upstream_narinfo(NAR, 1_000_000, 100_000);
        assert!(stats.peer_known_slower("p", Some(1), &NAR, 1_000_000));
        // A tiny NAR: 5 ms vs 50 ms: the peer wins; a 1 GiB one at 10 vs 20 MB/s it loses.
        assert!(!stats.peer_known_slower("p", Some(1), &[3; 32], 100));
        assert!(stats.peer_known_slower_at_either_end("p", Some(1)));
        assert_eq!(stats.estimate_ms(UPSTREAM, 1_000_000), Some(100));
    }

    /// Construct a bulk transfer `Sample` (`bytes >= BULK_SAMPLE_BYTES`) whose
    /// `bytes_per_s()` is `<= target_rate` and `>= 1` across `1..=10_000_000_000 B/s`
    /// (exact for `target_rate >= BULK_SAMPLE_BYTES`).
    fn bulk_sample_at_rate(target_rate: u64) -> Sample {
        if target_rate >= BULK_SAMPLE_BYTES {
            Sample {
                ttfb_ms: 5,
                bytes: target_rate,
                total_ms: 1005,
            }
        } else {
            let body_ms = (BULK_SAMPLE_BYTES * 1000).div_ceil(target_rate.max(1));
            Sample {
                ttfb_ms: 5,
                bytes: BULK_SAMPLE_BYTES,
                total_ms: 5 + body_ms,
            }
        }
    }

    #[test]
    fn prop_decayed_bulk_rate_stays_within_sample_bounds() {
        use proptest::prelude::*;
        let strategy = prop::collection::vec(1u64..=10_000_000_000, 1..64);
        crate::props::runner()
            .run(&strategy, |rates| {
                let window: VecDeque<Sample> =
                    rates.iter().copied().map(bulk_sample_at_rate).collect();
                let actual_rates: Vec<u64> = window.iter().map(Sample::bytes_per_s).collect();
                let min_actual = *actual_rates.iter().min().unwrap();
                let max_actual = *actual_rates.iter().max().unwrap();
                let latest_actual = *actual_rates.last().unwrap();

                let est = decayed_bulk_bytes_per_s(&window)
                    .expect("non-empty bulk sequence must produce an estimate");
                prop_assert!(est >= min_actual, "est {est} < min {min_actual}");
                prop_assert!(est <= max_actual, "est {est} > max {max_actual}");
                prop_assert!(est >= latest_actual, "est {est} < latest {latest_actual}");

                let direct = fold_decayed_bulk_rates(rates.iter().copied())
                    .expect("non-empty rate sequence must produce an estimate");
                let min_raw = *rates.iter().min().unwrap();
                let max_raw = *rates.iter().max().unwrap();
                let latest_raw = *rates.last().unwrap();
                prop_assert!(direct >= min_raw && direct <= max_raw);
                prop_assert!(direct >= latest_raw);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn prop_decayed_bulk_rate_converges_after_nine_degraded_samples() {
        use proptest::prelude::*;
        // (5/8)^9 = 1_953_125 / 134_217_728 (~1 / 68.72): after 9 consecutive degraded
        // samples <= d, any prior peak P decays to <= max(d, floor(P * 5^9 / 8^9)),
        // which is guaranteed <= d whenever P / d <= (8/5)^9 (~68.7x degradation).
        const DECAY9_NUM: u128 = 1_953_125;
        const DECAY9_DEN: u128 = 134_217_728;

        let strategy =
            prop::collection::vec(1u64..=10_000_000_000, 1..55).prop_flat_map(|initial| {
                let initial_window: VecDeque<Sample> =
                    initial.iter().copied().map(bulk_sample_at_rate).collect();
                let peak = decayed_bulk_bytes_per_s(&initial_window).unwrap_or(1);
                let min_convergent_d =
                    ((u128::from(peak) * DECAY9_NUM).div_ceil(DECAY9_DEN) as u64).max(1);
                let max_d = peak.max(min_convergent_d);
                (
                    Just(initial),
                    min_convergent_d..=max_d,
                    1u64..=10_000_000_000,
                )
                    .prop_flat_map(|(initial, d, any_d)| {
                        (
                            Just(initial),
                            Just(d),
                            prop::collection::vec(1u64..=d, 9..=9),
                            Just(any_d),
                            prop::collection::vec(1u64..=any_d, 9..=9),
                        )
                    })
            });

        crate::props::runner()
            .run(&strategy, |(initial, d, degraded, any_d, any_degraded)| {
                let mut window: VecDeque<Sample> =
                    initial.iter().copied().map(bulk_sample_at_rate).collect();
                let peak = decayed_bulk_bytes_per_s(&window).unwrap();

                // Exact <= d convergence after 9 consecutive degraded samples <= d.
                for rate in &degraded {
                    window.push_back(bulk_sample_at_rate(*rate));
                }
                let est = decayed_bulk_bytes_per_s(&window).unwrap();
                let latest = window.back().unwrap().bytes_per_s();
                prop_assert!(
                    est <= d,
                    "after 9 degraded samples <= {d} from peak {peak}, estimate {est} must be <= {d}"
                );
                prop_assert!(est >= latest);

                // Universal 9-step convergence ceiling for ANY degraded target any_d.
                let mut window_any: VecDeque<Sample> =
                    initial.iter().copied().map(bulk_sample_at_rate).collect();
                for rate in &any_degraded {
                    window_any.push_back(bulk_sample_at_rate(*rate));
                }
                let est_any = decayed_bulk_bytes_per_s(&window_any).unwrap();
                let ceiling = any_d.max(((u128::from(peak) * DECAY9_NUM) / DECAY9_DEN) as u64);
                prop_assert!(
                    est_any <= ceiling,
                    "est_any {est_any} exceeded universal 9-step decay bound {ceiling} (peak={peak}, any_d={any_d})"
                );
                Ok(())
            })
            .unwrap();
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn proof_prior_wire_bytes_no_overflow_and_bounds() {
        let n: u64 = kani::any();
        let raw = CodecFamily::Raw.prior_wire_bytes(n);
        let compressed = CodecFamily::Compressed.prior_wire_bytes(n);

        assert_eq!(raw, n);
        assert!(compressed <= n);
        if n == 0 {
            assert_eq!(compressed, 0);
        } else {
            assert!(compressed >= 1);
            assert_eq!(compressed, (n / 3).max(1));
        }
    }

    #[kani::proof]
    fn proof_decayed_bulk_rates_no_overflow_and_bounds() {
        assert_eq!(fold_decayed_bulk_rates(std::iter::empty()), None);

        let rates: [u64; 4] = kani::any();
        let est = fold_decayed_bulk_rates(rates).expect("non-empty bulk rates produce an estimate");

        let min_sample = rates[0].min(rates[1]).min(rates[2]).min(rates[3]);
        let max_sample = rates[0].max(rates[1]).max(rates[2]).max(rates[3]);

        assert!(est >= rates[3]);
        assert!(est >= min_sample);
        assert!(est <= max_sample);

        // Single-step exact 5/8 decay bound: a degraded follow-up sample decays the prior
        // peak by floor(prev * 5 / 8) and floors at the new sample.
        let prev: u64 = kani::any();
        let next: u64 = kani::any();
        let stepped =
            fold_decayed_bulk_rates([prev, next]).expect("two samples produce an estimate");
        let decayed = ((u128::from(prev) * 5) >> 3) as u64;
        assert_eq!(stepped, next.max(decayed));
    }
}
