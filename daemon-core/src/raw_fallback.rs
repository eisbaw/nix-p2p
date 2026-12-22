//! Back every raw NAR URL the daemon hands out (TASK-310, TASK-353).
//!
//! A narinfo the daemon serves as `Compression: none` (rewritten from the upstream's because a
//! LAN peer holds the NAR, or a LAN-signed narinfo) promises `nar/<narhash>.nar`, FileHash ==
//! NarHash, FileSize == NarSize. The upstream has no such file, so forwarding that URL after a
//! peer failure was a 404 for Nix. Here:
//!
//! * [`BoundedRawPeer`] bounds the peer: headers within an RTT-derived bound
//!   ([`headers_within_for_rtt`] - the same 4 x RTT multiple the narinfo race's head start
//!   gives a candidate peer, clamped; [`RAW_PEER_HEADERS_WITHIN`] for a peer whose RTT is
//!   not measured), then no body gap longer than [`RAW_PEER_BODY_IDLE`], and body progress
//!   that projects a later finish than the upstream's measured estimate
//!   ([`upstream_estimate_ms`]). A peer over a
//!   bound is left for the upstream; a body that stalls after bytes went to Nix is continued
//!   from the upstream at the same offset. A NAR whose holders are all known down at request
//!   time (a holder that died between its narinfo and the NAR request) skips the peer grace:
//!   the upstream is hedged at once, beside the peer.
//! * [`UpstreamRawNar`] produces the promised raw bytes from the upstream: it fetches the
//!   upstream's narinfo for the same store path, requires the same NarHash and NarSize,
//!   streams the file it names (uncompressed, zstd or xz) and decompresses it, never past
//!   NarSize. The upstream answering 404 (a custom path) is passed on as 404, which Nix
//!   falls back on at once; so is an upstream file in any compression the daemon does not
//!   decode (bzip2 and friends: no streaming decoder with a memory bound in the tree).
//! * Every raw response goes out through [`VerifiedRawBody`]: the bytes Nix receives (peer
//!   prefix and upstream continuation alike) must be exactly NarSize bytes hashing to
//!   NarHash, else the body ends with an error, never a clean EOF. The response body owns
//!   cancellation: a client hang-up drops the body channel, and every await in the
//!   pipeline selects on that closure - the input task stops pulling its source, the
//!   decoder's input channel closes so the blocked decoder thread ends, and no upstream
//!   continuation is opened for a client that is gone.
//!
//! Privacy: the upstream is asked for the store path only after the LAN could not serve it
//! (the peer failed, was over its bound, or no live peer lists it), the same rule as the
//! narinfo race. A NAR whose narinfo was not raw never reaches this module.

use std::future::Future;
use std::io::{self, Read, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use http_body::{Body, Frame};
use http_body_util::BodyExt;
use peer_fabric::SignedNarSize;
use sha2::{Digest, Sha256};

use crate::catalog::NarCatalog;
use crate::claim::NarHashKey;
use crate::source::{
    NarBody, NarCompression, NarKey, NarPathToken, NarSource, NarinfoSource, NarinfoTransport,
    PrimaryOutcome, SourceError, StoreHash, UpstreamResponse,
};

/// How long a peer whose RTT is NOT measured may take to commit headers for a raw NAR:
/// the default bound (a measured peer's bound is RTT-derived,
/// [`headers_within_for_rtt`]). Discovery plus the peer's first chunk takes 10-60 ms on
/// a LAN; a peer still silent after this is busy or stuck, and the upstream (one
/// narinfo plus one file round trip) is the faster bet.
pub const RAW_PEER_HEADERS_WITHIN: Duration = Duration::from_secs(1);
/// The floor of the RTT-derived header bound: a healthy LAN peer (sub-ms RTT) is
/// hedged no sooner than this. It is the OLD fixed bound (1 s), kept as the floor for
/// a measured sub-250ms-RTT peer - and it must be: the STORE-SUPPLY serve leg
/// (`nix-store --dump` spawned per serve) takes a spawn-bound ~300-600 ms to its first
/// byte, and a lower floor (250 ms was tried) makes the hedge fire during a perfectly
/// healthy dump-serve, wasting an upstream NAR egress and defeating the very offload
/// the hedge protects (the e2e `libp2p-peer-kill-mid-nar` positive oracle reddened
/// exactly so). A fast peer's headers still arrive in ms and WIN the race; the floor
/// only bounds when the hedge ADDS a fallback, and one second is the price of not
/// racing the spawn.
const RAW_PEER_HEADERS_FLOOR: Duration = Duration::from_secs(1);
/// The ceiling of the RTT-derived header bound: however slow the link, a silent peer
/// never blocks the upstream hedge longer than this for a small NAR (it is a race bound,
/// and the request may carry its own budget).
const RAW_PEER_HEADERS_CEILING: Duration = Duration::from_secs(2);
/// Hard cap on the header bound even for a huge store-dump NAR (a live peer computing
/// its pass-1 `nix-store --dump` + BLAKE3 outboard before emitting the `/nar/4` header).
const RAW_PEER_HEADERS_MAX: Duration = Duration::from_secs(5);
/// Assumed minimum pass-1 dump+hash rate (bytes/s) when sizing the header grace for a
/// large NAR: 32 MiB/s adds ~30 ms for a 1 MiB NAR (negligible) and ~3.4 s for a 110 MiB
/// store-dump NAR so the hedge does not race pass-1 and waste upstream bandwidth.
const RAW_PEER_PASS1_BYTES_PER_SEC: u64 = 32 * 1024 * 1024;

/// Additional header grace for a live peer's pass-1 dump+hash of a large NAR.
fn pass1_grace_for_size(nar_size: u64) -> Duration {
    let ms = nar_size
        .saturating_mul(1000)
        .checked_div(RAW_PEER_PASS1_BYTES_PER_SEC)
        .unwrap_or(0);
    Duration::from_millis(ms)
}

/// The header bound derived from a holder's measured RTT: 4 x RTT - the SAME multiple
/// the narinfo race's head start gives a candidate peer (fabric liveness' per-peer
/// timeout) - clamped to [`RAW_PEER_HEADERS_FLOOR`] and [`RAW_PEER_HEADERS_CEILING`]. A
/// 250 ms RTT yields exactly the old fixed 1 s, a sub-250ms LAN peer is hedged at the
/// 1 s floor (never SOONER than the fixed bound ever fired - the store-dump serve leg
/// needs that patience), and a slow link gets proportionally more patience up to the
/// ceiling.
pub fn headers_within_for_rtt(rtt: Duration) -> Duration {
    (rtt * 4).clamp(RAW_PEER_HEADERS_FLOOR, RAW_PEER_HEADERS_CEILING)
}

/// The longest gap without body BYTES from a peer before the rest of the NAR is taken from
/// the upstream. Progress is measured in bytes: empty frames neither count nor reset the
/// bound, and a peer that trickles a small chunk just inside it is judged against the
/// upstream's measured estimate ([`peer_later_than_upstream`]). A STALL detector, not a
/// race bound: it stays a constant and is not RTT-derived.
pub const RAW_PEER_BODY_IDLE: Duration = Duration::from_secs(1);
/// Decompressed chunks buffered between the decoder thread and the HTTP body.
const CHANNEL_DEPTH: usize = 4;

/// The dictionary-memory bound for xz decoding: liblzma refuses - a clean body error Nix
/// falls back from - any file whose decode would need more than this, whatever its
/// headers say. xz's largest preset (-9, a 64 MiB dictionary) needs ~83 MiB, so this
/// accepts every preset-compressed NAR while capping a hostile file at this much memory;
/// the decoded BYTES are capped at NarSize by the sink, so the window is the whole bound.
const XZ_MEMLIMIT: u64 = 128 * 1024 * 1024;
/// One fallback can hold a blocking worker and a complete decoder dictionary
/// until either endpoint makes progress. Six concurrent files cap the xz
/// dictionary budget at 768 MiB across direct, hedged and resumed downloads.
const MAX_RAW_DECODERS: usize = 6;
/// Allow short bursts to queue without letting a stalled batch hold every
/// HTTP connection waiting for a decoder.
const DECODER_WAIT: Duration = Duration::from_secs(1);

type Chunk = Result<Bytes, io::Error>;

/// The upstream's predicted milliseconds for this whole NAR: its measured bandwidth over
/// the wire bytes it would send ([`peer_fabric::transfer_stats`]). `None` before any measured
/// upstream transfer - then a slow peer is not "known slower" (the same rule as
/// [`peer_fabric::transfer_stats::peer_known_slower`]).
fn upstream_estimate_ms(
    stats: &peer_fabric::transfer_stats::TransferStats,
    want: &NarHashKey,
    nar_size: u64,
) -> Option<u64> {
    let wire = stats.upstream_wire_bytes(want.as_bytes(), nar_size);
    peer_fabric::transfer_stats::LinkEstimate::upstream(
        stats
            .summary(peer_fabric::transfer_stats::UPSTREAM)
            .as_ref(),
    )?
    .predict_ms(wire)
}

/// Would this NAR finish later from the peer than the upstream's whole predicted fetch?
/// `sent` body bytes have arrived during `body` (measured from the first one), `rest`
/// remain. Judged only once the peer has streamed as long as the upstream's whole estimate:
/// before that its rate is one chunk out of a socket buffer, and the upstream would not be
/// finished either. An unmeasured upstream is never "later" - the peer keeps the NAR (the
/// LAN could still serve it acceptably).
fn peer_later_than_upstream(
    body: Duration,
    sent: u64,
    rest: u64,
    upstream_ms: Option<u64>,
) -> bool {
    let Some(upstream_ms) = upstream_ms else {
        return false;
    };
    let body_ms = u64::try_from(body.as_millis()).unwrap_or(u64::MAX);
    if sent == 0 || body_ms < upstream_ms {
        return false;
    }
    let rate = sent.saturating_mul(1000) / body_ms.max(1);
    rest.saturating_mul(1000) / rate.max(1) > upstream_ms
}

/// The upstream file that carries a raw NAR, and how to decode it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamFile {
    pub token: NarPathToken,
    pub codec: Codec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    None,
    Zstd,
    Xz,
}

/// Why the upstream cannot back a raw NAR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoUpstreamFile {
    /// Its narinfo has no usable URL/NarHash/NarSize.
    Malformed,
    /// It describes different NAR bytes than the raw narinfo promised.
    OtherNar,
    /// Its compression is not one the daemon decodes.
    Unsupported(String),
}

/// Pure: which upstream file backs the raw NAR `want` (NarHash, NarSize), from the
/// upstream's narinfo for the same store path.
pub fn upstream_file(
    narinfo: &[u8],
    want: &NarHashKey,
    want_size: u64,
) -> Result<UpstreamFile, NoUpstreamFile> {
    let c = crate::catalog::parse_correlation(narinfo).ok_or(NoUpstreamFile::Malformed)?;
    let hash = NarHashKey::try_from(&c.nar_hash).map_err(|_| NoUpstreamFile::Malformed)?;
    if hash != *want || c.nar_size != want_size {
        return Err(NoUpstreamFile::OtherNar);
    }
    let compression = String::from_utf8_lossy(narinfo)
        .lines()
        .find_map(|l| l.strip_prefix("Compression:").map(|v| v.trim().to_owned()))
        .unwrap_or_else(|| "bzip2".to_owned()); // Nix's default when the line is absent
    let codec = match compression.as_str() {
        "none" => Codec::None,
        "zstd" => Codec::Zstd,
        "xz" => Codec::Xz,
        other => return Err(NoUpstreamFile::Unsupported(other.to_owned())),
    };
    Ok(UpstreamFile {
        token: c.token,
        codec,
    })
}

/// The store hash of `/nix/store/<hash>-<name>`.
fn store_hash_of(store_path: &str) -> Option<StoreHash> {
    let name = store_path.rsplit('/').next()?;
    let hash = name.get(..32)?;
    (name.as_bytes().get(32) == Some(&b'-')).then(|| StoreHash::new(hash))
}

fn raw_key(key: &NarKey) -> Option<(&crate::source::NarHash, &NarPathToken)> {
    match key {
        NarKey::SignedNarHash {
            hash,
            upstream_hint,
            transport,
        } if transport.compression == NarCompression::Raw => Some((hash, upstream_hint)),
        _ => None,
    }
}

fn status_only(status: u16) -> UpstreamResponse {
    UpstreamResponse {
        status,
        headers: http::HeaderMap::new(),
        body: crate::body::empty(),
        source: None,
    }
}

/// An HTTP body fed by a channel. The producer ends it with the end marker
/// ([`end_marker`]) once the final chunk is in the channel, so the body ends
/// authoritatively at that chunk instead of at the channel's close - which a producer
/// stuck waiting on its own source would delay (the held-back final chunk then never
/// reaches the client, and a completed transfer is narrated as an abort). A terminal
/// `Err` is delivered as a body error.
struct ChannelBody {
    rx: tokio::sync::mpsc::Receiver<Chunk>,
    ended: bool,
}

impl Body for ChannelBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = self.get_mut();
        if this.ended {
            return Poll::Ready(None);
        }
        match ready!(this.rx.poll_recv(cx)) {
            Some(Ok(bytes)) if bytes.is_empty() => {
                this.ended = true;
                Poll::Ready(None)
            }
            Some(Ok(bytes)) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
            Some(Err(error)) => {
                this.ended = true;
                Poll::Ready(Some(Err(error)))
            }
            None => {
                this.ended = true;
                Poll::Ready(None)
            }
        }
    }

    /// Authoritative once the end marker has been yielded (or the channel closed,
    /// or a terminal error delivered) - a client that has received exactly the
    /// promised bytes may close without one more poll for the EOF frame.
    fn is_end_stream(&self) -> bool {
        self.ended
    }
}

fn channel_body(rx: tokio::sync::mpsc::Receiver<Chunk>) -> NarBody {
    ChannelBody { rx, ended: false }.boxed()
}

/// The end marker a channel-body producer sends after the final chunk (data chunks are
/// never empty: the peer forward loop and the decode sink both skip empty frames, so an
/// empty `Ok` is unambiguous).
fn end_marker() -> Chunk {
    Ok(Bytes::new())
}

/// Blocking `Read` over the compressed body chunks.
struct ChannelReader {
    rx: tokio::sync::mpsc::Receiver<Chunk>,
    buf: Bytes,
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.buf.is_empty() {
            match self.rx.blocking_recv() {
                Some(Ok(bytes)) => self.buf = bytes,
                Some(Err(error)) => return Err(error),
                None => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len());
        out[..n].copy_from_slice(&self.buf.split_to(n));
        Ok(n)
    }
}

/// Transport activity alone is insufficient. A sequence of empty compressed
/// frames can deliver bytes forever without producing a single NAR byte.
/// None suspends the decoder clock during downstream backpressure.
struct DecodeProgress(std::sync::Mutex<Option<tokio::time::Instant>>);

impl DecodeProgress {
    async fn stalled(&self, idle: Duration) {
        loop {
            let last = *self.0.lock().expect("decoder progress poisoned");
            let now = tokio::time::Instant::now();
            let deadline = last.unwrap_or(now) + idle;
            if deadline <= now {
                return;
            }
            tokio::time::sleep_until(deadline).await;
        }
    }

    fn update(&self, last: Option<tokio::time::Instant>) {
        *self.0.lock().expect("decoder progress poisoned") = last;
    }
}

/// Blocking `Write` of the decoded NAR: fails once it exceeds `limit` (NarSize: the
/// decompression bound), drops the first `skip` bytes (already sent by a peer), forwards
/// the rest.
struct SkippingSink {
    tx: tokio::sync::mpsc::Sender<Chunk>,
    progress: Arc<DecodeProgress>,
    written: u64,
    limit: u64,
    skip: u64,
}

impl Write for SkippingSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.written += buf.len() as u64;
        if self.written > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "upstream NAR is longer than its NarSize",
            ));
        }
        let skipped = (self.skip.min(buf.len() as u64)) as usize;
        self.skip -= skipped as u64;
        if skipped < buf.len() {
            self.progress.update(None);
            self.tx
                .blocking_send(Ok(Bytes::copy_from_slice(&buf[skipped..])))
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client went away"))?;
        }
        // A continuation must decode its already-delivered prefix too.
        if !buf.is_empty() {
            self.progress.update(Some(tokio::time::Instant::now()));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Decode `input` with `codec` into `sink`.
fn decode(codec: Codec, input: ChannelReader, mut sink: SkippingSink) -> io::Result<()> {
    let mut input = io::BufReader::new(input);
    match codec {
        Codec::None => {
            io::copy(&mut input, &mut sink)?;
        }
        Codec::Zstd => zstd::stream::copy_decode(&mut input, &mut sink)?,
        Codec::Xz => {
            // Streaming liblzma with the explicit dictionary bound; a file over it fails
            // the body (Nix falls back), never an unbounded allocation.
            let stream = xz2::stream::Stream::new_stream_decoder(XZ_MEMLIMIT, 0)?;
            let mut decoder = xz2::read::XzDecoder::new_stream(input, stream);
            io::copy(&mut decoder, &mut sink)?;
        }
    }
    Ok(())
}

/// The body Nix receives for a raw NAR. Its Content-Length is NarSize, so hyper stops
/// polling after the last byte and an error after it would never reach Nix; hence the
/// last chunk is held back until EOF and released only if the whole body is NarSize bytes
/// hashing to NarHash. A byte past NarSize fails the body before it is forwarded.
struct VerifiedRawBody {
    inner: NarBody,
    want: NarHashKey,
    nar_size: u64,
    hasher: Sha256,
    sent: u64,
    held: Option<Bytes>,
    done: bool,
}

impl VerifiedRawBody {
    /// End the body with `why`; the held chunk is never released.
    fn fail(&mut self, why: String) -> io::Error {
        eprintln!("daemon: raw NAR: {why}");
        self.done = true;
        self.held = None;
        io::Error::new(io::ErrorKind::InvalidData, why)
    }
}

impl Body for VerifiedRawBody {
    type Data = Bytes;
    type Error = io::Error;

    /// Authoritative once the final verified chunk has been yielded (or the body
    /// failed). A client that has received exactly the promised bytes may close
    /// without one more poll; without this, hyper cancels the body before the EOF
    /// frame and the transfer is narrated as an abort after all bytes were
    /// delivered - a false `substitution-aborted` and a lost `substituted` line.
    fn is_end_stream(&self) -> bool {
        self.done && self.held.is_none()
    }

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = self.get_mut();
        while !this.done {
            let data = match ready!(Pin::new(&mut this.inner).poll_frame(cx)) {
                Some(Ok(frame)) => match frame.into_data() {
                    Ok(data) if !data.is_empty() => data,
                    _ => continue,
                },
                Some(Err(error)) => {
                    this.done = true;
                    this.held = None;
                    return Poll::Ready(Some(Err(error)));
                }
                None => {
                    this.done = true;
                    if this.sent != this.nar_size {
                        let why =
                            format!("body has {} bytes, NarSize is {}", this.sent, this.nar_size);
                        return Poll::Ready(Some(Err(this.fail(why))));
                    }
                    let got = NarHashKey::from_sha256_bytes(
                        std::mem::take(&mut this.hasher).finalize().into(),
                    );
                    if got != this.want {
                        let why = "content hash mismatch".to_owned();
                        return Poll::Ready(Some(Err(this.fail(why))));
                    }
                    return Poll::Ready(this.held.take().map(|last| Ok(Frame::data(last))));
                }
            };
            this.sent += data.len() as u64;
            if this.sent > this.nar_size {
                let why = format!("body is longer than its NarSize {}", this.nar_size);
                return Poll::Ready(Some(Err(this.fail(why))));
            }
            this.hasher.update(&data);
            if let Some(previous) = this.held.replace(data) {
                return Poll::Ready(Some(Ok(Frame::data(previous))));
            }
        }
        Poll::Ready(None)
    }
}

/// A raw NAR response as Nix receives it: Content-Length NarSize, body checked by
/// [`VerifiedRawBody`]. A non-200 passes unchanged.
fn verified(response: UpstreamResponse, want: NarHashKey, nar_size: u64) -> UpstreamResponse {
    if response.status != 200 {
        return response;
    }
    let mut headers = response.headers;
    headers.insert(http::header::CONTENT_LENGTH, nar_size.into());
    UpstreamResponse {
        status: 200,
        headers,
        body: VerifiedRawBody {
            inner: response.body,
            want,
            nar_size,
            hasher: Sha256::new(),
            sent: 0,
            held: None,
            done: false,
        }
        .boxed(),
        source: response.source,
    }
}

/// The NarHash a raw key promises, in the form the bytes are checked against.
fn promised_hash(hash: &crate::source::NarHash) -> Result<NarHashKey, SourceError> {
    NarHashKey::try_from(hash)
        .map_err(|e| SourceError::Upstream(format!("raw NAR key {}: {e}", hash.as_str())))
}

/// The upstream's own narinfo and file endpoints, as [`UpstreamRawNar`] needs them.
pub struct UpstreamFiles {
    pub narinfo: Arc<dyn NarinfoSource>,
    /// Proxies the file (a redirect would hand Nix the compressed bytes).
    pub nar: Arc<dyn NarSource>,
    /// Whether the LAN holdings prove a store hash KNOWN CUSTOM (no upstream copy):
    /// wired by the libp2p daemon, `None` without the holdings exchange. See
    /// [`UpstreamRawNar::with_known_custom`].
    pub known_custom: Option<KnownCustom>,
}

/// Whether any certified LAN holder explicitly marks a store hash custom.
/// A conflicting public hint must never disclose it upstream (a custom hash
/// stays in the pool). `None`-wired daemons (tests, no holdings exchange) never refuse.
pub type KnownCustom = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The measured RTT this NAR's holders run at, for the RTT-derived header bound
/// ([`BoundedRawPeer::with_hedge_rtt`]): the same slowest-candidate rule the narinfo
/// race's head start uses. `None` (no measurement, or no holdings knowledge) keeps the
/// default bound ([`RAW_PEER_HEADERS_WITHIN`]).
pub type HedgeRtt = Arc<dyn Fn(&[u8; 32]) -> Option<Duration> + Send + Sync>;

/// The raw NAR from the upstream's compressed file (module docs). As a [`NarSource`] it is the
/// fallback behind the p2p source: a raw key is served here, any other key by `other` (the
/// upstream proxy or redirect, unchanged).
pub struct UpstreamRawNar {
    decoders: Arc<tokio::sync::Semaphore>,
    decoder_idle: Duration,
    /// Upstream-only narinfos, optionally cached separately from LAN metadata.
    narinfo: Arc<dyn NarinfoSource>,
    /// The upstream's files, proxied (never redirected: the bytes are decoded here).
    files: Arc<dyn NarSource>,
    /// Raw URL token -> store path, learned when the raw narinfo was served.
    catalog: Arc<NarCatalog>,
    other: Arc<dyn NarSource>,
    /// Where the compressed file body's wire-rate sample is recorded (a private table in
    /// tests, so concurrent tests recording into the global one cannot bleed in).
    stats: &'static peer_fabric::transfer_stats::TransferStats,
    /// The holdings rule that proves a store hash custom: such a path has no upstream
    /// copy, so the upstream narinfo fetch is refused at once (a 502).
    known_custom: Option<KnownCustom>,
}

impl UpstreamRawNar {
    pub fn new(
        narinfo: Arc<dyn NarinfoSource>,
        files: Arc<dyn NarSource>,
        catalog: Arc<NarCatalog>,
        other: Arc<dyn NarSource>,
    ) -> Self {
        Self {
            decoders: Arc::new(tokio::sync::Semaphore::new(MAX_RAW_DECODERS)),
            decoder_idle: Duration::from_millis(crate::upstream::BODY_IDLE_TIMEOUT_MS),
            narinfo,
            files,
            catalog,
            other,
            stats: peer_fabric::transfer_stats::global(),
            known_custom: None,
        }
    }

    /// Refuse the upstream for a store hash the LAN holdings prove custom: it has no
    /// upstream copy, so the request would be a pure round trip that also discloses the
    /// custom hash. A `None` predicate (no holdings exchange) keeps the upstream hedge.
    pub fn with_known_custom(mut self, known_custom: KnownCustom) -> Self {
        self.known_custom = Some(known_custom);
        self
    }

    /// Record the compressed file body's sample into `stats` instead of the global table
    /// (tests: a private table is the only way to observe one sample deterministically).
    pub fn with_stats(
        mut self,
        stats: &'static peer_fabric::transfer_stats::TransferStats,
    ) -> Self {
        self.stats = stats;
        self
    }

    /// The raw NAR `key` names (NarHash `want`), from the upstream, without its first `skip`
    /// bytes and unverified (the caller wraps the whole response in [`verified`]). `Ok(404)`
    /// when the upstream does not hold that NAR. `None` when the daemon does not know the
    /// store path behind the raw token (the caller keeps its old path).
    async fn open(
        &self,
        key: &NarKey,
        want: NarHashKey,
        nar_size: SignedNarSize,
        skip: u64,
        budget: Option<Duration>,
    ) -> Option<Result<UpstreamResponse, SourceError>> {
        let (hash, token) = raw_key(key)?;
        if key.lan_only() {
            return Some(Err(SourceError::Unreachable(
                "custom path: LAN-only metadata".to_owned(),
            )));
        }
        let meta = self.catalog.meta_for_token(token.as_str())?;
        if meta.lan_only {
            return Some(Err(SourceError::Unreachable(
                "custom path: LAN-only metadata".to_owned(),
            )));
        }
        let store_hash = store_hash_of(&meta.store_path?)?;
        // An early peer miss leaves the header race before this fallback starts.
        // Bound the entire open, including metadata body reads and file headers,
        // with one timer. The returned NAR stream has its own progress limits.
        let open = self.open_store_hash(hash, want, &store_hash, nar_size, skip, budget);
        Some(match budget {
            None => open.await,
            Some(grant) => tokio::time::timeout(grant, open)
                .await
                .unwrap_or_else(|_| Ok(status_only(503))),
        })
    }

    async fn open_store_hash(
        &self,
        hash: &crate::source::NarHash,
        want: NarHashKey,
        store_hash: &StoreHash,
        nar_size: SignedNarSize,
        skip: u64,
        budget: Option<Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        // Known custom from holdings: the upstream has no copy, so its narinfo fetch is a
        // pure round trip that also discloses the custom hash. Refuse at once (the
        // serving layer's 502); the LAN peer is this NAR's only source, and Nix builds
        // the path when it cannot serve.
        if self
            .known_custom
            .as_ref()
            .is_some_and(|known| known(store_hash.as_str()))
        {
            eprintln!("daemon: LAN-only custom build, skipping upstream");
            return Err(SourceError::Unreachable(
                "custom path: no upstream copy exists (LAN holdings)".to_owned(),
            ));
        }
        // Metadata and the file are serial HTTP requests on one grant.
        if budget == Some(Duration::ZERO) {
            return Ok(status_only(503));
        }
        let started = tokio::time::Instant::now();
        let narinfo = self.narinfo.fetch_within(store_hash, budget).await?;
        if narinfo.status != 200 {
            eprintln!(
                "daemon: raw NAR: upstream narinfo status {}",
                narinfo.status
            );
            return Ok(status_only(narinfo.status));
        }
        let narinfo = http_body_util::Limited::new(narinfo.body, crate::source::MAX_NARINFO_BYTES)
            .collect()
            .await
            .map_err(|e| SourceError::Upstream(format!("reading upstream narinfo: {e}")))?
            .to_bytes();
        let file = match upstream_file(&narinfo, &want, nar_size.get()) {
            Ok(file) => file,
            Err(_) => {
                eprintln!("daemon: raw NAR: incompatible upstream narinfo, answering 404");
                return Ok(status_only(404));
            }
        };
        let compression = if file.codec == Codec::None {
            NarCompression::Raw
        } else {
            NarCompression::Compressed
        };
        let file_key = NarKey::SignedNarHash {
            hash: hash.clone(),
            upstream_hint: file.token.clone(),
            transport: NarinfoTransport { compression },
        };
        // Reserve before opening the file, after metadata and privacy checks.
        // A busy hedge is a non-200, leaving a working peer free to win.
        let remaining = || budget.map(|b| b.saturating_sub(started.elapsed()));
        let wait = remaining().map_or(DECODER_WAIT, |b| b.min(DECODER_WAIT));
        let Ok(Ok(permit)) =
            tokio::time::timeout(wait, self.decoders.clone().acquire_owned()).await
        else {
            return Ok(status_only(503));
        };
        let budget = remaining();
        if budget == Some(Duration::ZERO) {
            return Ok(status_only(503));
        }
        let file_started = Instant::now();
        let response = self
            .files
            .resolve_within(&file_key, Some(nar_size), budget)
            .await?;
        if response.status != 200 {
            eprintln!("daemon: raw NAR: upstream file status {}", response.status);
            return Ok(status_only(response.status));
        }
        println!(
            "daemon: raw NAR served from upstream ({:?}), skipping {skip} bytes",
            file.codec
        );
        // Meter the COMPRESSED file body (the wire bytes), once, before decoding: the
        // upstream predictor divides wire bytes (FileSize) by this rate, and metering the
        // decoded body here would overstate the upstream's bandwidth by the compression
        // ratio - every fallback would then look ~3x faster than it is.
        let metered = crate::stats_body::measured_at(
            response,
            peer_fabric::transfer_stats::UPSTREAM.to_string(),
            file_started,
            self.stats,
        );
        Ok(self.decoded(metered.body, file.codec, nar_size.get(), skip, permit))
    }

    fn decoded(
        &self,
        mut compressed: NarBody,
        codec: Codec,
        nar_size: u64,
        skip: u64,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> UpstreamResponse {
        let (in_tx, in_rx) = tokio::sync::mpsc::channel::<Chunk>(CHANNEL_DEPTH);
        let (out_tx, out_rx) = tokio::sync::mpsc::channel::<Chunk>(CHANNEL_DEPTH);
        // The response body owns cancellation: the client hanging up drops `out_rx`, so
        // `gone.closed()` fires. The input task stops pulling the upstream body and drops
        // the decoder's input channel - a decoder blocked on its input ends at its next
        // read instead of waiting for a send that never comes.
        let gone = out_tx.clone();
        let progress = Arc::new(DecodeProgress(std::sync::Mutex::new(Some(
            tokio::time::Instant::now(),
        ))));
        let monitor = progress.clone();
        let idle = self.decoder_idle;
        let pump = async move {
            while let Some(frame) = compressed.frame().await {
                let chunk = match frame {
                    Ok(frame) => match frame.into_data() {
                        Ok(data) => Ok(data),
                        Err(_) => continue,
                    },
                    Err(error) => Err(error),
                };
                let terminal = chunk.is_err();
                if in_tx.send(chunk).await.is_err() || terminal {
                    return;
                }
            }
        };
        tokio::spawn(async move {
            // Cancel either an input read or a queued send. Dropping the
            // pump closes the decoder input and releases the upstream body.
            tokio::select! {
                biased;
                _ = gone.closed() => {}
                _ = monitor.stalled(idle) => {
                    let _ = gone.send(Err(io::Error::new(io::ErrorKind::TimedOut, "upstream decoder made no progress"))).await;
                }
                _ = pump => {}
            }
        });
        tokio::task::spawn_blocking(move || {
            // A client hang-up signals cancellation but cannot interrupt a
            // running codec. Free capacity only when the worker actually exits.
            let _permit = permit;
            let sink = SkippingSink {
                tx: out_tx.clone(),
                progress,
                written: 0,
                limit: nar_size,
                skip,
            };
            let reader = ChannelReader {
                rx: in_rx,
                buf: Bytes::new(),
            };
            if let Err(error) = decode(codec, reader, sink) {
                if error.kind() != io::ErrorKind::BrokenPipe {
                    eprintln!("daemon: raw NAR from upstream failed: {:?}", error.kind());
                }
                let _ = out_tx.blocking_send(Err(error));
            }
        });
        UpstreamResponse {
            status: 200,
            headers: http::HeaderMap::new(),
            body: channel_body(out_rx),
            source: None,
        }
    }
}

#[async_trait]
impl NarSource for UpstreamRawNar {
    async fn resolve(
        &self,
        key: &NarKey,
        expected_size: Option<SignedNarSize>,
    ) -> Result<UpstreamResponse, SourceError> {
        self.resolve_within(key, expected_size, None).await
    }

    async fn resolve_within(
        &self,
        key: &NarKey,
        expected_size: Option<SignedNarSize>,
        budget: Option<Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        if let (Some((hash, _)), Some(nar_size)) = (raw_key(key), expected_size) {
            let want = promised_hash(hash)?;
            if let Some(result) = self.open(key, want, nar_size, 0, budget).await {
                return result.map(|response| verified(response, want, nar_size.get()));
            }
        }
        self.other.resolve_within(key, expected_size, budget).await
    }
}

/// The p2p source under the raw-NAR bounds (module docs). Non-raw keys pass through.
pub struct BoundedRawPeer {
    peer: Arc<dyn NarSource>,
    upstream: Arc<UpstreamRawNar>,
    /// Live LAN holders of a raw NAR ([`crate::nar_redirect::UsableHolders`]): `Some(0)`
    /// means the holdings exchange lists holders and every one of them fails liveness.
    usable_holders: Option<crate::nar_redirect::UsableHolders>,
    /// The measured RTT of this NAR's holders ([`HedgeRtt`]), for the derived bound.
    hedge_rtt: Option<HedgeRtt>,
    headers_within: Duration,
    body_idle: Duration,
}

impl BoundedRawPeer {
    pub fn new(peer: Arc<dyn NarSource>, upstream: Arc<UpstreamRawNar>) -> Self {
        Self {
            peer,
            upstream,
            usable_holders: None,
            hedge_rtt: None,
            headers_within: RAW_PEER_HEADERS_WITHIN,
            body_idle: RAW_PEER_BODY_IDLE,
        }
    }

    /// Answer holder liveness at NAR time: a holder that died between its narinfo and this
    /// NAR request gets no peer grace, the upstream is hedged at once (module docs).
    pub fn with_usable_holders(mut self, holders: crate::nar_redirect::UsableHolders) -> Self {
        self.usable_holders = Some(holders);
        self
    }

    /// The measured RTT of this NAR's holders, from which the header bound is derived
    /// ([`headers_within_for_rtt`]). A NAR whose holders' RTT is not measured (or a
    /// `None`-wired daemon) keeps the default bound ([`RAW_PEER_HEADERS_WITHIN`]).
    pub fn with_hedge_rtt(mut self, rtt: HedgeRtt) -> Self {
        self.hedge_rtt = Some(rtt);
        self
    }

    /// The header bound for a NAR: RTT-derived when its holders' RTT was measured, else
    /// the unmeasured default ([`RAW_PEER_HEADERS_WITHIN`] - also the test override point),
    /// plus a size-scaled pass-1 grace for large store-dump NARs (capped at
    /// [`RAW_PEER_HEADERS_MAX`]). Tests that override `headers_within` below the default
    /// keep their exact tiny bound.
    fn headers_bound(&self, nar: &[u8; 32], nar_size: u64) -> Duration {
        let base = match self.hedge_rtt.as_deref().and_then(|rtt| rtt(nar)) {
            Some(rtt) => headers_within_for_rtt(rtt),
            None => self.headers_within,
        };
        if self.headers_within < RAW_PEER_HEADERS_WITHIN {
            return base;
        }
        base.saturating_add(pass1_grace_for_size(nar_size))
            .min(RAW_PEER_HEADERS_MAX)
    }

    /// Ask the upstream beside the peer: whichever serves first wins, and a peer win goes
    /// out under the bounds ([`Self::continued`]). An upstream miss (a custom path, which
    /// only the LAN has) leaves the peer its own deadline.
    async fn hedged(
        &self,
        key: &NarKey,
        want: NarHashKey,
        nar_size: SignedNarSize,
        expected_size: Option<SignedNarSize>,
        budget: Option<Duration>,
        mut peer: Pin<&mut impl Future<Output = Result<UpstreamResponse, SourceError>>>,
    ) -> PrimaryOutcome {
        let upstream = self.upstream.resolve_within(key, expected_size, budget);
        tokio::pin!(upstream);
        tokio::select! {
            answer = &mut peer => match answer {
                Ok(response) if response.status == 200 => {
                    PrimaryOutcome::Primary(Ok(self.continued(response, key.clone(), want, nar_size)))
                }
                _ => PrimaryOutcome::HedgedUpstream(upstream.await),
            },
            answer = &mut upstream => match answer {
                Ok(response) if response.status == 200 => PrimaryOutcome::HedgedUpstream(Ok(response)),
                miss => match peer.await {
                    Ok(response) if response.status == 200 => {
                        PrimaryOutcome::Primary(Ok(self.continued(response, key.clone(), want, nar_size)))
                    }
                    _ => PrimaryOutcome::HedgedUpstream(miss),
                },
            },
        }
    }

    /// Forward the peer's body; when it stalls or fails, continue from the upstream.
    fn continued(
        &self,
        peer: UpstreamResponse,
        key: NarKey,
        want: NarHashKey,
        nar_size: SignedNarSize,
    ) -> UpstreamResponse {
        let nar_size_bytes = nar_size.get();
        let (tx, rx) = tokio::sync::mpsc::channel::<Chunk>(CHANNEL_DEPTH);
        let upstream = self.upstream.clone();
        let idle = self.body_idle;
        let UpstreamResponse {
            status,
            headers,
            body: mut peer_body,
            source: peer_source,
        } = peer;
        tokio::spawn(async move {
            let upstream_ms = upstream_estimate_ms(upstream.stats, &want, nar_size_bytes);
            let mut sent: u64 = 0;
            let body_started = tokio::time::Instant::now();
            let mut since_bytes = body_started;
            let mut first_byte: Option<tokio::time::Instant> = None;
            let why = loop {
                // The response body owns cancellation: the client hanging up drops the
                // receiving end of `tx`, and the peer read selects on that closure, so a
                // hang-up stops the body at once instead of waiting out the peer's bound.
                // The gap bound anchors at the last BYTES, not at any frame: an empty
                // frame keeps the budget shrinking and is not forwarded.
                let budget = idle.saturating_sub(since_bytes.elapsed());
                let frame = tokio::select! {
                    _ = tx.closed() => return,
                    frame = tokio::time::timeout(budget, peer_body.frame()) => match frame {
                        Ok(frame) => frame,
                        Err(_) => break format!("no body bytes for {idle:?}"),
                    },
                };
                match frame {
                    None => {
                        let body_ms =
                            u64::try_from(body_started.elapsed().as_millis()).unwrap_or(u64::MAX);
                        tracing::debug!(
                            target: "request_timing",
                            bytes = sent,
                            nar_size = nar_size_bytes,
                            body_ms,
                            "RAW-PEER-BODY"
                        );
                        return;
                    }
                    Some(Ok(frame)) => match frame.into_data() {
                        Ok(data) if !data.is_empty() => {
                            let body = first_byte.get_or_insert_with(tokio::time::Instant::now);
                            // A frame completing the signed size leaves nothing to fetch.
                            // The verified body still checks the exact length and NAR hash.
                            let remaining = nar_size_bytes.saturating_sub(sent);
                            if data.len() as u64 != remaining
                                && peer_later_than_upstream(
                                    body.elapsed(),
                                    sent,
                                    remaining,
                                    upstream_ms,
                                )
                            {
                                break format!(
                                    "at {sent} of {nar_size_bytes} bytes it projects a later \
                                     finish than the upstream"
                                );
                            }
                            sent += data.len() as u64;
                            since_bytes = tokio::time::Instant::now();
                            // Past NarSize the verified body has already failed. At
                            // NarSize the body is whole: mark the channel's end at the
                            // final chunk and stop pulling the peer - a peer frozen after
                            // its last byte would otherwise hold the final chunk hostage
                            // to an EOF frame it never sends (and a continuation fetch
                            // could not add anything).
                            if tx.send(Ok(data)).await.is_err() || sent >= nar_size_bytes {
                                if sent == nar_size_bytes {
                                    let body_ms = u64::try_from(body_started.elapsed().as_millis())
                                        .unwrap_or(u64::MAX);
                                    tracing::debug!(
                                        target: "request_timing",
                                        bytes = sent,
                                        nar_size = nar_size_bytes,
                                        body_ms,
                                        "RAW-PEER-BODY"
                                    );
                                    let _ = tx.send(end_marker()).await;
                                }
                                return;
                            }
                        }
                        _ => {}
                    },
                    Some(Err(_)) => break "peer body error".to_owned(),
                }
            };
            drop(peer_body);
            eprintln!(
                "daemon: peer NAR body stopped after {sent} of {nar_size_bytes} bytes ({why}); \
                 continuing from the upstream"
            );
            // A hang-up while the peer stalled opens no upstream request: the continuation
            // too selects against the client's receiver closure.
            let opened = tokio::select! {
                _ = tx.closed() => return,
                opened = upstream.open(&key, want, nar_size, sent, None) => opened,
            };
            match opened {
                Some(Ok(mut rest)) if rest.status == 200 => {
                    loop {
                        let frame = tokio::select! {
                            _ = tx.closed() => return,
                            next = rest.body.frame() => match next {
                                Some(frame) => frame,
                                None => break,
                            },
                        };
                        match frame {
                            Ok(frame) => match frame.into_data() {
                                Ok(data) => {
                                    sent += data.len() as u64;
                                    // The same rule as the peer prefix: the chunk that
                                    // completes the promised bytes ends the body.
                                    let whole = sent == nar_size_bytes;
                                    if tx.send(Ok(data)).await.is_err() || whole {
                                        if whole {
                                            let _ = tx.send(end_marker()).await;
                                        }
                                        return;
                                    }
                                }
                                Err(_) => continue,
                            },
                            Err(error) => {
                                let _ = tx.send(Err(error)).await;
                                return;
                            }
                        }
                    }
                }
                other => {
                    let why = match other {
                        Some(Ok(r)) => format!("upstream answered {}", r.status),
                        Some(Err(e)) => e.to_string(),
                        None => "store path unknown".to_owned(),
                    };
                    let _ = tx
                        .send(Err(io::Error::other(format!(
                            "peer NAR stalled and the upstream cannot continue it: {why}"
                        ))))
                        .await;
                }
            }
        });
        let response = UpstreamResponse {
            status,
            headers,
            body: channel_body(rx),
            source: Some(peer_source.unwrap_or_else(|| "peer".to_string())),
        };
        verified(response, want, nar_size_bytes)
    }
}

#[async_trait]
impl NarSource for BoundedRawPeer {
    async fn resolve(
        &self,
        key: &NarKey,
        expected_size: Option<SignedNarSize>,
    ) -> Result<UpstreamResponse, SourceError> {
        self.resolve_within(key, expected_size, None).await
    }

    async fn resolve_within(
        &self,
        key: &NarKey,
        expected_size: Option<SignedNarSize>,
        budget: Option<Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        self.resolve_primary(key, expected_size, budget)
            .await
            .into_result()
    }

    async fn resolve_primary(
        &self,
        key: &NarKey,
        expected_size: Option<SignedNarSize>,
        budget: Option<Duration>,
    ) -> PrimaryOutcome {
        let (Some((hash, _)), Some(nar_size)) = (raw_key(key), expected_size) else {
            return PrimaryOutcome::Primary(
                self.peer.resolve_within(key, expected_size, budget).await,
            );
        };
        let want = match promised_hash(hash) {
            Ok(want) => want,
            Err(err) => return PrimaryOutcome::Primary(Err(err)),
        };
        let race = self.race_headers(key, want, nar_size, expected_size, budget);
        match budget {
            None => race.await,
            Some(grant) => tokio::time::timeout(grant, race)
                .await
                .unwrap_or_else(|_| PrimaryOutcome::Primary(Ok(status_only(503)))),
        }
    }
}

impl BoundedRawPeer {
    async fn race_headers(
        &self,
        key: &NarKey,
        want: NarHashKey,
        nar_size: SignedNarSize,
        expected_size: Option<SignedNarSize>,
        budget: Option<Duration>,
    ) -> PrimaryOutcome {
        let started = tokio::time::Instant::now();
        let remaining = || budget.map(|b| b.saturating_sub(started.elapsed()));
        let headers_within = self.headers_bound(want.as_bytes(), nar_size.get());
        // A holder that died between its narinfo and this NAR request (liveness reports
        // every known holder down) gets no headers grace: the upstream is hedged at once,
        // beside the peer - a peer that still answers first keeps the NAR. The upstream is
        // justified by the same rule as a failed peer: the LAN cannot serve acceptably.
        let usable = self
            .usable_holders
            .as_deref()
            .and_then(|holders| holders(want.as_bytes()));
        let peer = self.peer.resolve_within(key, expected_size, budget);
        tokio::pin!(peer);
        if usable == Some(0) {
            eprintln!("daemon: raw NAR: every known holder is down; asking the upstream at once");
            return self
                .hedged(key, want, nar_size, expected_size, remaining(), peer)
                .await;
        }
        let peer_answer = match tokio::time::timeout(headers_within, &mut peer).await {
            Ok(answer) => answer,
            Err(_) => {
                // Past the bound the upstream is started beside the peer, not instead of it:
                // whichever serves first wins, and an upstream miss (a custom path, which only
                // the LAN has) leaves the peer its own deadline.
                eprintln!(
                    "daemon: peer sent no NAR headers within {headers_within:?}; asking the upstream too"
                );
                return self
                    .hedged(key, want, nar_size, expected_size, remaining(), peer)
                    .await;
            }
        };
        PrimaryOutcome::Primary(match peer_answer {
            Ok(response) if response.status == 200 => {
                tracing::debug!(
                    target: "request_timing",
                    headers_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    nar_size = nar_size.get(),
                    "RAW-PEER-HEADERS"
                );
                Ok(self.continued(response, key.clone(), want, nar_size))
            }
            other => other,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::FallbackNarSource;
    use crate::source::NarHash;
    use std::sync::Mutex;

    const STORE_PATH: &str = "/nix/store/0123456789abcdfghijklmnpqrsvwxyz-x";
    const RAW_TOKEN: &str = "raw.nar";

    fn nar() -> Vec<u8> {
        (0..200_000u32).map(|i| (i % 251) as u8).collect()
    }

    fn nar_hash(bytes: &[u8]) -> NarHashKey {
        NarHashKey::from_raw_nar(bytes)
    }

    fn upstream_narinfo(raw: &[u8], url: &str, compression: &str) -> Vec<u8> {
        format!(
            "StorePath: {STORE_PATH}\nURL: {url}\nCompression: {compression}\n\
             NarHash: {}\nNarSize: {}\nReferences: \n",
            nar_hash(raw),
            raw.len()
        )
        .into_bytes()
    }

    fn raw_key_for(raw: &[u8]) -> NarKey {
        NarKey::SignedNarHash {
            hash: nar_hash(raw).to_nar_hash(),
            upstream_hint: NarPathToken::new(RAW_TOKEN),
            transport: NarinfoTransport {
                compression: NarCompression::Raw,
            },
        }
    }

    fn catalog_for(raw: &[u8]) -> Arc<NarCatalog> {
        let catalog = Arc::new(NarCatalog::new());
        catalog.record(
            NarPathToken::new(RAW_TOKEN),
            nar_hash(raw).to_nar_hash(),
            raw.len() as u64,
            NarinfoTransport {
                compression: NarCompression::Raw,
            },
            Some(STORE_PATH.to_owned()),
        );
        catalog
    }

    /// The upstream's narinfo endpoint; records which store hashes were asked.
    struct Narinfos {
        body: Option<Vec<u8>>,
        asked: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl NarinfoSource for Narinfos {
        async fn fetch(&self, h: &StoreHash) -> Result<UpstreamResponse, SourceError> {
            self.asked.lock().unwrap().push(h.as_str().to_owned());
            Ok(match &self.body {
                Some(body) => UpstreamResponse {
                    status: 200,
                    headers: http::HeaderMap::new(),
                    body: crate::body::full(Bytes::from(body.clone())),
                    source: None,
                },
                None => status_only(404),
            })
        }
    }

    /// The upstream's files: serves `file` for `token`, 404 for anything else.
    struct Files {
        token: String,
        file: Vec<u8>,
    }

    #[async_trait]
    impl NarSource for Files {
        async fn resolve(
            &self,
            key: &NarKey,
            _: Option<SignedNarSize>,
        ) -> Result<UpstreamResponse, SourceError> {
            let token = match key {
                NarKey::SignedNarHash { upstream_hint, .. } => upstream_hint.as_str(),
                NarKey::UpstreamPath(t) => t.as_str(),
            };
            Ok(if token == self.token {
                UpstreamResponse {
                    status: 200,
                    headers: http::HeaderMap::new(),
                    body: crate::body::full(Bytes::from(self.file.clone())),
                    source: None,
                }
            } else {
                status_only(404)
            })
        }
    }

    /// The upstream's file served as a channel the test feeds chunk by chunk (a transfer
    /// held mid-flight while the test withholds the rest).
    struct FeedingFile {
        token: String,
        body: Mutex<Option<tokio::sync::mpsc::Receiver<Chunk>>>,
    }

    #[async_trait]
    impl NarSource for FeedingFile {
        async fn resolve(
            &self,
            key: &NarKey,
            _: Option<SignedNarSize>,
        ) -> Result<UpstreamResponse, SourceError> {
            let token = match key {
                NarKey::SignedNarHash { upstream_hint, .. } => upstream_hint.as_str(),
                NarKey::UpstreamPath(t) => t.as_str(),
            };
            let body = match self.body.lock().unwrap().take() {
                Some(rx) if token == self.token => channel_body(rx),
                _ => return Ok(status_only(404)),
            };
            Ok(UpstreamResponse {
                status: 200,
                headers: http::HeaderMap::new(),
                body,
                source: None,
            })
        }
    }

    /// A p2p source that fails, hangs, sends chunks and ends, or sends chunks and stalls.
    enum Peer {
        Fails,
        Hangs,
        Sends(Vec<Vec<u8>>),
        StallsAfter(Vec<Vec<u8>>),
        /// Answers with the whole NAR, but only after this delay.
        SendsAfter(Duration, Vec<Vec<u8>>),
        /// Sends one chunk per `gap`, never stalling: progress, but slower than the upstream.
        Trickles(Duration, Vec<Vec<u8>>),
    }

    #[async_trait]
    impl NarSource for Peer {
        async fn resolve(
            &self,
            _: &NarKey,
            _: Option<SignedNarSize>,
        ) -> Result<UpstreamResponse, SourceError> {
            match self {
                Peer::Fails => Err(SourceError::Unreachable("peer declined".into())),
                Peer::Hangs => std::future::pending().await,
                Peer::SendsAfter(delay, chunks) => {
                    tokio::time::sleep(*delay).await;
                    Peer::Sends(chunks.clone())
                        .resolve(&raw_key_for(&[]), None)
                        .await
                }
                Peer::Trickles(gap, chunks) => {
                    let (tx, rx) = tokio::sync::mpsc::channel(1);
                    let chunks: Vec<Bytes> = chunks.iter().cloned().map(Bytes::from).collect();
                    let gap = *gap;
                    tokio::spawn(async move {
                        for chunk in chunks {
                            tokio::time::sleep(gap).await;
                            if tx.send(Ok(chunk)).await.is_err() {
                                return;
                            }
                        }
                        drop(tx);
                    });
                    Ok(UpstreamResponse {
                        status: 200,
                        headers: http::HeaderMap::new(),
                        body: channel_body(rx),
                        source: None,
                    })
                }
                Peer::Sends(chunks) | Peer::StallsAfter(chunks) => {
                    let (tx, rx) = tokio::sync::mpsc::channel(1);
                    let chunks: Vec<Bytes> = chunks.iter().cloned().map(Bytes::from).collect();
                    let stalls = matches!(self, Peer::StallsAfter(_));
                    tokio::spawn(async move {
                        for chunk in chunks {
                            tx.send(Ok(chunk)).await.ok();
                        }
                        if stalls {
                            std::future::pending::<()>().await;
                        }
                        drop(tx);
                    });
                    Ok(UpstreamResponse {
                        status: 200,
                        headers: http::HeaderMap::new(),
                        body: channel_body(rx),
                        source: None,
                    })
                }
            }
        }
    }

    fn chain(peer: Peer, narinfo: Arc<Narinfos>, files: Files, raw: &[u8]) -> FallbackNarSource {
        let other = Arc::new(Files {
            token: String::new(),
            file: Vec::new(),
        });
        let upstream = Arc::new(UpstreamRawNar::new(
            narinfo,
            Arc::new(files),
            catalog_for(raw),
            other,
        ));
        FallbackNarSource::new(
            Arc::new(BoundedRawPeer::new(Arc::new(peer), upstream.clone())),
            upstream,
        )
    }

    #[tokio::test]
    async fn perf37_one_upstream_attempt_even_when_the_hedge_fails() {
        #[derive(Default)]
        struct Unavailable(std::sync::atomic::AtomicUsize);
        #[async_trait]
        impl NarinfoSource for Unavailable {
            async fn fetch(&self, _: &StoreHash) -> Result<UpstreamResponse, SourceError> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Err(SourceError::Upstream("metadata unavailable".into()))
            }
        }

        let raw = b"raw nar bytes";
        for live in [1, 0] {
            let metadata = Arc::new(Unavailable::default());
            let upstream = Arc::new(UpstreamRawNar::new(
                metadata.clone(),
                Arc::new(Peer::Fails),
                catalog_for(raw),
                Arc::new(Peer::Fails),
            ));
            // The live holder declines before the hedge. The down holder races
            // an immediate upstream request. Both paths share the same fallback.
            let peer = BoundedRawPeer::new(Arc::new(Peer::Fails), upstream.clone())
                .with_usable_holders(Arc::new(move |_| Some(live)));
            let metrics = Arc::new(crate::observ::RuntimeMetrics::new());
            let chain =
                FallbackNarSource::new(Arc::new(peer), upstream).with_metrics(metrics.clone());
            let result = chain
                .resolve(
                    &raw_key_for(raw),
                    Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
                )
                .await;
            assert_eq!(
                metadata.0.load(std::sync::atomic::Ordering::Relaxed),
                1,
                "live holders {live}"
            );
            assert!(matches!(result, Err(SourceError::Upstream(_))));
            assert_eq!(metrics.upstream_totals(), (1, 0, 0));
            assert_eq!(metrics.serve_totals(), (0, 0));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn perf39_immediate_peer_miss_limits_the_secondary_metadata_body_wait() {
        const RAW: &[u8] = b"raw nar bytes";
        const GRANT: Duration = Duration::from_millis(50);
        const STALL: Duration = Duration::from_millis(500);
        #[derive(Default)]
        struct Origin {
            metadata: Mutex<usize>,
            files: Mutex<usize>,
            metadata_delay: Duration,
        }
        #[async_trait]
        impl NarinfoSource for Origin {
            async fn fetch(&self, _: &StoreHash) -> Result<UpstreamResponse, SourceError> {
                *self.metadata.lock().unwrap() += 1;
                let (tx, rx) = tokio::sync::mpsc::channel(1);
                let delay = self.metadata_delay;
                tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    let bytes = upstream_narinfo(RAW, "nar/f.nar", "none");
                    let _ = tx.send(Ok(Bytes::from(bytes))).await;
                    let _ = tx.send(end_marker()).await;
                });
                Ok(UpstreamResponse {
                    status: 200,
                    headers: http::HeaderMap::new(),
                    body: channel_body(rx),
                    source: None,
                })
            }
        }
        #[async_trait]
        impl NarSource for Origin {
            async fn resolve(
                &self,
                _: &NarKey,
                _: Option<SignedNarSize>,
            ) -> Result<UpstreamResponse, SourceError> {
                *self.files.lock().unwrap() += 1;
                tokio::time::sleep(STALL).await;
                Ok(status_only(404))
            }
        }

        for (grant, metadata_delay) in [
            (None, STALL),
            (Some(GRANT), STALL),
            // Metadata spends part of the grant before file headers stall.
            (Some(GRANT), GRANT / 2),
        ] {
            let origin = Arc::new(Origin {
                metadata_delay,
                ..Origin::default()
            });
            let upstream = Arc::new(UpstreamRawNar::new(
                origin.clone(),
                origin.clone(),
                catalog_for(RAW),
                Arc::new(Peer::Fails),
            ));
            // A prompt peer miss exits race_headers before the secondary opens.
            let peer = BoundedRawPeer::new(Arc::new(Peer::Fails), upstream.clone());
            let chain = FallbackNarSource::new(Arc::new(peer), upstream);
            let started = tokio::time::Instant::now();
            let response = chain
                .resolve_within(
                    &raw_key_for(RAW),
                    Some(SignedNarSize::from_verified_narinfo(RAW.len() as u64)),
                    grant,
                )
                .await
                .unwrap();
            let elapsed = started.elapsed();
            assert_eq!(*origin.metadata.lock().unwrap(), 1);
            if let Some(limit) = grant {
                assert_eq!(response.status, 503);
                assert_eq!(
                    *origin.files.lock().unwrap(),
                    usize::from(metadata_delay < limit)
                );
                assert!(
                    elapsed >= limit && elapsed <= limit + Duration::from_millis(2),
                    "secondary took {elapsed:?} on a {limit:?} grant with metadata delay {metadata_delay:?}"
                );
            } else {
                assert_eq!(response.status, 404);
                assert_eq!(*origin.files.lock().unwrap(), 1);
                assert!(elapsed >= STALL);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn perf38_hedged_file_grant_deducts_peer_grace_and_metadata_headers() {
        const GRACE: Duration = Duration::from_millis(40);
        const HEADERS: Duration = Duration::from_millis(60);
        const GRANT: Duration = Duration::from_millis(250);
        const RAW: &[u8] = b"raw nar bytes";
        #[derive(Default)]
        struct Grants(Mutex<Vec<Option<Duration>>>);
        #[async_trait]
        impl NarinfoSource for Grants {
            async fn fetch(&self, hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
                self.fetch_within(hash, None).await
            }
            async fn fetch_within(
                &self,
                _: &StoreHash,
                budget: Option<Duration>,
            ) -> Result<UpstreamResponse, SourceError> {
                self.0.lock().unwrap().push(budget);
                tokio::time::sleep(HEADERS).await;
                Ok(UpstreamResponse {
                    status: 200,
                    headers: http::HeaderMap::new(),
                    body: crate::body::full(Bytes::from(upstream_narinfo(
                        RAW,
                        "nar/f.nar",
                        "none",
                    ))),
                    source: None,
                })
            }
        }
        #[async_trait]
        impl NarSource for Grants {
            async fn resolve(
                &self,
                key: &NarKey,
                size: Option<SignedNarSize>,
            ) -> Result<UpstreamResponse, SourceError> {
                self.resolve_within(key, size, None).await
            }
            async fn resolve_within(
                &self,
                key: &NarKey,
                size: Option<SignedNarSize>,
                budget: Option<Duration>,
            ) -> Result<UpstreamResponse, SourceError> {
                self.0.lock().unwrap().push(budget);
                Files {
                    token: "f.nar".into(),
                    file: RAW.to_vec(),
                }
                .resolve(key, size)
                .await
            }
        }
        for grant in [None, Some(GRANT), Some(GRACE + HEADERS / 2)] {
            let grants = Arc::new(Grants::default());
            let upstream = Arc::new(UpstreamRawNar::new(
                grants.clone(),
                grants.clone(),
                catalog_for(RAW),
                Arc::new(Peer::Fails),
            ));
            let mut peer = BoundedRawPeer::new(Arc::new(Peer::Hangs), upstream.clone());
            peer.headers_within = GRACE;
            let metrics = Arc::new(crate::observ::RuntimeMetrics::new());
            let chain =
                FallbackNarSource::new(Arc::new(peer), upstream).with_metrics(metrics.clone());
            let response = tokio::time::timeout(
                Duration::from_secs(2),
                chain.resolve_within(
                    &raw_key_for(RAW),
                    Some(SignedNarSize::from_verified_narinfo(RAW.len() as u64)),
                    grant,
                ),
            )
            .await
            .expect("hedge should complete despite the frozen peer")
            .unwrap();
            if grant.is_some_and(|b| b < GRACE + HEADERS) {
                assert_eq!(response.status, 503);
                assert_eq!(grants.0.lock().unwrap().len(), 1, "no expired file request");
                continue;
            }
            assert_eq!(response.status, 200);
            assert_eq!(metrics.upstream_totals(), (1, 0, 0));
            assert_eq!(metrics.serve_totals(), (0, 1));
            let seen = grants.0.lock().unwrap();
            assert_eq!(seen.len(), 2);
            if let Some(initial) = grant {
                let metadata = seen[0].unwrap();
                let file = seen[1].unwrap();
                assert!(
                    metadata <= initial - GRACE
                        && file <= metadata.saturating_sub(HEADERS)
                        && !file.is_zero(),
                    "grants {seen:?}"
                );
            } else {
                assert_eq!(&*seen, &[None, None]);
            }
        }
    }

    #[tokio::test]
    async fn security_sec19_eviction_cannot_unpin_a_private_request() {
        let raw = b"private";
        let mut key = raw_key_for(raw);
        let NarKey::SignedNarHash { upstream_hint, .. } = &mut key else {
            unreachable!()
        };
        *upstream_hint = upstream_hint.clone().restrict_to_lan(true);
        // No catalog entry survives the peer wait. An ordinary fallback would
        // now reach Peer::Fails and return "peer declined".
        let upstream = UpstreamRawNar::new(
            Arc::new(Narinfos {
                body: None,
                asked: Mutex::new(Vec::new()),
            }),
            Arc::new(Peer::Fails),
            Arc::new(NarCatalog::new()),
            Arc::new(Peer::Fails),
        );
        let answer = upstream
            .resolve(
                &key,
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await;
        assert!(matches!(answer, Err(SourceError::Unreachable(why)) if why.contains("LAN-only")));
    }

    /// A raw NAR whose store path the LAN holdings prove custom never reaches the
    /// upstream: no copy exists there, so the narinfo fetch would be a pure round trip
    /// that also discloses the custom hash. The hedge refuses at once (the 502 Nix falls
    /// back from), with the upstream's narinfo endpoint never asked.
    #[tokio::test]
    async fn a_known_custom_raw_nar_never_asks_the_upstream() {
        let raw = b"raw nar bytes";
        let narinfos = Arc::new(Narinfos {
            body: None,
            asked: Mutex::new(Vec::new()),
        });
        let upstream = Arc::new(
            UpstreamRawNar::new(
                narinfos.clone(),
                Arc::new(Files {
                    token: "file.nar.xz".into(),
                    file: raw.to_vec(),
                }),
                catalog_for(raw),
                Arc::new(Peer::Fails),
            )
            .with_known_custom(Arc::new(|hash| hash == "0123456789abcdfghijklmnpqrsvwxyz")),
        );
        match upstream
            .resolve(
                &raw_key_for(raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
        {
            Err(SourceError::Unreachable(why)) => {
                assert!(why.contains("custom path"), "why: {why}")
            }
            other => panic!(
                "expected the custom refusal, got status {}",
                other.map(|r| r.status).unwrap_or(0)
            ),
        }
        assert!(
            narinfos.asked.lock().unwrap().is_empty(),
            "the upstream narinfo endpoint was never asked"
        );
    }

    async fn body_of(response: UpstreamResponse) -> Result<Vec<u8>, io::Error> {
        Ok(response.body.collect().await?.to_bytes().to_vec())
    }

    /// The bytes a body delivers before it ends, and how it ends.
    async fn delivered(response: UpstreamResponse) -> (Vec<u8>, Result<(), io::Error>) {
        let mut body = response.body;
        let mut out = Vec::new();
        while let Some(frame) = body.frame().await {
            match frame {
                Ok(frame) => out.extend_from_slice(&frame.into_data().unwrap_or_default()),
                Err(error) => return (out, Err(error)),
            }
        }
        (out, Ok(()))
    }

    /// `peer` under the raw-NAR bounds (a short body gap), continued from an upstream that
    /// holds `raw` as zstd.
    fn bounded(peer: Peer, raw: &[u8]) -> BoundedRawPeer {
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(raw),
        };
        let upstream = Arc::new(UpstreamRawNar::new(
            narinfo,
            Arc::new(files),
            catalog_for(raw),
            Arc::new(Peer::Fails),
        ));
        let mut bounded = BoundedRawPeer::new(Arc::new(peer), upstream);
        bounded.body_idle = Duration::from_millis(50);
        bounded
    }

    fn chunks_of(bytes: &[u8]) -> Vec<Vec<u8>> {
        bytes.chunks(50_000).map(<[u8]>::to_vec).collect()
    }

    fn zstd_of(raw: &[u8]) -> Vec<u8> {
        zstd::encode_all(raw, 3).unwrap()
    }

    fn xz_of(raw: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = xz2::write::XzEncoder::new(&mut out, 6);
        encoder.write_all(raw).unwrap();
        encoder.finish().unwrap();
        out
    }

    #[test]
    fn upstream_file_requires_the_promised_nar() {
        let raw = nar();
        let want = nar_hash(&raw);
        let narinfo = upstream_narinfo(&raw, "nar/f.nar.zst", "zstd");
        assert_eq!(
            upstream_file(&narinfo, &want, raw.len() as u64),
            Ok(UpstreamFile {
                token: NarPathToken::new("f.nar.zst"),
                codec: Codec::Zstd
            })
        );
        assert_eq!(
            upstream_file(&narinfo, &want, raw.len() as u64 + 1),
            Err(NoUpstreamFile::OtherNar)
        );
        assert_eq!(
            upstream_file(&narinfo, &nar_hash(b"other"), raw.len() as u64),
            Err(NoUpstreamFile::OtherNar)
        );
        let xz = upstream_narinfo(&raw, "nar/f.nar.xz", "xz");
        assert_eq!(
            upstream_file(&xz, &want, raw.len() as u64),
            Ok(UpstreamFile {
                token: NarPathToken::new("f.nar.xz"),
                codec: Codec::Xz
            })
        );
        for compression in ["bzip2", "brotli"] {
            let other = upstream_narinfo(&raw, "nar/f.nar.other", compression);
            assert_eq!(
                upstream_file(&other, &want, raw.len() as u64),
                Err(NoUpstreamFile::Unsupported(compression.into()))
            );
        }
        assert_eq!(store_hash_of(STORE_PATH).unwrap().as_str().len(), 32);
        assert!(store_hash_of("/nix/store/short-x").is_none());
    }

    /// TASK-310: the peer fails at NAR time; the raw URL is served from the upstream's
    /// zstd file, decompressed, byte-identical.
    /// The derived header bound itself: the same 4 x RTT multiple as the narinfo race's
    /// head start, floored for a healthy LAN peer and ceiled for a very slow link, with
    /// the old fixed 1 s inside the range (it is exactly 4 x a 250 ms RTT).
    #[test]
    fn the_header_bound_follows_the_measured_rtt() {
        // A healthy sub-ms LAN peer: the floor (no sooner, whatever the RTT).
        assert_eq!(
            headers_within_for_rtt(Duration::from_micros(500)),
            RAW_PEER_HEADERS_FLOOR
        );
        assert_eq!(
            headers_within_for_rtt(Duration::from_millis(250)),
            Duration::from_secs(1)
        );
        // Proportional patience between the floor and the ceiling.
        assert_eq!(
            headers_within_for_rtt(Duration::from_millis(400)),
            Duration::from_millis(1_600)
        );
        // A very slow link: the ceiling.
        assert_eq!(
            headers_within_for_rtt(Duration::from_secs(10)),
            RAW_PEER_HEADERS_CEILING
        );
    }

    /// A live store-dump serve streams the whole NAR through `nix-store --dump` + BLAKE3
    /// pass-1 before emitting its header; a large NAR (e.g. 110 MiB) needs a size-scaled
    /// pass-1 grace so the hedge does not race pass-1 and waste upstream bandwidth, while
    /// a small NAR adds negligible grace and the total stays hard-capped.
    #[test]
    fn large_nar_header_bound_scales_for_pass1_and_is_capped() {
        let small = RAW_PEER_HEADERS_WITHIN
            .saturating_add(pass1_grace_for_size(1024 * 1024))
            .min(RAW_PEER_HEADERS_MAX);
        assert!(
            small < Duration::from_millis(1_100),
            "small NAR stays ~1s: {small:?}"
        );
        let big = RAW_PEER_HEADERS_WITHIN
            .saturating_add(pass1_grace_for_size(110 * 1024 * 1024))
            .min(RAW_PEER_HEADERS_MAX);
        assert!(
            big >= Duration::from_secs(4),
            "110 MiB NAR gets pass-1 grace: {big:?}"
        );
        assert!(big <= RAW_PEER_HEADERS_MAX);
        let huge = RAW_PEER_HEADERS_WITHIN
            .saturating_add(pass1_grace_for_size(10 * 1024 * 1024 * 1024))
            .min(RAW_PEER_HEADERS_MAX);
        assert_eq!(huge, RAW_PEER_HEADERS_MAX, "huge NAR stays hard-capped");
    }

    /// A fast measured RTT keeps the 1 s floor: a store-supply serve (spawn-bound,
    /// headers at ~500 ms - `nix-store --dump` per serve) is NOT hedged away by a
    /// sub-ms-RTT holder; the peer wins and the upstream is never asked. A 250 ms
    /// floor was tried and reddened the e2e `libp2p-peer-kill-mid-nar` positive
    /// oracle exactly here: the hedge raced the dump-spawn and wasted upstream egress.
    #[tokio::test]
    async fn a_fast_measured_rtt_hedges_at_the_floor() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let upstream = Arc::new(UpstreamRawNar::new(
            narinfo.clone(),
            Arc::new(files),
            catalog_for(&raw),
            Arc::new(Peer::Fails),
        ));
        let bounded = BoundedRawPeer::new(
            Arc::new(Peer::SendsAfter(
                Duration::from_millis(500),
                chunks_of(&raw),
            )),
            upstream,
        )
        .with_hedge_rtt(Arc::new(|_| Some(Duration::from_millis(1))));
        let response = bounded
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("served");
        assert_eq!(response.status, 200);
        assert_eq!(body_of(response).await.unwrap(), raw);
        assert!(
            narinfo.asked.lock().unwrap().is_empty(),
            "the 1 ms-RTT holder's 500 ms dump-serve was NOT hedged: the 1 s floor is the \
             spawn-bound serve leg's grace, and racing it would waste upstream egress"
        );
    }

    /// A slow measured RTT is proportionally more patient: a peer at 750 ms RTT (derived
    /// bound: the 2 s ceiling) still keeps its 1.5 s header grace, and the upstream is
    /// never asked (the privacy rule). Old code (the fixed 1 s) hedged at 1 s and lost the
    /// hash to the upstream cache although a live holder answered.
    #[tokio::test]
    async fn a_slow_measured_rtt_gets_proportionally_more_patience() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let upstream = Arc::new(UpstreamRawNar::new(
            narinfo.clone(),
            Arc::new(files),
            catalog_for(&raw),
            Arc::new(Peer::Fails),
        ));
        let bounded = BoundedRawPeer::new(
            Arc::new(Peer::SendsAfter(
                Duration::from_millis(1_500),
                chunks_of(&raw),
            )),
            upstream,
        )
        .with_hedge_rtt(Arc::new(|_| Some(Duration::from_millis(750))));
        let response = bounded
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("served");
        assert_eq!(response.status, 200);
        assert_eq!(body_of(response).await.unwrap(), raw);
        assert!(
            narinfo.asked.lock().unwrap().is_empty(),
            "the 750 ms holder answered within its RTT-derived grace, yet the upstream was asked"
        );
    }

    #[tokio::test]
    async fn a_failed_peer_is_backed_by_the_upstream_file_decompressed() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let chain = chain(Peer::Fails, narinfo.clone(), files, &raw);
        let response = chain
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("served");
        assert_eq!(response.status, 200);
        assert_eq!(body_of(response).await.unwrap(), raw);
        assert_eq!(
            *narinfo.asked.lock().unwrap(),
            vec!["0123456789abcdfghijklmnpqrsvwxyz"]
        );
    }

    /// A raw NAR above the bulk threshold whose wire (compressed) bytes are below it feeds
    /// the upstream estimate in WIRE bytes per second: the sample is taken at the
    /// compressed file body, before decoding, and is NOT a bulk sample. Metering the
    /// decoded body instead would record raw bytes at the wire's pace - the estimate
    /// overstated by the compression ratio - and would count this 600 KB NAR as a bulk
    /// transfer of 25 KB of wire bytes.
    #[tokio::test]
    async fn the_upstream_estimate_is_fed_in_wire_bytes_per_second() {
        use peer_fabric::transfer_stats::BULK_SAMPLE_BYTES;
        let raw: Vec<u8> = (0..600_000u32).map(|i| (i % 251) as u8).collect();
        let wire = zstd_of(&raw);
        assert!((raw.len() as u64) > BULK_SAMPLE_BYTES);
        assert!((wire.len() as u64) < BULK_SAMPLE_BYTES);
        let stats: &'static peer_fabric::transfer_stats::TransferStats =
            Box::leak(Box::new(peer_fabric::transfer_stats::TransferStats::new()));
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: wire,
        };
        let upstream = Arc::new(
            UpstreamRawNar::new(
                narinfo,
                Arc::new(files),
                catalog_for(&raw),
                Arc::new(Peer::Fails),
            )
            .with_stats(stats),
        );
        let chain = FallbackNarSource::new(
            Arc::new(BoundedRawPeer::new(Arc::new(Peer::Fails), upstream.clone())),
            upstream,
        );
        let response = chain
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("served");
        assert_eq!(body_of(response).await.unwrap(), raw);
        let summary = stats
            .summary(peer_fabric::transfer_stats::UPSTREAM)
            .expect("the fallback recorded the upstream file body");
        assert_eq!(summary.samples, 1);
        assert_eq!(
            summary.bulk_bytes_per_s, None,
            "the wire bytes are below the bulk threshold"
        );
        assert_eq!(
            stats.upstream_bulk_sample_age(),
            None,
            "the decoded (raw) bytes were metered as if they crossed the wire"
        );
    }

    #[tokio::test]
    async fn an_uncompressed_upstream_file_backs_a_raw_url_too() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar", "none")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar".into(),
            file: raw.clone(),
        };
        let response = chain(Peer::Fails, narinfo, files, &raw)
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("served");
        assert_eq!(body_of(response).await.unwrap(), raw);
    }

    /// An xz upstream file is decoded by the same bounded pipeline: the raw URL is
    /// backed with the decompressed bytes (previously a 404, so a LAN-signed narinfo for
    /// a NAR the upstream holds as xz could not be served after a peer failure at all).
    #[tokio::test]
    async fn an_xz_upstream_file_backs_a_raw_url() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.xz", "xz")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.xz".into(),
            file: xz_of(&raw),
        };
        let response = chain(Peer::Fails, narinfo, files, &raw)
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("served");
        assert_eq!(response.status, 200);
        assert_eq!(body_of(response).await.unwrap(), raw);
    }

    /// A custom path: the upstream has no narinfo, so Nix gets a 404 it falls back on.
    #[tokio::test]
    async fn a_path_the_upstream_lacks_is_a_404() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: None,
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let response = chain(Peer::Fails, narinfo, files, &raw)
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("answered");
        assert_eq!(response.status, 404);
    }

    #[tokio::test]
    async fn an_upstream_file_with_other_bytes_ends_in_a_body_error() {
        let raw = nar();
        let mut wrong = raw.clone();
        wrong[1000] ^= 1;
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&wrong),
        };
        let response = chain(Peer::Fails, narinfo, files, &raw)
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("headers");
        let error = body_of(response).await.expect_err("hash mismatch");
        assert_eq!(error.to_string(), "content hash mismatch");
    }

    /// A peer that never commits headers is left after the bound. No holder RTT
    /// is wired here (and in the tests below): the UNMEASURED default bound
    /// ([`RAW_PEER_HEADERS_WITHIN`], 1 s) applies - the RTT-derived bound has its own tests
    /// ([`the_header_bound_follows_the_measured_rtt`] and friends).
    #[tokio::test(start_paused = true)]
    async fn a_silent_peer_is_left_for_the_upstream_after_the_header_bound() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let started = tokio::time::Instant::now();
        let response = chain(Peer::Hangs, narinfo, files, &raw)
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("served");
        assert!(started.elapsed() < RAW_PEER_HEADERS_WITHIN + Duration::from_millis(100));
        assert_eq!(body_of(response).await.unwrap(), raw);
    }

    /// A peer slower than the header bound for a path the upstream lacks (a custom build)
    /// is still served by the peer: the upstream miss does not end the peer's attempt.
    #[tokio::test]
    async fn a_slow_peer_still_serves_a_path_the_upstream_lacks() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: None,
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: Vec::new(),
        };
        let peer = Peer::SendsAfter(
            RAW_PEER_HEADERS_WITHIN + Duration::from_millis(300),
            chunks_of(&raw),
        );
        let response = chain(peer, narinfo, files, &raw)
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("served");
        assert_eq!(response.status, 200);
        assert_eq!(body_of(response).await.unwrap(), raw);
    }

    /// Past the header bound the upstream is asked beside the peer and the first to serve
    /// wins: a peer that would answer in 10 s does not hold up a NAR the upstream has.
    #[tokio::test]
    async fn past_the_bound_the_upstream_serves_while_the_peer_is_still_slow() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let started = tokio::time::Instant::now();
        let response = chain(
            Peer::SendsAfter(Duration::from_secs(10), chunks_of(&raw)),
            narinfo,
            files,
            &raw,
        )
        .resolve(
            &raw_key_for(&raw),
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
        )
        .await
        .expect("served");
        assert!(started.elapsed() < RAW_PEER_HEADERS_WITHIN + Duration::from_millis(300));
        assert_eq!(body_of(response).await.unwrap(), raw);
    }

    /// TASK-353: a peer body that stalls mid-NAR is continued from the upstream at the same
    /// offset; Nix receives the whole NAR once.
    #[tokio::test]
    async fn a_stalled_peer_body_is_continued_from_the_upstream() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let upstream = Arc::new(UpstreamRawNar::new(
            narinfo,
            Arc::new(files),
            catalog_for(&raw),
            Arc::new(Peer::Fails),
        ));
        let mut bounded = BoundedRawPeer::new(
            Arc::new(Peer::StallsAfter(vec![raw[..70_001].to_vec()])),
            upstream,
        );
        bounded.body_idle = Duration::from_millis(50);
        let response = bounded
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("headers");
        assert_eq!(body_of(response).await.unwrap(), raw);
    }

    /// A peer freezing mid-body on an NAR the upstream holds as .nar.xz is continued from
    /// the upstream at the byte offset: the xz file is streamed and decoded with the first
    /// `sent` decompressed bytes dropped, so Nix receives the whole NAR once. Previously
    /// the xz path was refused before the peer started (a 404), and had a peer stalled
    /// on it the continuation would have aborted Nix's HTTP stream.
    #[tokio::test]
    async fn a_stalled_peer_body_is_continued_from_an_xz_upstream() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.xz", "xz")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.xz".into(),
            file: xz_of(&raw),
        };
        let upstream = Arc::new(UpstreamRawNar::new(
            narinfo,
            Arc::new(files),
            catalog_for(&raw),
            Arc::new(Peer::Fails),
        ));
        let mut bounded = BoundedRawPeer::new(
            Arc::new(Peer::StallsAfter(vec![raw[..70_001].to_vec()])),
            upstream,
        );
        bounded.body_idle = Duration::from_millis(50);
        let response = bounded
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("headers");
        assert_eq!(body_of(response).await.unwrap(), raw);
    }

    #[tokio::test]
    async fn a_whole_peer_nar_is_released_once_it_verifies() {
        let raw = nar();
        let response = bounded(Peer::Sends(chunks_of(&raw)), &raw)
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("headers");
        assert_eq!(
            response.source.as_deref(),
            Some("peer"),
            "BoundedRawPeer peer serve must attribute source to peer"
        );
        assert_eq!(
            response.headers[http::header::CONTENT_LENGTH],
            raw.len().to_string().as_str()
        );
        assert_eq!(body_of(response).await.unwrap(), raw);
    }

    #[tokio::test]
    async fn bounded_raw_peer_preserves_peer_id_and_leaves_upstream_hedge_source_none() {
        let raw = nar();
        let zstd_file = zstd::stream::encode_all(raw.as_slice(), 1).expect("zstd");
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/up.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Arc::new(Files {
            token: "up.nar.zst".to_owned(),
            file: zstd_file,
        });
        let upstream = Arc::new(UpstreamRawNar::new(
            narinfo,
            files,
            catalog_for(&raw),
            Arc::new(Peer::Fails),
        ));

        // Peer serving with an explicit peer:<id> source preserves it through VerifiedRawBody.
        struct NamedPeer {
            chunks: Vec<Vec<u8>>,
            source: String,
        }
        #[async_trait]
        impl NarSource for NamedPeer {
            async fn resolve(
                &self,
                _: &NarKey,
                _: Option<SignedNarSize>,
            ) -> Result<UpstreamResponse, SourceError> {
                let (tx, rx) = tokio::sync::mpsc::channel(4);
                let chunks = self.chunks.clone();
                tokio::spawn(async move {
                    for chunk in chunks {
                        if tx.send(Ok(Bytes::from(chunk))).await.is_err() {
                            return;
                        }
                    }
                });
                Ok(UpstreamResponse {
                    status: 200,
                    headers: http::HeaderMap::new(),
                    body: channel_body(rx),
                    source: Some(self.source.clone()),
                })
            }
        }
        let peer_id = "peer:abcdef0123456789";
        let named = BoundedRawPeer::new(
            Arc::new(NamedPeer {
                chunks: chunks_of(&raw),
                source: peer_id.to_owned(),
            }),
            Arc::clone(&upstream),
        );
        let peer_resp = named
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("peer response");
        assert_eq!(peer_resp.source.as_deref(), Some(peer_id));
        assert_eq!(body_of(peer_resp).await.unwrap(), raw);

        // Upstream hedge win leaves source as None so server.rs attributes it to upstream_label.
        let mut hedged = BoundedRawPeer::new(Arc::new(Peer::Hangs), upstream);
        hedged.headers_within = Duration::from_millis(10);
        let upstream_resp = hedged
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("upstream hedge wins");
        assert_eq!(
            upstream_resp.source, None,
            "upstream hedge win must keep source=None so server.rs logs upstream_label"
        );
        assert_eq!(body_of(upstream_resp).await.unwrap(), raw);
    }

    /// A client that has received exactly the promised bytes may close without one more
    /// poll: the body is authoritatively ended at the final chunk (is_end_stream), so the
    /// transfer completes instead of being cancelled mid-accounting (the false
    /// `substitution-aborted` that lost the `substituted` line).
    #[tokio::test]
    async fn the_body_is_authoritatively_ended_at_the_final_verified_chunk() {
        let raw = nar();
        let response = bounded(Peer::Sends(chunks_of(&raw)), &raw)
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("headers");
        let mut body = response.body;
        let mut got = 0usize;
        while let Some(frame) = body.frame().await {
            let data = frame.expect("verified body").into_data().expect("data");
            got += data.len();
            if got == raw.len() {
                assert!(
                    body.is_end_stream(),
                    "the final chunk ends the body authoritatively"
                );
            } else {
                assert!(!body.is_end_stream(), "{got} of {} bytes", raw.len());
            }
        }
        assert_eq!(got, raw.len());
        drop(body); // the client closes after the last byte: no abort
    }

    /// A peer that sends exactly NarSize bytes with the wrong hash: the body ends with an
    /// error and its last chunk is held back (hyper stops polling once Content-Length bytes
    /// went out, so an error after them would never reach Nix).
    #[tokio::test]
    async fn a_peer_nar_with_other_bytes_ends_in_an_error_before_its_last_chunk() {
        let raw = nar();
        let mut wrong = raw.clone();
        wrong[1000] ^= 1;
        let response = bounded(Peer::Sends(chunks_of(&wrong)), &raw)
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("headers");
        let (got, end) = delivered(response).await;
        let error = end.expect_err("hash mismatch");
        assert_eq!(error.to_string(), "content hash mismatch");
        assert!(got.len() < raw.len(), "{} bytes delivered", got.len());
    }

    /// The check covers what Nix receives: a corrupted peer prefix followed by the
    /// upstream's correct suffix is an error, not a clean EOF.
    #[tokio::test]
    async fn a_corrupted_peer_prefix_continued_from_the_upstream_ends_in_an_error() {
        let raw = nar();
        let mut wrong = raw[..70_001].to_vec();
        wrong[1000] ^= 1;
        let response = bounded(Peer::StallsAfter(vec![wrong]), &raw)
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("headers");
        let (got, end) = delivered(response).await;
        let error = end.expect_err("hash mismatch");
        assert_eq!(error.to_string(), "content hash mismatch");
        assert!(got.len() < raw.len(), "{} bytes delivered", got.len());
    }

    /// A peer that sends more than NarSize: the chunk completing the promised bytes is
    /// the last one forwarded (the body ends authoritatively there), so Nix receives
    /// exactly the promised bytes - hash-verified - and the peer's bytes past the
    /// promise are dropped, not forwarded into a body that has already ended.
    #[tokio::test]
    async fn a_peer_sending_more_than_nar_size_completes_at_the_promised_bytes() {
        let raw = nar();
        let mut chunks = chunks_of(&raw);
        chunks.push(b"one byte too many".to_vec());
        let response = bounded(Peer::StallsAfter(chunks), &raw)
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("headers");
        assert_eq!(body_of(response).await.unwrap(), raw);
    }

    /// A peer that freezes after sending its last byte still ends the body there: the
    /// channel producer marks the final chunk, so the body is authoritatively ended at
    /// it without the EOF frame the frozen peer never sends. Old code held the final
    /// chunk for that frame, then tried to continue from an upstream that cannot back
    /// the NAR - a false abort after every promised byte had arrived, losing the
    /// `substituted` line.
    #[tokio::test]
    async fn a_frozen_peer_who_sent_everything_still_ends_the_body() {
        let raw = nar();
        // The upstream cannot continue the NAR (its narinfo is a 404), so a
        // continuation fetch can never synthesize the missing EOF frame.
        let narinfo = Arc::new(Narinfos {
            body: None,
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let upstream = Arc::new(UpstreamRawNar::new(
            narinfo.clone(),
            Arc::new(files),
            catalog_for(&raw),
            Arc::new(Peer::Fails),
        ));
        let mut bounded =
            BoundedRawPeer::new(Arc::new(Peer::StallsAfter(chunks_of(&raw))), upstream);
        bounded.body_idle = Duration::from_millis(50);
        let response = bounded
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("peer headers");
        let mut body = response.body;
        let mut got = 0usize;
        while let Some(frame) = body.frame().await {
            let data = frame.expect("verified body").into_data().expect("data");
            got += data.len();
            if got == raw.len() {
                assert!(
                    body.is_end_stream(),
                    "the final chunk ends the body authoritatively"
                );
            }
        }
        assert_eq!(got, raw.len());
        drop(body); // the client closes after the last byte: no abort
        assert!(
            narinfo.asked.lock().unwrap().is_empty(),
            "the upstream was asked although the peer sent the whole NAR"
        );
    }

    /// A client hang-up mid-transfer is owned by the response body: dropping it stops the
    /// input task (the upstream feed loses its reader) and ends the blocking decoder
    /// thread at its next input read - both within the bound, with the upstream stalled.
    /// Old code: the input task kept awaiting the upstream body and the decoder its input
    /// channel until the next send, which a stalled upstream never makes (the decoder
    /// thread then holds the runtime's blocking pool open past any bound).
    #[test]
    fn a_client_hang_up_ends_the_input_task_and_the_decoder() {
        let raw = nar();
        let (feed_tx, feed_rx) = tokio::sync::mpsc::channel::<Chunk>(1);
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar", "none")),
            asked: Mutex::new(Vec::new()),
        });
        let upstream = Arc::new(UpstreamRawNar::new(
            narinfo,
            Arc::new(FeedingFile {
                token: "f.nar".into(),
                body: Mutex::new(Some(feed_rx)),
            }),
            catalog_for(&raw),
            Arc::new(Peer::Fails),
        ));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let input_task_ended = rt.block_on(async {
            let response = upstream
                .resolve(
                    &raw_key_for(&raw),
                    Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
                )
                .await
                .expect("served from the upstream");
            assert_eq!(response.status, 200);
            let mut body = response.body;
            // Two small chunks: the decoder emits output (one verified frame reaches the
            // client), then blocks reading its input channel while the upstream goes quiet.
            feed_tx
                .send(Ok(Bytes::copy_from_slice(&raw[..100])))
                .await
                .unwrap();
            feed_tx
                .send(Ok(Bytes::copy_from_slice(&raw[100..200])))
                .await
                .unwrap();
            let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
                .await
                .expect("a frame mid-transfer")
                .expect("verified body")
                .expect("data");
            assert!(frame.data_ref().is_some_and(|d| !d.is_empty()));
            drop(body); // the client hangs up mid-transfer
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !feed_tx.is_closed() {
                if std::time::Instant::now() >= deadline {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            true
        });
        // The decoder thread is the only user of the runtime's blocking pool: it ends iff
        // the pool shuts down at once instead of waiting out the bound.
        let shutting_down = std::time::Instant::now();
        rt.shutdown_timeout(Duration::from_secs(2));
        let decoder_ended = shutting_down.elapsed();
        assert!(
            input_task_ended,
            "the input task kept awaiting the upstream body after the client hung up"
        );
        assert!(
            decoder_ended < Duration::from_secs(1),
            "the decoder thread did not end after the client hung up \
             (the blocking pool waited {decoder_ended:?})"
        );
    }

    #[tokio::test]
    async fn security_sec57_saturation_limits_direct_and_resumed_downloads_but_not_peers() {
        let raw = nar();
        let key = raw_key_for(&raw);
        let size = Some(SignedNarSize::from_verified_narinfo(raw.len() as u64));
        let mut source = bounded(Peer::StallsAfter(vec![raw[..100].to_vec()]), &raw);
        let held = source
            .upstream
            .decoders
            .clone()
            .try_acquire_many_owned(MAX_RAW_DECODERS as u32)
            .unwrap();
        let direct = source
            .upstream
            .resolve_within(&key, size, Some(Duration::ZERO))
            .await
            .unwrap();
        assert_eq!(direct.status, 503);
        let partial = source.resolve(&key, size).await.unwrap();
        let error = tokio::time::timeout(Duration::from_secs(5), body_of(partial))
            .await
            .expect("continuation must fail promptly when saturated")
            .unwrap_err();
        assert!(error.to_string().contains("503"), "{error}");
        source.peer = Arc::new(Peer::Sends(chunks_of(&raw)));
        let complete = source.resolve(&key, size).await.unwrap();
        assert_eq!(body_of(complete).await.unwrap(), raw);
        drop(held);
        let recovered = source.upstream.resolve(&key, size).await.unwrap();
        assert_eq!(body_of(recovered).await.unwrap(), raw);
    }

    #[test]
    fn security_sec57_stalled_decoders_leave_blocking_capacity_and_recover() {
        const WORKERS: usize = 8;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(WORKERS)
            .build()
            .unwrap();
        let responsive = rt.block_on(async {
            let raw = nar();
            let compressed = xz_of(&raw);
            let files = Arc::new(FeedingFile {
                token: "f.nar.xz".into(),
                body: Mutex::new(None),
            });
            let upstream = UpstreamRawNar::new(
                Arc::new(Narinfos {
                    body: Some(upstream_narinfo(&raw, "nar/f.nar.xz", "xz")),
                    asked: Mutex::new(Vec::new()),
                }),
                files.clone(),
                catalog_for(&raw),
                Arc::new(Peer::Fails),
            );
            let key = raw_key_for(&raw);
            let size = Some(SignedNarSize::from_verified_narinfo(raw.len() as u64));
            let mut stalled = Vec::new();
            let mut clients = Vec::new();
            for _ in 0..WORKERS {
                let (tx, rx) = tokio::sync::mpsc::channel::<Chunk>(1);
                *files.body.lock().unwrap() = Some(rx);
                let result =
                    tokio::time::timeout(Duration::from_secs(2), upstream.resolve(&key, size))
                        .await
                        .expect("admission must not hang behind stalled bodies");
                if let Ok(response) = result
                    && response.status == 200
                {
                    clients.push(response);
                    stalled.push(tx);
                }
                files.body.lock().unwrap().take();
            }
            assert!(
                !clients.is_empty(),
                "a healthy first request must be admitted"
            );
            // The upstream has returned headers but no body bytes. Queue work
            // behind the decoders before allowing any upstream to reach EOF.
            let mut sentinel = tokio::task::spawn_blocking(|| ());
            let responsive = tokio::time::timeout(Duration::from_secs(2), &mut sentinel)
                .await
                .is_ok_and(|result| result.is_ok());
            drop(clients);
            tokio::time::timeout(Duration::from_secs(5), async {
                for tx in stalled {
                    tx.closed().await;
                }
                // Admission may return as the blocking closure itself exits.
                loop {
                    let (tx, rx) = tokio::sync::mpsc::channel::<Chunk>(1);
                    tx.send(Ok(Bytes::copy_from_slice(&compressed)))
                        .await
                        .unwrap();
                    drop(tx);
                    *files.body.lock().unwrap() = Some(rx);
                    if let Ok(response) = upstream.resolve(&key, size).await
                        && response.status == 200
                    {
                        assert_eq!(body_of(response).await.unwrap(), raw);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("disconnect must release the input and permit a verified fetch");
            responsive
        });
        rt.shutdown_timeout(Duration::from_secs(2));
        assert!(
            responsive,
            "stalled upstream files exhausted the blocking pool"
        );
    }

    fn zstd_feed(raw: &[u8]) -> (UpstreamRawNar, Arc<FeedingFile>) {
        let files = Arc::new(FeedingFile {
            token: "f.nar.zst".into(),
            body: Mutex::new(None),
        });
        let mut upstream = UpstreamRawNar::new(
            Arc::new(Narinfos {
                body: Some(upstream_narinfo(raw, "nar/f.nar.zst", "zstd")),
                asked: Mutex::new(Vec::new()),
            }),
            files.clone(),
            catalog_for(raw),
            Arc::new(Peer::Fails),
        );
        upstream.decoder_idle = Duration::from_millis(300);
        (upstream, files)
    }

    proptest::proptest! {
        #[test]
        #[ignore = "run via scripts/resource-lifecycle.sh"]
        fn resource_lifecycle_decoders(
            actions in proptest::collection::vec(0u8..3, 1..10)
        ) {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let raw = b"decoder reservation lifecycle".to_vec();
                let (upstream, files) = zstd_feed(&raw);
                let key = raw_key_for(&raw);
                let size = Some(SignedNarSize::from_verified_narinfo(raw.len() as u64));
                for action in actions.into_iter().chain([2]) {
                    let (tx, rx) = tokio::sync::mpsc::channel::<Chunk>(1);
                    *files.body.lock().unwrap() = Some(rx);
                    let response = upstream.resolve(&key, size).await.unwrap();
                    assert_eq!(response.status, 200);
                    assert_eq!(upstream.decoders.available_permits(), MAX_RAW_DECODERS - 1);
                    match action {
                        0 => {
                            drop(response);
                            tokio::time::timeout(Duration::from_secs(5), tx.closed()).await.unwrap();
                        }
                        1 => {
                            drop(tx);
                            body_of(response).await.expect_err("premature EOF");
                        }
                        _ => {
                            tx.send(Ok(Bytes::from(zstd_of(&raw)))).await.unwrap();
                            drop(tx);
                            assert_eq!(body_of(response).await.unwrap(), raw);
                        }
                    }
                    let all = tokio::time::timeout(Duration::from_secs(5), upstream.decoders.clone()
                        .acquire_many_owned(MAX_RAW_DECODERS as u32)).await
                        .expect("decoder reservation leak").unwrap();
                    drop(all);
                }
            });
        }
    }

    #[tokio::test]
    async fn security_sec58_empty_zstd_frames_cannot_pin_decoders() {
        let raw = nar();
        let (upstream, files) = zstd_feed(&raw);
        let key = raw_key_for(&raw);
        let size = Some(SignedNarSize::from_verified_narinfo(raw.len() as u64));
        let empty = Bytes::from(zstd_of(&[]));
        assert!(!empty.is_empty());
        let mut streams = Vec::new();
        for _ in 0..MAX_RAW_DECODERS {
            let (tx, rx) = tokio::sync::mpsc::channel::<Chunk>(1);
            *files.body.lock().unwrap() = Some(rx);
            let response = upstream.resolve(&key, size).await.unwrap();
            assert_eq!(response.status, 200);
            let frame = empty.clone();
            let producer = tokio::spawn(async move {
                let mut sent = 0;
                while tx.send(Ok(frame.clone())).await.is_ok() {
                    sent += 1;
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                sent
            });
            streams.push((response, producer));
        }
        assert_eq!(upstream.decoders.available_permits(), 0);
        tokio::time::timeout(Duration::from_secs(3), async {
            for (response, producer) in streams {
                body_of(response).await.expect_err("decoded no NAR");
                assert!(producer.await.unwrap() > CHANNEL_DEPTH);
            }
            let available = upstream
                .decoders
                .clone()
                .acquire_many_owned(MAX_RAW_DECODERS as u32)
                .await
                .unwrap();
            drop(available);
        })
        .await
        .expect("empty zstd frames kept raw decoders busy without output");
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        tx.send(Ok(Bytes::from(zstd_of(&raw)))).await.unwrap();
        drop(tx);
        *files.body.lock().unwrap() = Some(rx);
        let response = upstream.resolve(&key, size).await.unwrap();
        assert_eq!(body_of(response).await.unwrap(), raw);
    }

    #[tokio::test]
    async fn security_sec58_downstream_backpressure_pauses_decoder_clock() {
        let raw = nar();
        let (upstream, files) = zstd_feed(&raw);
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        *files.body.lock().unwrap() = Some(rx);
        let size = SignedNarSize::from_verified_narinfo(raw.len() as u64);
        let response = upstream
            .resolve(&raw_key_for(&raw), Some(size))
            .await
            .unwrap();
        // Fill the decoded channel before offering the final frame. The
        // decoder cannot continue until the client starts draining the body.
        let split = raw.len() - 1;
        tx.send(Ok(Bytes::from(zstd_of(&raw[..split]))))
            .await
            .unwrap();
        tokio::time::sleep(upstream.decoder_idle * 2).await;
        tx.send(Ok(Bytes::from(zstd_of(&raw[split..]))))
            .await
            .unwrap();
        drop(tx);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), body_of(response))
                .await
                .unwrap()
                .unwrap(),
            raw
        );
    }

    #[tokio::test]
    async fn security_sec58_continuation_skipped_bytes_are_progress() {
        let raw = nar();
        let (upstream, files) = zstd_feed(&raw);
        let skip = 160_000;
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        *files.body.lock().unwrap() = Some(rx);
        let response = upstream
            .open(
                &raw_key_for(&raw),
                nar_hash(&raw),
                SignedNarSize::from_verified_narinfo(raw.len() as u64),
                skip as u64,
                None,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.status, 200);
        let feed = async {
            for frame in raw.chunks(16_000) {
                tx.send(Ok(Bytes::from(zstd_of(frame)))).await.unwrap();
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
            drop(tx);
        };
        let (body, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(body_of(response), feed)
        })
        .await
        .expect("continuation hung");
        assert_eq!(body.unwrap(), raw[skip..]);
    }

    #[tokio::test]
    async fn security_sec40_disconnect_drops_pending_continuation_after_headers() {
        let raw = nar();
        let (feed_tx, feed_rx) = tokio::sync::mpsc::channel::<Chunk>(1);
        let upstream = Arc::new(UpstreamRawNar::new(
            Arc::new(Narinfos {
                body: Some(upstream_narinfo(&raw, "nar/f.nar", "none")),
                asked: Mutex::new(Vec::new()),
            }),
            Arc::new(FeedingFile {
                token: "f.nar".into(),
                body: Mutex::new(Some(feed_rx)),
            }),
            catalog_for(&raw),
            Arc::new(Peer::Fails),
        ));
        let mut bounded = BoundedRawPeer::new(Arc::new(Peer::StallsAfter(Vec::new())), upstream);
        bounded.body_idle = Duration::from_millis(10);
        let response = bounded
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .unwrap();
        let mut body = response.body;
        tokio::time::timeout(Duration::from_secs(5), async {
            for bytes in raw[..200].chunks(100) {
                feed_tx
                    .send(Ok(Bytes::copy_from_slice(bytes)))
                    .await
                    .unwrap();
            }
            let frame = body.frame().await.unwrap().unwrap();
            assert!(frame.data_ref().is_some_and(|d| !d.is_empty()));
        })
        .await
        .expect("continuation must be serving data");
        drop(body);
        tokio::time::timeout(Duration::from_secs(2), feed_tx.closed())
            .await
            .expect("client disconnect left the continuation reading upstream");
    }

    /// A hang-up while the peer body stalls opens no upstream request: the continuation
    /// selects against the client's receiver closure and ends the driver at once. Old code:
    /// the stalled peer still hit its body-idle bound and the upstream was asked after the
    /// client was gone.
    #[tokio::test]
    async fn a_client_hang_up_while_the_peer_stalls_opens_no_upstream_request() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let upstream = Arc::new(UpstreamRawNar::new(
            narinfo.clone(),
            Arc::new(files),
            catalog_for(&raw),
            Arc::new(Peer::Fails),
        ));
        let mut bounded = BoundedRawPeer::new(Arc::new(Peer::StallsAfter(Vec::new())), upstream);
        bounded.body_idle = Duration::from_millis(50);
        let response = bounded
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("peer headers");
        drop(response.body); // the client hangs up before any body byte
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            narinfo.asked.lock().unwrap().is_empty(),
            "the upstream was asked although the client hung up"
        );
    }

    /// A NAR whose every known holder fails liveness (it died between its narinfo and this
    /// NAR request) skips the peer grace: the upstream serves at once, at t=0. Old code:
    /// the frozen holder was given its full headers bound before the hedge started.
    /// The down-holder hedge is immediate BY DESIGN, not RTT-derived: even a holder whose
    /// measured RTT would buy a long grace is hedged at once when every known holder is
    /// down (liveness outranks patience).
    #[tokio::test]
    async fn a_known_down_holder_is_hedged_to_the_upstream_at_once() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let upstream = Arc::new(UpstreamRawNar::new(
            narinfo,
            Arc::new(files),
            catalog_for(&raw),
            Arc::new(Peer::Fails),
        ));
        let bounded = BoundedRawPeer::new(Arc::new(Peer::Hangs), upstream)
            .with_usable_holders(Arc::new(|_: &[u8; 32]| Some(0)))
            .with_hedge_rtt(Arc::new(|_| Some(Duration::from_millis(750))));
        let started = std::time::Instant::now();
        let response = bounded
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("served");
        assert_eq!(response.status, 200);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "the known-down holder still cost its peer grace ({:?})",
            started.elapsed()
        );
        assert_eq!(body_of(response).await.unwrap(), raw);
    }

    /// A live holder keeps the peer its grace: the peer serves and the upstream is never
    /// asked (the privacy rule - the upstream only after the LAN could not serve).
    #[tokio::test]
    async fn a_live_holder_keeps_its_peer_grace() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let upstream = Arc::new(UpstreamRawNar::new(
            narinfo.clone(),
            Arc::new(files),
            catalog_for(&raw),
            Arc::new(Peer::Fails),
        ));
        // No holder RTT is wired: the unmeasured 1 s default bound (the RTT-derived
        // tests cover the measured case).
        let bounded = BoundedRawPeer::new(
            Arc::new(Peer::SendsAfter(
                RAW_PEER_HEADERS_WITHIN - Duration::from_millis(300),
                chunks_of(&raw),
            )),
            upstream,
        )
        .with_usable_holders(Arc::new(|_: &[u8; 32]| Some(1)));
        let response = bounded
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("peer serves within its grace");
        assert_eq!(body_of(response).await.unwrap(), raw);
        assert!(
            narinfo.asked.lock().unwrap().is_empty(),
            "the upstream was asked although a live holder serves"
        );
    }

    /// The projection rule itself: no bytes, no measurement window, or an unmeasured
    /// upstream never decides; a trickle of bytes over a long window does.
    #[test]
    fn later_than_upstream_needs_bytes_and_a_measured_window() {
        let upstream = Some(30);
        // Unmeasured upstream: never later (the peer keeps the NAR).
        assert!(!peer_later_than_upstream(
            Duration::from_secs(5),
            1_000,
            199_000,
            None
        ));
        // No bytes yet: no rate.
        assert!(!peer_later_than_upstream(
            Duration::from_secs(5),
            0,
            200_000,
            upstream
        ));
        // One chunk out of a socket buffer, before the upstream would even finish: not judged.
        assert!(!peer_later_than_upstream(
            Duration::from_millis(5),
            1_000,
            199_000,
            upstream
        ));
        // The 900 ms trickle of 1 KB: a projected finish far past the estimate.
        assert!(peer_later_than_upstream(
            Duration::from_millis(900),
            1_000,
            199_000,
            upstream
        ));
        // A healthy body: 199_000 bytes in 900 ms projects 4 ms - not later.
        assert!(!peer_later_than_upstream(
            Duration::from_millis(900),
            199_000,
            1_000,
            upstream
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn arriving_final_leaf_needs_no_upstream_continuation() {
        use peer_fabric::transfer_stats::{Sample, TransferStats, UPSTREAM};

        let raw = &nar()[..128 * 1024];
        let chunks = raw.chunks(64 * 1024).map(<[u8]>::to_vec).collect();
        let mut source = bounded(Peer::Trickles(Duration::from_millis(120), chunks), raw);
        source.body_idle = Duration::from_secs(1);
        let origin = Arc::new(Narinfos {
            body: Some(upstream_narinfo(raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let stats = Box::leak(Box::new(TransferStats::new()));
        stats.record(
            UPSTREAM,
            Sample {
                ttfb_ms: 10,
                bytes: 1_000_000,
                total_ms: 110,
            },
        );
        let upstream = Arc::get_mut(&mut source.upstream).unwrap();
        upstream.stats = stats;
        upstream.narinfo = origin.clone();
        let response = source
            .resolve(
                &raw_key_for(raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .unwrap();
        let (got, end) = delivered(response).await;
        assert!(
            origin.asked.lock().unwrap().is_empty(),
            "started an upstream lookup after the last peer leaf arrived"
        );
        end.unwrap();
        assert_eq!(got, raw);
    }

    /// A peer that trickles - one 1 KB chunk every 900 ms, just inside the 1 s body-gap
    /// bound - is replaced by the upstream once its projected finish is later than the
    /// upstream's measured estimate, within that estimate. Old rule: only the gap bound
    /// decided, and a trickle under it was never replaced (this 200 KB NAR would take 3
    /// minutes from the peer).
    #[tokio::test(start_paused = true)]
    async fn a_trickling_peer_is_replaced_by_the_upstream() {
        let raw = nar();
        // A measured upstream: 10 ms TTFB at 10 MB/s, so the 200 KB NAR is ~30 ms of it.
        peer_fabric::transfer_stats::global().record(
            peer_fabric::transfer_stats::UPSTREAM,
            peer_fabric::transfer_stats::Sample {
                ttfb_ms: 10,
                bytes: 1_000_000,
                total_ms: 110,
            },
        );
        let chunks: Vec<Vec<u8>> = raw.chunks(1_000).map(<[u8]>::to_vec).collect();
        let mut bounded = bounded(Peer::Trickles(Duration::from_millis(900), chunks), &raw);
        bounded.body_idle = Duration::from_millis(1_200);
        let started = tokio::time::Instant::now();
        let response = bounded
            .resolve(
                &raw_key_for(&raw),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .expect("peer headers");
        let (got, end) = delivered(response).await;
        end.expect("the whole NAR once");
        assert_eq!(got, raw);
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "the trickle was served by the peer ({:?}) instead of being replaced by \
             the upstream",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn non_raw_keys_pass_straight_through() {
        let raw = nar();
        let key = NarKey::SignedNarHash {
            hash: NarHash::new(nar_hash(&raw).to_string()),
            upstream_hint: NarPathToken::new("f.nar.zst"),
            transport: NarinfoTransport {
                compression: NarCompression::Compressed,
            },
        };
        let narinfo = Arc::new(Narinfos {
            body: None,
            asked: Mutex::new(Vec::new()),
        });
        let upstream = UpstreamRawNar::new(
            narinfo.clone(),
            Arc::new(Peer::Fails),
            catalog_for(&raw),
            Arc::new(Files {
                token: "f.nar.zst".into(),
                file: b"compressed".to_vec(),
            }),
        );
        let response = upstream
            .resolve(
                &key,
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            )
            .await
            .unwrap();
        assert_eq!(body_of(response).await.unwrap(), b"compressed");
        assert!(narinfo.asked.lock().unwrap().is_empty());
    }

    // ---- Stateful / sequence property tests (honour PROPTEST_CASES) ---------

    struct ScriptedChunksBody {
        chunks: std::collections::VecDeque<Bytes>,
        stall_at_end: bool,
    }

    impl Body for ScriptedChunksBody {
        type Data = Bytes;
        type Error = io::Error;

        fn poll_frame(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
            let this = self.get_mut();
            if let Some(chunk) = this.chunks.pop_front() {
                Poll::Ready(Some(Ok(Frame::data(chunk))))
            } else if this.stall_at_end {
                Poll::Pending
            } else {
                Poll::Ready(None)
            }
        }
    }

    fn split_by_schedule(bytes: &[u8], schedule: &[usize], allow_empty: bool) -> Vec<Bytes> {
        let mut out = Vec::new();
        let mut offset = 0usize;
        let mut step = 0usize;
        let mut zero_streak = 0usize;
        while offset < bytes.len() {
            let want = schedule[step % schedule.len()];
            step += 1;
            if want == 0 {
                if allow_empty {
                    out.push(Bytes::new());
                }
                zero_streak += 1;
                if zero_streak >= schedule.len() {
                    // Schedule of all zeros: deliver remaining bytes so progress is guaranteed.
                    out.push(Bytes::copy_from_slice(&bytes[offset..]));
                    break;
                }
                continue;
            }
            zero_streak = 0;
            let end = (offset + want).min(bytes.len());
            out.push(Bytes::copy_from_slice(&bytes[offset..end]));
            offset = end;
        }
        if allow_empty && bytes.is_empty() && schedule.contains(&0) {
            out.push(Bytes::new());
        }
        out
    }

    struct ScriptedPeer(Mutex<Option<ScriptedChunksBody>>);

    #[async_trait]
    impl NarSource for ScriptedPeer {
        async fn resolve(
            &self,
            _: &NarKey,
            _: Option<SignedNarSize>,
        ) -> Result<UpstreamResponse, SourceError> {
            let body = self
                .0
                .lock()
                .unwrap()
                .take()
                .expect("scripted peer resolved once");
            Ok(UpstreamResponse {
                status: 200,
                headers: http::HeaderMap::new(),
                body: body.boxed(),
                source: None,
            })
        }
    }

    #[test]
    fn prop_verified_raw_body_arbitrary_chunking_verifies_and_ends_authoritatively() {
        use proptest::prelude::*;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let strategy = (
            prop::collection::vec(any::<u8>(), 0..=4096),
            prop::collection::vec(0usize..=512, 1..=16),
        );
        crate::prop_support::runner()
            .run(&strategy, |(raw, schedule)| {
                let chunks = split_by_schedule(&raw, &schedule, true);
                let inner = ScriptedChunksBody {
                    chunks: chunks.into(),
                    stall_at_end: false,
                }
                .boxed();
                let resp = verified(
                    UpstreamResponse {
                        status: 200,
                        headers: http::HeaderMap::new(),
                        body: inner,
                        source: None,
                    },
                    nar_hash(&raw),
                    raw.len() as u64,
                );
                rt.block_on(async {
                    let mut body = resp.body;
                    let mut out = Vec::with_capacity(raw.len());
                    while let Some(frame) = body.frame().await {
                        let data = frame
                            .map_err(|e| TestCaseError::fail(format!("valid NAR failed: {e}")))?
                            .into_data()
                            .expect("data frame");
                        out.extend_from_slice(&data);
                        if out.len() == raw.len() {
                            prop_assert!(
                                body.is_end_stream(),
                                "final chunk must end stream authoritatively"
                            );
                        } else {
                            prop_assert!(!body.is_end_stream());
                        }
                    }
                    prop_assert_eq!(out, raw);
                    prop_assert!(body.is_end_stream());
                    Ok(())
                })
            })
            .unwrap();
    }

    #[test]
    fn prop_verified_raw_body_rejects_any_single_byte_corruption() {
        use proptest::prelude::*;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let strategy = (
            prop::collection::vec(any::<u8>(), 1..=4096),
            any::<prop::sample::Index>(),
            1u8..=255,
            prop::collection::vec(0usize..=512, 1..=16),
        );
        crate::prop_support::runner()
            .run(&strategy, |(raw, at, xor, schedule)| {
                let mut corrupt = raw.clone();
                let offset = at.index(corrupt.len());
                corrupt[offset] ^= xor;
                let chunks = split_by_schedule(&corrupt, &schedule, true);
                let inner = ScriptedChunksBody {
                    chunks: chunks.into(),
                    stall_at_end: false,
                }
                .boxed();
                let resp = verified(
                    UpstreamResponse {
                        status: 200,
                        headers: http::HeaderMap::new(),
                        body: inner,
                        source: None,
                    },
                    nar_hash(&raw),
                    raw.len() as u64,
                );
                rt.block_on(async {
                    let mut body = resp.body;
                    let mut got = Vec::new();
                    let mut err = None;
                    while let Some(frame) = body.frame().await {
                        match frame {
                            Ok(f) => got.extend_from_slice(&f.into_data().unwrap_or_default()),
                            Err(e) => {
                                err = Some(e);
                                break;
                            }
                        }
                    }
                    prop_assert!(
                        err.is_some(),
                        "1-byte corruption at offset {offset} of {} bytes must be rejected",
                        raw.len()
                    );
                    prop_assert!(
                        got.len() < raw.len(),
                        "corruption must be rejected before full delivery ({} of {} bytes)",
                        got.len(),
                        raw.len()
                    );
                    prop_assert!(body.is_end_stream());
                    Ok(())
                })
            })
            .unwrap();
    }

    #[test]
    fn prop_bounded_raw_peer_mid_body_continuation_is_byte_identical() {
        use proptest::prelude::*;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        let strategy = (
            prop::collection::vec(any::<u8>(), 1..=4096),
            any::<prop::sample::Index>(),
            prop::collection::vec(0usize..=512, 1..=12),
            0u8..3,
            prop::option::of((any::<prop::sample::Index>(), 1u8..=255)),
        );
        crate::prop_support::runner()
            .run(
                &strategy,
                |(raw, stall_idx, schedule, codec_choice, corrupt_prefix)| {
                    let stall_at = stall_idx.index(raw.len() + 1);
                    let mut prefix = raw[..stall_at].to_vec();
                    let first_nonempty_len = split_by_schedule(&prefix, &schedule, false)
                        .first()
                        .map_or(0, Bytes::len);
                    let (prefix_corrupted, corrupt_in_first_chunk) =
                        if let Some((at, xor)) = corrupt_prefix
                            && stall_at > 0
                        {
                            let idx = at.index(stall_at);
                            prefix[idx] ^= xor;
                            (true, idx < first_nonempty_len)
                        } else {
                            (false, false)
                        };
                    let prefix_chunks = split_by_schedule(&prefix, &schedule, true);
                    let single_full_chunk = stall_at == raw.len()
                        && prefix_chunks.iter().filter(|c| !c.is_empty()).count() == 1;
                    let (url, compression, file_bytes) = match codec_choice {
                        0 => ("nar/f.nar", "none", raw.clone()),
                        1 => ("nar/f.nar.zst", "zstd", zstd_of(&raw)),
                        _ => ("nar/f.nar.xz", "xz", xz_of(&raw)),
                    };
                    let token = url.strip_prefix("nar/").unwrap().to_owned();
                    let narinfo = Arc::new(Narinfos {
                        body: Some(upstream_narinfo(&raw, url, compression)),
                        asked: Mutex::new(Vec::new()),
                    });
                    let files = Files {
                        token,
                        file: file_bytes,
                    };
                    static PROP_STATS: std::sync::OnceLock<
                        peer_fabric::transfer_stats::TransferStats,
                    > = std::sync::OnceLock::new();
                    let stats = PROP_STATS.get_or_init(peer_fabric::transfer_stats::TransferStats::new);
                    let upstream = Arc::new(
                        UpstreamRawNar::new(
                            narinfo.clone(),
                            Arc::new(files),
                            catalog_for(&raw),
                            Arc::new(Peer::Fails),
                        )
                        .with_stats(stats),
                    );
                    let peer = Arc::new(ScriptedPeer(Mutex::new(Some(ScriptedChunksBody {
                        chunks: prefix_chunks.into(),
                        stall_at_end: true,
                    }))));
                    let mut bounded = BoundedRawPeer::new(peer, upstream);
                    bounded.body_idle = Duration::from_millis(50);

                    rt.block_on(async {
                        let response = bounded
                            .resolve(&raw_key_for(&raw), Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)))
                            .await
                            .map_err(|e| TestCaseError::fail(format!("resolve failed: {e}")))?;
                        prop_assert_eq!(response.status, 200);
                        let mut body = response.body;
                        let mut got = Vec::new();
                        let mut end: Result<(), io::Error> = Ok(());
                        while let Some(frame) = body.frame().await {
                            match frame {
                                Ok(f) => {
                                    let data = f.into_data().expect("data frame");
                                    got.extend_from_slice(&data);
                                    if !prefix_corrupted {
                                        if got.len() == raw.len() {
                                            prop_assert!(
                                                body.is_end_stream(),
                                                "continuation must end authoritatively at final chunk"
                                            );
                                        } else {
                                            prop_assert!(!body.is_end_stream());
                                        }
                                    }
                                }
                                Err(e) => {
                                    end = Err(e);
                                    break;
                                }
                            }
                        }
                        if corrupt_in_first_chunk {
                            // First chunk is always forwarded before rate projection can switch
                            // to upstream, so corruption there must always be rejected early.
                            prop_assert!(
                                end.is_err(),
                                "corrupted first peer chunk before stall at {stall_at} must fail"
                            );
                            prop_assert!(
                                got.len() < raw.len(),
                                "corrupted prefix must fail before delivering full NAR"
                            );
                        } else if prefix_corrupted {
                            // Later corruption either gets forwarded and rejected before completion,
                            // or rate projection cuts off the peer earlier and upstream delivers
                            // the uncorrupted bytes - never a clean delivery of corrupt bytes.
                            match end {
                                Err(_) => prop_assert!(got.len() < raw.len()),
                                Ok(()) => prop_assert_eq!(&got, &raw),
                            }
                        } else {
                            end.map_err(|e| {
                                TestCaseError::fail(format!(
                                    "continuation at offset {stall_at}/{} failed: {e}",
                                    raw.len()
                                ))
                            })?;
                            prop_assert_eq!(&got, &raw);
                            prop_assert!(body.is_end_stream());
                            if single_full_chunk {
                                prop_assert!(
                                    narinfo.asked.lock().unwrap().is_empty(),
                                    "peer sending full NAR before stalling must not ask upstream"
                                );
                            }
                        }
                        Ok(())
                    })
                },
            )
            .unwrap();
    }
}
