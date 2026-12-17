//! [`PeerFabricNarSource`] - a [`NarSource`] that resolves a NAR through ANY
//! [`PeerFabric`]: DISCOVER a provider via the fabric's [`ProviderDirectory`], then FETCH
//! the raw NAR from it over the fabric's [`NarTransfer`], gate-1 BLAKE3-verified, URL-less
//! and keyed on the signed content identity.
//!
//! ## Stack-neutral by construction (TASK-146)
//!
//! This is the generalization of the former `daemon::source_libp2p::Libp2pNarSource`. That
//! type was ALREADY generic over `Arc<dyn PeerFabric>` - only its *construction* named
//! `fabric_libp2p`. Moving the type here (into the peer-fabric-only `daemon-core`) makes the
//! decentralized content path a property of the SEAM, not of any one backend: a
//! backend binary (today `daemon-libp2p`, constructing a `Libp2pFabric`) wraps its running
//! fabric in this one source. The per-backend
//! connectivity/bootstrap wiring stays in each binary; only the intention (discover, then
//! fetch behind the frozen [`NarSource`] seam) lives here.
//!
//! ## The flow (matching the FROZEN recipe)
//!
//! ```text
//!   NarSource::resolve(NarKey::SignedNarHash{ hash })
//!     -> NarHashKey::try_from(hash)                 (canonical 32-byte sha256 NarHash)
//!     -> ContentKey::derive_from_signed_nar_hash    (FROZEN peer-fabric content.rs recipe)
//!     -> fabric.provider_directory().find_providers(ContentKey)   (the DHT, NOT injected)
//!     -> pick a ProviderRecord: its provider NodeId, content Blake3Digest + offers
//!     -> for each offer: fabric.transfer(offer.tag()).fetch(content, offer, size, envelope)
//!         (WHERE the provider is dialable is resolved INSIDE the fabric before dialing;
//!         DialInfo never reaches this serving layer; gate-1 BLAKE3 verify lives INSIDE the
//!         transfer, so a lying holder fails closed and the next offer/record is tried)
//!     -> hand the raw NAR up; Nix re-verifies sig + sha256==NarHash (gate 2, the TCB)
//! ```
//!
//! ## The two gates (unchanged from the seam's contract)
//!
//!   1. Transport-integrity gate (BLAKE3) - owned by the [`NarTransfer`] impl: the bytes
//!      MUST hash to the record's `content` [`Blake3Digest`] or the fetch fails closed and
//!      the next offer/record is tried. This layer re-checks nothing the transfer checked.
//!   2. Trust gate (sha256 == NarHash) - owned by NIX, downstream. The daemon stays OUTSIDE
//!      the TCB: wrong bytes that somehow slipped gate 1 yield a failed build + retry.
//!
//! ## Miss / fallback discipline (S2)
//!
//! A key whose narinfo transport is not the raw NAR (passed through as-is, e.g. `xz`) is
//! refused before any lookup (figures/warm-frozen-peer-nar-path.svg): Nix asked for
//! upstream's compressed file, which no peer holds.
//!
//! A discovery [`Lookup::Miss`]/[`Lookup::Unavailable`], and an exhausted offer set, all
//! fold to a fast [`SourceError::Unreachable`] - the clean signal a
//! [`crate::discovery::FallbackNarSource`] turns into an upstream fetch. A provider over the
//! signed NarSize ([`TransferError::TooLarge`]) is one bad offer: the next is tried. A size
//! abort against the local bound when no signed NarSize is known is the ONE exception: it
//! PROPAGATES as [`SourceError::TooLarge`] (never papered over by upstream fallback).

use std::io;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;
use std::task::{Context, Poll};

use async_trait::async_trait;
use bytes::Bytes;
use http::HeaderMap;
use http_body::{Body, Frame};
use http_body_util::BodyExt;
use peer_fabric::{
    ContentKey, DiscoveryBudget, Lookup, NarStream, PeerFabric, SafetyEnvelope, SignedNarSize,
    TransferError,
};

use crate::claim::NarHashKey;
use crate::rewrite::RawServeDecision;
use crate::source::{NarCompression, NarKey, NarSource, SourceError, UpstreamResponse};

/// A [`NarSource`] backed by any [`PeerFabric`]: discover via the directory, fetch over the
/// fabric's NAR transfer. Holds the fabric as `Arc<dyn PeerFabric>` (the seam, not a
/// concrete backend) plus the mechanism bounds the two consultations run under.
pub struct PeerFabricNarSource {
    fabric: Arc<dyn PeerFabric>,
    /// The bound on a `find_providers` consultation (deadline + peer cap).
    discovery_budget: DiscoveryBudget,
    /// The fetch time envelope (dial / body-idle / total) handed to each transfer.
    envelope: SafetyEnvelope,
    /// The runtime metrics registry (TASK-240 AC#5). This is the SINGLE discovery-outcome
    /// recording boundary: the typed miss/unavailable/found + holder count is emitted here, NEVER
    /// in the paired [`PeerFabricRawServe`] narinfo probe (which consults the same directory), so
    /// one logical request cannot double-count. `None` in a unit test that does not observe.
    metrics: Option<Arc<crate::observ::RuntimeMetrics>>,
}

impl PeerFabricNarSource {
    /// False once every LAN peer that lists `nar_hash` is down. Without holdings
    /// knowledge, or with nobody listing it yet, a holder may still exist.
    fn a_listed_holder_lives(&self, nar_hash: &[u8; 32]) -> bool {
        self.fabric.known_holders(nar_hash).is_none_or(|holders| {
            no_listed_holder_is_down(&holders, |h| self.fabric.peer_usable(h))
        })
    }

    /// A source discovering + fetching through `fabric`, under the given bounds. The
    /// composition root (TASK-120) owns the numbers; this only enforces them.
    pub fn new(
        fabric: Arc<dyn PeerFabric>,
        discovery_budget: DiscoveryBudget,
        envelope: SafetyEnvelope,
    ) -> Self {
        PeerFabricNarSource {
            fabric,
            discovery_budget,
            envelope,
            metrics: None,
        }
    }

    /// Attach the runtime metrics registry so this source records its discovery outcomes + peer
    /// serves (TASK-240). The composition root ([`crate::run`]) wires it; unit tests omit it.
    pub fn with_metrics(mut self, metrics: Arc<crate::observ::RuntimeMetrics>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    /// Record a typed discovery outcome if a metrics registry is attached (no-op otherwise).
    fn record(&self, outcome: crate::operator::LookupOutcome, holders: Option<u32>) {
        if let Some(m) = &self.metrics {
            m.record_lookup(outcome, holders);
        }
    }
}

/// The daemon-side forwarding depth between the fabric's metered verified-leaf handoff and the
/// HTTP body. One (rendezvous+1) keeps the extra resident bytes to at most a small, constant
/// number of leaves - O(1) in NarSize, the AC#2 size-INDEPENDENCE property - rather than an
/// unbounded queue. The fabric's own [`peer_fabric::InflightMeter`]-bounded channel is the
/// primary bound; this hop only bridges the non-`Sync` [`NarStream`] to the `Send + Sync` body.
const DAEMON_BODY_FORWARD_DEPTH: usize = 1;

/// An [`http_body::Body`] that streams BLAKE3-verified NAR leaves from a [`NarStream`] into the
/// HTTP response instead of buffering the whole NAR (TASK-62 AC#6), so fetcher RSS decouples
/// from NarSize (AC#5) and the client's first byte overlaps the transfer (AC#1).
///
/// Because a `NarStream` is `Send` but not `Sync` (its `async_trait` pull future is `Send`-only)
/// while the daemon's [`NarBody`] must be `Send + Sync`, a spawned driver owns the stream and
/// forwards each verified leaf across a bounded `tokio::sync::mpsc` channel; the body holds only
/// the `Send + Sync` receiver.
///
/// Failure semantics (AC#3): a mid-body `Err` from the stream is forwarded as a body error, so
/// the Nix client sees a TRUNCATED NAR under the committed `200` and retries the next
/// substituter (the empirically-confirmed cross-substituter retry) - never a wrong byte (gate 1
/// held per leaf; gate 2 sha256==NarHash is Nix's). Clean EOF ends the body.
///
/// Teardown (AC#7): dropping this body - a HEAD (the server never polls the body), a client
/// disconnect, a cancellation - drops the receiver; the driver's next `send` then fails, it
/// stops pulling and drops the `NarStream`, whose backend `Drop` aborts the peer producer.
/// Every leaf still charged in the fabric's in-flight meter is released by its per-leaf drop
/// guard on that teardown, so `meter.current()` returns to 0 (the release oracle for
/// HEAD/disconnect/abort lives with the fabric-libp2p streaming oracles).
struct NarStreamBody {
    rx: tokio::sync::mpsc::Receiver<Result<(Bytes, bool), io::Error>>,
    ended: bool,
}

impl NarStreamBody {
    fn new(mut stream: NarStream) -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel(DAEMON_BODY_FORWARD_DEPTH);
        tokio::spawn(async move {
            // Hold one verified chunk so clean EOF from `NarStream` marks that
            // final chunk authoritatively, without inferring completion from
            // declared length. A pending `Err` flushes the held verified prefix
            // with `is_last = false` and then delivers the error.
            let mut pending: Option<Bytes> = None;
            loop {
                let next = tokio::select! {
                    _ = tx.closed() => return,
                    chunk = stream.next_chunk() => chunk,
                };
                match next {
                    Some(Ok(data)) if data.is_empty() => continue,
                    Some(Ok(data)) => {
                        if let Some(prev) = pending.replace(data)
                            && tx.send(Ok((prev, false))).await.is_err()
                        {
                            // The body was dropped (HEAD / client disconnect / cancellation): stop
                            // pulling. Dropping `stream` here aborts the peer producer (AC#7 teardown).
                            return;
                        }
                    }
                    Some(Err(err)) => {
                        if let Some(prev) = pending.take()
                            && tx.send(Ok((prev, false))).await.is_err()
                        {
                            return;
                        }
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                    None => {
                        if let Some(last) = pending.take() {
                            let _ = tx.send(Ok((last, true))).await;
                        }
                        return;
                    }
                }
            }
            // `stream` drops here on every exit path -> the backend producer is aborted.
        });
        Self { rx, ended: false }
    }
}

impl Body for NarStreamBody {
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
        match this.rx.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            // A verified leaf, or a TERMINAL mid-body error (Nix then retries the next
            // substituter); either is forwarded verbatim to the HTTP body.
            Poll::Ready(Some(Ok((bytes, is_last)))) => {
                if is_last {
                    this.ended = true;
                }
                Poll::Ready(Some(Ok(Frame::data(bytes))))
            }
            Poll::Ready(Some(Err(error))) => {
                this.ended = true;
                Poll::Ready(Some(Err(error)))
            }
            // Clean EOF (driver finished and dropped the sender).
            Poll::Ready(None) => {
                this.ended = true;
                Poll::Ready(None)
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.ended
    }
}

/// Wrap a verified-leaf [`NarStream`] in the uniform seam response (a committed `200` plus the
/// AC#4 framing), streaming its leaves into the HTTP body. Gate 2 (sha256==NarHash) is Nix's,
/// downstream.
///
/// AC#4 framing: on the CORRELATED path (`expected_size` is `Some` - the signed NarSize is
/// known and the header already agreed with it) the response carries `Content-Length ==` the
/// declared RawNarV1 size; on the cold-start `None` path there is NO `Content-Length`, so the
/// body is chunked. `declared_size` is UNCOMPRESSED RawNarV1 bytes, never a compressed FileSize.
fn streaming_response(
    stream: NarStream,
    expected_size: Option<SignedNarSize>,
    source: String,
) -> UpstreamResponse {
    let mut headers = HeaderMap::new();
    if let Some(signed_size) = expected_size {
        // AC#4 (correlated path): Content-Length is the SIGNED NarSize (the authoritative
        // uncompressed RawNarV1 byte count), NOT the collected/declared length. On the libp2p
        // path these already agree (read_nar_header enforces raw_size == expected_size). On the
        // BUFFERING default adapter (iroh/fake, `from_collected`) they can diverge - emitting the
        // signed size means a short collected body is seen by the Nix client as a truncation and
        // refetched, upholding the stack-neutral size-agreement contract rather than advertising
        // a wrong (shorter) length. Nix gate-2 (sha256==NarHash) backstops correctness either way.
        headers.insert(http::header::CONTENT_LENGTH, signed_size.get().into());
    }
    // Cold-start `None` path: no Content-Length -> chunked transfer-encoding.
    UpstreamResponse {
        status: 200,
        headers,
        body: NarStreamBody::new(stream).boxed(),
        source: Some(source),
    }
}

#[async_trait]
impl NarSource for PeerFabricNarSource {
    async fn resolve(
        &self,
        key: &NarKey,
        expected_size: Option<SignedNarSize>,
    ) -> Result<UpstreamResponse, SourceError> {
        // The p2p path resolves ONLY the signed-NarHash key. An UpstreamPath is the
        // wave-1 cold-start fallback (a raw URL) a URL-less p2p source cannot serve -
        // reject it so the serving layer falls back to HTTP.
        //
        // A peer holds only the RAW NAR, so it may serve only a key whose narinfo says
        // `Compression: none` (the to_raw rewrite, or an upstream raw narinfo). A narinfo
        // passed through as-is points Nix at upstream's compressed file: raw bytes under it
        // fail Nix's FileHash/Compression check, so refuse before any lookup and let the
        // caller go straight upstream. Checked here, at the only producer of peer bytes, so
        // the invariant holds whatever composes this source.
        let hash = match key {
            NarKey::SignedNarHash {
                hash, transport, ..
            } if transport.compression == NarCompression::Raw => hash,
            NarKey::SignedNarHash { transport, .. } => {
                return Err(SourceError::Unreachable(format!(
                    "narinfo transport is {:?}, not the raw NAR: no p2p lookup",
                    transport.compression
                )));
            }
            NarKey::UpstreamPath(_) => {
                return Err(SourceError::Unreachable(
                    "a p2p source cannot resolve an UpstreamPath (no URL)".to_string(),
                ));
            }
        };

        // Canonicalise the loose seam NarHash to its 32 raw sha256 bytes, then derive the
        // FROZEN discovery ContentKey. A non-canonical seam value cannot be a p2p key, so
        // it is a clean miss the caller falls back on (never a panic).
        let canonical = NarHashKey::try_from(hash).map_err(|e| {
            SourceError::Unreachable(format!(
                "NarHash {} is not a canonical p2p key: {e}",
                hash.as_str()
            ))
        })?;
        let content_key = ContentKey::derive_from_signed_nar_hash(canonical.as_bytes());

        // lan-share holdings exchange: when every LAN peer that lists this NAR is down (a
        // frozen holder keeps its connection), fall back at once instead of waiting out the
        // discovery deadline. When no peer lists it, the holdings may just not be complete
        // yet (this node or a holder restarted, a holder not connected yet), so the
        // directory is asked: for a custom path it is the only source.
        if !self.a_listed_holder_lives(canonical.as_bytes()) {
            self.record(crate::operator::LookupOutcome::Miss, None);
            return Err(SourceError::Unreachable(format!(
                "no live LAN peer holds {content_key} (holdings)"
            )));
        }

        // Discovery must come from the directory: no directory axis means this fabric cannot
        // answer (a misconfiguration), not a healthy miss - fail closed to fallback.
        let directory = self.fabric.provider_directory().ok_or_else(|| {
            SourceError::Unreachable(
                "fabric exposes no provider directory (discovery axis disabled)".to_string(),
            )
        })?;

        // Exact-key directory lookup, through the BOUND choke-point (TASK-100 AC#4): a
        // record whose own key is not the queried `content_key` is DROPPED, so a hostile
        // adapter cannot hand this direct caller holders of a key it did not name.
        let lookup_started = std::time::Instant::now();
        let lookup = peer_fabric::find_providers_bound(
            directory.as_ref(),
            &content_key,
            &self.discovery_budget,
        );
        let Some(lookup) =
            while_alive(|| self.a_listed_holder_lives(canonical.as_bytes()), lookup).await
        else {
            self.record(crate::operator::LookupOutcome::Unavailable, None);
            return Err(SourceError::Unreachable(format!(
                "every LAN holder of {content_key} stopped answering during discovery"
            )));
        };
        let lookup_ms = u64::try_from(lookup_started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut records = match lookup {
            Lookup::Found(records) => records,
            // A healthy authoritative absence: fast, clean miss -> upstream fallback (S2).
            Lookup::Miss => {
                self.record(crate::operator::LookupOutcome::Miss, None);
                return Err(SourceError::Unreachable(format!(
                    "no provider holds {content_key} (directory miss)"
                )));
            }
            // Could-not-consult: NOT absence, but from the serving layer's view it is the
            // same fast fallback signal (never cached as a negative here).
            Lookup::Unavailable(why) => {
                self.record(crate::operator::LookupOutcome::Unavailable, None);
                return Err(SourceError::Unreachable(format!(
                    "directory unavailable for {content_key}: {why}"
                )));
            }
        };

        // Observability (fail-verbosely): the DHT answered with >= 1 record, so log the
        // DISCOVERY outcome BEFORE any fetch attempt - discovery is thus observable
        // independent of whether a subsequent fetch succeeds or misses (the miss diagnostic
        // below only fires on failure, so a clean success would otherwise leave discovery
        // unobserved). `records` is non-empty here (a `Found` with an empty vec never occurs).
        eprintln!(
            "daemon: discovered {} provider record(s) for {content_key} via kad",
            records.len()
        );

        // TASK-337: skip providers the fabric knows are down, and try the one expected to be
        // fastest first. A provider without samples is not "fastest": it sorts LAST, after
        // every measured one (it is still tried after them, and thereby becomes measured) -
        // ranking an unmeasured provider ahead of a known-slow one made every first contact
        // the directory's head.
        // Never this node itself: its own provider record outlives a path deleted from
        // the local store (Nix would not ask for a path it holds), and dialing ourselves is
        // a kad peer-routing miss that costs a failed attempt per NAR.
        let local = self.fabric.node_id();
        records.retain(|r| r.provider != local);
        if records.is_empty() {
            self.record(crate::operator::LookupOutcome::Miss, None);
            return Err(SourceError::Unreachable(format!(
                "no provider other than this node holds {content_key}"
            )));
        }
        let stats = peer_fabric::transfer_stats::global();
        records.retain(|r| self.fabric.peer_usable(&r.provider));
        records.sort_by_key(|r| {
            stats
                .estimate_ms(
                    &r.provider.to_hex(),
                    expected_size.map_or(0, |size| size.get()),
                )
                .unwrap_or(u64::MAX)
        });

        // Try each discovered provider's offers in order, returning the first gate-1
        // verified bytes. A per-offer failure (holder absent, integrity gate fired, dial
        // failed) is recorded and the next offer/record is tried - fail closed, try next.
        let mut last_failure: Option<String> = None;
        for record in &records {
            let content = &record.content;

            // WHERE this provider is dialable is resolved INSIDE the fabric, by the transfer
            // itself: the transport resolves the provider's address before dialing, so this
            // layer needs NO injected dial address and the `DialInfo` never crosses the
            // `NodeLocator` seam into this serving layer. A provider whose address cannot be
            // resolved surfaces here as an ordinary per-offer `TransferError::Unavailable`.
            for offer in &record.offers {
                let tag = offer.tag();
                let Some(transfer) = self.fabric.transfer(tag) else {
                    // No backend registered for this offer's transport: skip it, do not
                    // crash (an unimplemented/foreign transport, e.g. a bittorrent offer in
                    // a libp2p-only build).
                    last_failure = Some(format!("no transfer backend for offer tag {tag}"));
                    continue;
                };
                let attempt = std::time::Instant::now();
                let source = record.provider.to_hex();
                // Only THIS provider going down ends the attempt: another live holder must
                // not keep a frozen one's stream open, it is the next one to try.
                let opened = while_alive(
                    || self.fabric.peer_usable(&record.provider),
                    transfer.fetch_stream(content, offer, expected_size, &self.envelope),
                )
                .await
                .unwrap_or_else(|| {
                    Err(TransferError::Unavailable(
                        "the provider stopped answering while the stream opened".into(),
                    ))
                });
                match opened {
                    // The header phase passed inside the transfer (NotHeld/Declined/TooLarge/
                    // size-mismatch are Err below, BEFORE any body byte), so a genuine size-agreed
                    // NAR body follows and the 200 may be committed. Each leaf is gate-1 verified
                    // as it is pulled; gate 2 (sha256==NarHash) is Nix's, downstream.
                    //
                    // METRICS TIMING (honest, changed by streaming): the peer-serve hit + FOUND
                    // outcome are recorded HERE, at head-commit, not at body completion. Under the
                    // old buffering fetch the whole NAR was already resident at this point; now the
                    // body is still streaming. A mid-body abort after this point is a client-visible
                    // truncation Nix retries across substituters (AC#3), so "peer serve" here means
                    // "this peer was selected as the serve source and its head committed", which is
                    // the decentralized serve-source boundary the metric names.
                    Ok(stream) => {
                        let dial_and_headers_ms =
                            u64::try_from(attempt.elapsed().as_millis()).unwrap_or(u64::MAX);
                        tracing::debug!(
                            target: "request_timing",
                            %content,
                            provider = %source,
                            providers = records.len(),
                            declared_size = stream.declared_size(),
                            lookup_ms,
                            dial_and_headers_ms,
                            "PEER-HIT-HEADERS"
                        );
                        self.record(
                            crate::operator::LookupOutcome::Found,
                            Some(records.len() as u32),
                        );
                        if let Some(m) = &self.metrics {
                            m.record_peer_serve();
                        }
                        let peer_source = format!("peer:{source}");
                        return Ok(crate::stats_body::measured(
                            streaming_response(stream, expected_size, peer_source),
                            source,
                            attempt,
                        ));
                    }
                    // Without a signed NarSize the bound is local policy, which every holder
                    // of this NAR exceeds alike: the size abort PROPAGATES (never an upstream
                    // fallback). With one, a size over it is this provider's lie alone (its
                    // transfer is already aborted): a bad offer, try the next below.
                    Err(TransferError::TooLarge { limit, streamed }) if expected_size.is_none() => {
                        return Err(SourceError::TooLarge {
                            limit,
                            declared: streamed,
                        });
                    }
                    // Any other per-offer failure: record it and try the next offer.
                    Err(err) => {
                        crate::stats_body::record_failure(&source, attempt);
                        last_failure = Some(err.to_string());
                    }
                }
            }
        }

        // No discovered provider yielded verified bytes: providers WERE found but the fetch could
        // not complete — that is UNAVAILABLE (could-not-complete), not a healthy absence. Record it
        // with the holder count, then fold to the FallbackNarSource's upstream path (S2).
        self.record(
            crate::operator::LookupOutcome::Unavailable,
            Some(records.len() as u32),
        );
        Err(SourceError::Unreachable(format!(
            "discovered {} provider record(s) for {content_key} but none yielded verified bytes \
             (unlocatable provider or offer failure): {}",
            records.len(),
            last_failure.unwrap_or_else(|| "no usable offer".to_string())
        )))
    }
}

/// A [`RawServeDecision`] that DYNAMICALLY probes the provider directory: the daemon will
/// serve `nar_hash`'s RAW nar IFF a provider is discoverable for it right now (TASK-164).
///
/// ## Why this exists (the correctness gap it closes)
///
/// A dynamic-discovery backend (the directory `find_providers`) has no static claim, so
/// without this a discovery HIT under a COMPRESSED (xz) upstream narinfo would serve RAW
/// bytes while the narinfo still declared `Compression: xz` -> a real Nix client rejects on
/// the `FileHash`/`Compression` gate. This answers the rewrite decision with the SAME probe
/// [`PeerFabricNarSource::resolve`] uses, so `serves-raw(h) <=> narinfo-rewritten-to-raw(h)`
/// holds by construction.
///
/// ## Fail-safe on ambiguity, fail-closed on a stale hit
///
/// A NarHash that is not a canonical p2p key, a fabric with no directory axis, and a
/// `Miss`/`Unavailable` all return `false`: the narinfo is served VERBATIM (compressed) and
/// its NAR request fetches the actual compressed bytes over HTTP - a safe non-regression,
/// never a raw narinfo the daemon cannot back. A found-then-vanished provider (TOCTOU)
/// leaves the rewrite-to-raw standing but the NAR fetch misses -> a fast clean fallback,
/// never wrong bytes.
/// A [`RawServeDecision`] that answers from PUSHED LAN holdings only. The narinfo
/// rewrite is decided by the verified holdings exchange, never by a kad provider
/// record (TASK-335): the fetch path owns directory discovery.
pub struct PeerFabricRawServe {
    fabric: Arc<dyn PeerFabric>,
}

impl PeerFabricRawServe {
    /// A decision probing `fabric` (pushed holdings only).
    pub fn new(fabric: Arc<dyn PeerFabric>) -> Self {
        PeerFabricRawServe { fabric }
    }
}

#[async_trait]
impl RawServeDecision for PeerFabricRawServe {
    async fn will_serve_raw(&self, nar_hash: &str) -> bool {
        self.will_serve_raw_sized(nar_hash, 0).await
    }

    /// Rewrite to raw only when a provider is alive and not KNOWN slower than the upstream
    /// for this NAR (an upstream narinfo is public by definition): its raw `nar_size` from
    /// the peer against the upstream's FileSize, from measured RTT, TTFB, calibration and
    /// bandwidth (TASK-337, TASK-341; [`peer_fabric::transfer_stats`]).
    async fn will_serve_raw_sized(&self, nar_hash: &str, nar_size: u64) -> bool {
        // Not a canonical NarHash -> cannot be a p2p key -> never rewrite to raw.
        let Ok(canonical) = NarHashKey::from_str(nar_hash) else {
            return false;
        };
        let local = self.fabric.node_id();
        let worth_asking = |provider: &peer_fabric::NodeId| {
            if *provider == local {
                return false;
            }
            let rtt_ms = self
                .fabric
                .peer_rtt(provider)
                .map(|rtt| rtt.as_millis() as u64);
            self.fabric.peer_usable(provider)
                && !peer_fabric::transfer_stats::global().peer_known_slower(
                    &provider.to_hex(),
                    rtt_ms,
                    canonical.as_bytes(),
                    nar_size,
                )
        };
        // lan-share holdings exchange (TASK-335): a local memory probe, no kad query -
        // and NEVER a kad walk. Only POSITIVE, PUSHED holdings rewrite to raw: a peer
        // that never pushed (a plain node with nothing published yet, a content-free
        // router, an older node) is UNKNOWN at the holdings seam, and the decision
        // answers NO - because the kad walk this once allowed (364 first draft) ate its
        // whole ~5 s discovery budget per narinfo against a just-frozen announced peer
        // (lan-overhead unreachable arm, realise 5.7 s vs 0.7 s direct; the upstream 200
        // wins the race at the head start but the answer waits out the walk). Kad
        // provider records are UNVERIFIED claims; the holdings exchange is the verified
        // source. A never-pushing holder that ANNOUNCED is still served through the
        // NAR fetch path's own directory discovery (TASK-387's unknown -> ask there);
        // only the narinfo REWRITE requires proof. A stale or false-positive holder only
        // costs the NAR fetch's clean fallback.
        self.fabric
            .known_holders(canonical.as_bytes())
            .is_some_and(|holders| holders.iter().any(worth_asking))
    }
}

/// Run `work` while `alive()` holds, rechecked every 50 ms; `None` once it fails. A frozen
/// peer keeps its connection, so a kad walk or a stream open to it would otherwise wait out
/// its whole deadline; liveness flags it within about one ping interval plus its RTT timeout.
async fn while_alive<T>(
    alive: impl Fn() -> bool,
    work: impl std::future::Future<Output = T>,
) -> Option<T> {
    const RECHECK: std::time::Duration = std::time::Duration::from_millis(50);
    tokio::pin!(work);
    loop {
        tokio::select! {
            done = &mut work => return Some(done),
            () = tokio::time::sleep(RECHECK) => {
                if !alive() {
                    return None;
                }
            }
        }
    }
}

/// False only when peers list the NAR and every one of them is down: then no peer can
/// serve it soon. An empty list is not proof of absence (holdings may be incomplete).
fn no_listed_holder_is_down(
    holders: &[peer_fabric::NodeId],
    usable: impl Fn(&peer_fabric::NodeId) -> bool,
) -> bool {
    holders.is_empty() || holders.iter().any(usable)
}

#[cfg(test)]
mod shipped_path_tests {
    //! TASK-232 AC#3 on the GENUINELY-SHIPPED decentralized path. `PeerFabricNarSource` is
    //! the production p2p NAR source; it consults the directory through
    //! [`peer_fabric::find_providers_bound`] (the bound choke-point, AC#3's direct-caller
    //! requirement), and the TYPED `Lookup::Miss` vs `Lookup::Unavailable` distinction that
    //! keeps a fault from becoming a false absence is proven load-bearing by peer-fabric's
    //! own `classify_lookup` / `KeyResolution` tests and rides in here.
    //!
    //! At THIS layer both a directory MISS and a directory FAULT deliberately fold to the
    //! same fast `SourceError::Unreachable` (S2 upstream fallback): a decentralized miss and
    //! a decentralized outage are both "p2p cannot serve it here". The property that MUST
    //! hold, and that this test bites, is the SAFE direction - a fault must never become a
    //! false SERVE or a hang, and is never cached as a negative (structural: this source
    //! holds no negative cache).

    use std::sync::{Arc, Mutex};

    use peer_fabric::{
        DiscoveryBudget, ExposureLedger, ExposureSurface, FakeFabric, FakeProviderDirectory,
        Lookup, NodeId, SafetyEnvelope, SignedNarSize, Unavailable,
    };

    use super::PeerFabricNarSource;
    use crate::claim::NarHashKey;
    use crate::source::{
        NarCompression, NarHash, NarKey, NarPathToken, NarSource, NarinfoTransport, SourceError,
    };

    fn signed_key() -> NarKey {
        NarKey::SignedNarHash {
            hash: NarHash::new(NarHashKey::from_sha256_bytes([0x11; 32]).to_string()),
            upstream_hint: NarPathToken::new("nar/deadbeef.nar"),
            transport: NarinfoTransport {
                compression: NarCompression::Raw,
            },
        }
    }

    /// A key whose narinfo was passed through as-is (compressed transport).
    fn compressed_key() -> NarKey {
        NarKey::SignedNarHash {
            hash: NarHash::new(NarHashKey::from_sha256_bytes([0x11; 32]).to_string()),
            upstream_hint: NarPathToken::new("nar/deadbeef.nar.xz"),
            transport: NarinfoTransport {
                compression: NarCompression::Compressed,
            },
        }
    }

    fn source_over(directory: FakeProviderDirectory) -> PeerFabricNarSource {
        let node = NodeId::from_bytes([0x01; 32]);
        let fabric = FakeFabric::upstream_only(node).with_provider_directory(Arc::new(directory));
        PeerFabricNarSource::new(
            Arc::new(fabric),
            DiscoveryBudget::default(),
            SafetyEnvelope::default(),
        )
    }

    fn fake_directory(result: Lookup<Vec<peer_fabric::ProviderRecord>>) -> FakeProviderDirectory {
        FakeProviderDirectory::new(
            result,
            Vec::new(),
            ExposureSurface::none(),
            Arc::new(ExposureLedger::new()),
        )
    }

    #[tokio::test]
    async fn a_directory_fault_folds_to_fallback_never_a_false_serve() {
        // A directory that FAULTS (Unavailable) must NOT be served as authoritative content
        // and must NOT hang: it folds to a fast Unreachable that the FallbackNarSource turns
        // into an upstream fetch. Crucially it is NEVER an Ok(bytes) (a false serve).
        let source = source_over(fake_directory(Lookup::Unavailable(
            Unavailable::BootstrapOutage,
        )));
        match source.resolve(&signed_key(), None).await {
            Err(SourceError::Unreachable(_)) => {}
            Ok(_) => panic!("a directory fault must NEVER become a false serve"),
            Err(other) => panic!("a directory fault must fold to a fast Unreachable, got {other}"),
        }
    }

    // ---- TASK-240: the discovery-outcome RECORDING boundary + no double count -------

    /// The typed discovery outcome is recorded ONCE at the `PeerFabricNarSource` boundary, and the
    /// paired `PeerFabricRawServe` narinfo probe (which consults the SAME directory) records
    /// NOTHING — so one logical request cannot double-count. MUTATION: adding a `record_lookup` to
    /// `PeerFabricRawServe`, or recording at both boundaries, doubles `miss`/`unavailable` and
    /// reddens the `== 1` assertions below.
    #[tokio::test]
    async fn discovery_outcome_recorded_once_never_by_the_raw_serve_probe() {
        use crate::observ::RuntimeMetrics;
        use crate::rewrite::RawServeDecision;
        use std::sync::Arc;

        // A MISS directory: resolve records exactly one `miss`, and the raw-serve probe adds none.
        let metrics = Arc::new(RuntimeMetrics::new());
        let node = NodeId::from_bytes([0x01; 32]);
        let fabric = Arc::new(
            FakeFabric::upstream_only(node)
                .with_provider_directory(Arc::new(fake_directory(Lookup::Miss))),
        );
        let source = super::PeerFabricNarSource::new(
            fabric.clone(),
            DiscoveryBudget::default(),
            SafetyEnvelope::default(),
        )
        .with_metrics(metrics.clone());
        let _ = source.resolve(&signed_key(), None).await;
        assert_eq!(
            metrics.lookup_totals(),
            (0, 1, 0),
            "the resolve boundary records exactly one miss"
        );

        // The raw-serve probe hits the SAME directory for the narinfo-rewrite decision; it must
        // record NOTHING (no metrics handle), so the counters are unchanged.
        let probe = super::PeerFabricRawServe::new(fabric);
        let _ = probe
            .will_serve_raw(&NarHashKey::from_sha256_bytes([0x11; 32]).to_string())
            .await;
        assert_eq!(
            metrics.lookup_totals(),
            (0, 1, 0),
            "the raw-serve probe must not record a second lookup (no double count)"
        );

        // A FAULTING directory is recorded as UNAVAILABLE (could-not-complete), not a miss.
        let m2 = Arc::new(RuntimeMetrics::new());
        let faulted = super::PeerFabricNarSource::new(
            Arc::new(
                FakeFabric::upstream_only(NodeId::from_bytes([0x02; 32])).with_provider_directory(
                    Arc::new(fake_directory(Lookup::Unavailable(
                        Unavailable::BootstrapOutage,
                    ))),
                ),
            ),
            DiscoveryBudget::default(),
            SafetyEnvelope::default(),
        )
        .with_metrics(m2.clone());
        let _ = faulted.resolve(&signed_key(), None).await;
        assert_eq!(
            m2.lookup_totals(),
            (0, 0, 1),
            "a directory fault is recorded as UNAVAILABLE, distinct from a miss"
        );
        assert_eq!(
            m2.last_lookup(),
            Some(crate::operator::LookupOutcome::Unavailable)
        );
    }

    /// A provider record for the test key, from `provider`.
    fn record_from(provider: NodeId) -> peer_fabric::ProviderRecord {
        let key = peer_fabric::ContentKey::derive_from_signed_nar_hash(&[0x11; 32]);
        peer_fabric::ProviderRecord {
            key,
            content: peer_fabric::Blake3Digest::from_bytes([0x42; 32]),
            provider,
            offers: vec![peer_fabric::TransportOffer::Iroh { node: provider }],
            sequence: 1,
            issued_at: 100,
            expiry: u64::MAX,
            signature: [0u8; peer_fabric::PROVIDER_SIGNATURE_LEN],
        }
    }

    /// This node's own provider record (left over after its store lost the path) is never a
    /// source: neither for the narinfo raw rewrite nor for the NAR fetch. Another node's
    /// record still is (control).
    #[tokio::test]
    async fn own_provider_record_is_never_a_source() {
        use crate::rewrite::RawServeDecision;
        let local = NodeId::from_bytes([0x01; 32]);
        let other = NodeId::from_bytes([0x02; 32]);
        let fabric_with = |provider| {
            Arc::new(
                FakeFabric::upstream_only(local).with_provider_directory(Arc::new(fake_directory(
                    Lookup::Found(vec![record_from(provider)]),
                ))),
            )
        };
        let nar_hash = NarHashKey::from_sha256_bytes([0x11; 32]).to_string();

        let own = super::PeerFabricRawServe::new(fabric_with(local));
        assert!(
            !own.will_serve_raw(&nar_hash).await,
            "own record must not rewrite to raw"
        );
        let peer = super::PeerFabricRawServe::new(fabric_with(other));
        assert!(
            !peer.will_serve_raw(&nar_hash).await,
            "a kad record alone never rewrites to raw: only pushed holdings do (the ~5 s \
             just-frozen-peer kad walk is the TASK-335 regression this pins shut)"
        );

        let source = super::PeerFabricNarSource::new(
            fabric_with(local),
            DiscoveryBudget::default(),
            SafetyEnvelope::default(),
        );
        match source.resolve(&signed_key(), None).await {
            Err(SourceError::Unreachable(why)) => assert!(
                why.contains("other than this node"),
                "own record must be a clean miss, got: {why}"
            ),
            Ok(_) => panic!("own record must never serve"),
            Err(other) => panic!("own record must fold to Unreachable, got {other}"),
        }
    }

    /// A fabric whose lan-share holdings answer `holders` (TASK-335).
    struct HoldingsFabric {
        inner: FakeFabric,
        holders: Option<Vec<NodeId>>,
        /// Peers liveness reports down.
        down: Arc<Mutex<Vec<NodeId>>>,
    }

    impl peer_fabric::PeerFabric for HoldingsFabric {
        fn node_id(&self) -> NodeId {
            self.inner.node_id()
        }
        fn provider_directory(&self) -> Option<&Arc<dyn peer_fabric::ProviderDirectory>> {
            self.inner.provider_directory()
        }
        fn announcer(&self) -> Option<&Arc<dyn peer_fabric::AvailabilityAnnouncer>> {
            self.inner.announcer()
        }
        fn node_locator(&self) -> Option<&Arc<dyn peer_fabric::NodeLocator>> {
            self.inner.node_locator()
        }
        fn transfer(
            &self,
            tag: peer_fabric::TransportTag,
        ) -> Option<&dyn peer_fabric::NarTransfer> {
            self.inner.transfer(tag)
        }
        fn server(&self) -> Option<&Arc<dyn peer_fabric::NarServer>> {
            self.inner.server()
        }
        fn hold_query(&self) -> Option<&Arc<dyn peer_fabric::PeerHoldQuery>> {
            self.inner.hold_query()
        }
        fn local_peers(&self) -> Option<&Arc<dyn peer_fabric::LocalPeerDiscovery>> {
            self.inner.local_peers()
        }
        fn exposure_ledger(&self) -> &ExposureLedger {
            self.inner.exposure_ledger()
        }
        fn known_holders(&self, _: &[u8; 32]) -> Option<Vec<NodeId>> {
            self.holders.clone()
        }
        fn peer_usable(&self, provider: &NodeId) -> bool {
            !self.down.lock().unwrap().contains(provider)
        }
    }

    /// TASK-335 AC#2: with holdings known, the raw-serve decision and a "nobody holds it"
    /// NAR resolve are local probes; the provider directory (kad) is never consulted.
    #[tokio::test]
    async fn known_holdings_answer_without_consulting_the_directory() {
        use crate::rewrite::RawServeDecision;
        let ledger = Arc::new(ExposureLedger::new());
        let fabric = |holders| {
            Arc::new(HoldingsFabric {
                inner: FakeFabric::upstream_only(NodeId::from_bytes([0x01; 32]))
                    .with_provider_directory(Arc::new(FakeProviderDirectory::new(
                        Lookup::Found(Vec::new()),
                        vec![peer_fabric::Exposure::new(
                            peer_fabric::Recipient::DhtNode,
                            peer_fabric::Disclosed::ContentKey,
                        )],
                        ExposureSurface::none(),
                        ledger.clone(),
                    ))),
                holders,
                down: Arc::default(),
            })
        };
        let nar_hash = NarHashKey::from_sha256_bytes([0x11; 32]).to_string();
        let holder = NodeId::from_bytes([0x07; 32]);
        let yes = super::PeerFabricRawServe::new(fabric(Some(vec![holder])));
        assert!(
            yes.will_serve_raw(&nar_hash).await,
            "a live listed holder serves raw"
        );
        let no = super::PeerFabricRawServe::new(fabric(Some(Vec::new())));
        assert!(!no.will_serve_raw(&nar_hash).await);
        assert!(
            ledger.is_empty(),
            "the raw-serve decision consulted the directory despite known holdings"
        );
        // A NAR whose only listed holder is down falls back at once, without the directory.
        let down = PeerFabricNarSource::new(
            Arc::new(HoldingsFabric {
                down: Arc::new(Mutex::new(vec![holder])),
                ..Arc::into_inner(fabric(Some(vec![holder]))).unwrap()
            }),
            DiscoveryBudget::default(),
            SafetyEnvelope::default(),
        );
        match down.resolve(&signed_key(), None).await {
            Err(SourceError::Unreachable(why)) => assert!(why.contains("holdings"), "{why}"),
            _ => panic!("a NAR whose listed holders are all down must fall back at once"),
        }
        assert!(
            ledger.is_empty(),
            "the directory was consulted for a down holder"
        );
        // A NAR nobody lists yet (holdings incomplete after a restart) asks the directory:
        // for a custom path it is the only source.
        let source = PeerFabricNarSource::new(
            fabric(Some(Vec::new())),
            DiscoveryBudget::default(),
            SafetyEnvelope::default(),
        );
        let _ = source.resolve(&signed_key(), None).await;
        assert_eq!(ledger.len(), 1, "a NAR nobody lists must ask the directory");
        // A LAN peer that never pushed holdings (the content-free bootstrap router of the
        // lan-overhead lab) makes the view UNKNOWN; the raw-serve decision answers NO
        // WITHOUT consulting kad: the kad walk this once allowed ate its whole ~5 s
        // budget per narinfo against a just-frozen announced peer (the lan-overhead
        // unreachable-arm regression). The NAR FETCH path still consults the directory
        // (TASK-387); only the narinfo REWRITE requires pushed proof.
        let never_pushed = super::PeerFabricRawServe::new(fabric(None));
        assert!(!never_pushed.will_serve_raw(&nar_hash).await);
        assert_eq!(
            ledger.len(),
            1,
            "the raw-serve decision consulted NO directory (only the earlier fetch probe)"
        );
        // No holdings exchange at all (public-share): same rule, no rewrite, no consult.
        let unknown = super::PeerFabricRawServe::new(fabric(None));
        let _ = unknown.will_serve_raw(&nar_hash).await;
        assert_eq!(ledger.len(), 1);
    }

    /// A LAN peer that never pushed its holdings (a plain lan-share node with nothing to
    /// publish yet, a content-free router, an older node) is UNKNOWN, not known-absent:
    /// `known_holders` answers `None` (the seam distinguishes it - TASK-387). But the
    /// raw-serve REWRITE decision answers NO without a kad walk: a kad provider record
    /// is an UNVERIFIED claim, and walking it cost ~5 s per narinfo against a
    /// just-frozen announced peer. A never-pushed holder that ANNOUNCED is still served
    /// through the NAR fetch path's own directory discovery; only the narinfo rewrite
    /// requires pushed proof (a plain peer publishes its store with the key-less
    /// publisher, so honest peers are not penalised).
    #[tokio::test]
    async fn a_never_pushed_peer_is_unknown_not_absent_on_the_raw_decision() {
        use crate::rewrite::RawServeDecision;
        let ledger = Arc::new(ExposureLedger::new());
        let holder = NodeId::from_bytes([0x07; 32]);
        let fabric = Arc::new(HoldingsFabric {
            inner: FakeFabric::upstream_only(NodeId::from_bytes([0x01; 32]))
                .with_provider_directory(Arc::new(FakeProviderDirectory::new(
                    Lookup::Found(vec![record_from(holder)]),
                    vec![peer_fabric::Exposure::new(
                        peer_fabric::Recipient::DhtNode,
                        peer_fabric::Disclosed::ContentKey,
                    )],
                    ExposureSurface::none(),
                    ledger.clone(),
                ))),
            // `known_holders`: a connected LAN peer never pushed -> unknown.
            holders: None,
            down: Arc::default(),
        });
        let probe = super::PeerFabricRawServe::new(fabric);
        let nar_hash = NarHashKey::from_sha256_bytes([0x11; 32]).to_string();
        assert!(
            !probe.will_serve_raw(&nar_hash).await,
            "the never-pushed peer is unknown: the rewrite requires PUSHED holdings, so the \
             narinfo stays verbatim (the NAR fetch path still consults the directory)"
        );
        assert_eq!(
            ledger.len(),
            0,
            "the raw-serve decision never walks kad (the 5 s just-frozen-peer regression)"
        );
    }

    /// Serves by provider (the offer's node): `frozen` is reported down once asked and never
    /// answers, `dropped` fails its stream open with the header-phase transport condition,
    /// `oversized` declares more than the size bound, any other serves `nar` and is
    /// recorded in `served`.
    struct PerProviderTransfer {
        frozen: Option<NodeId>,
        dropped: Option<NodeId>,
        oversized: Option<NodeId>,
        nar: &'static [u8],
        down: Arc<Mutex<Vec<NodeId>>>,
        served: Arc<Mutex<Vec<NodeId>>>,
    }

    #[async_trait::async_trait]
    impl peer_fabric::NarTransfer for PerProviderTransfer {
        fn tag(&self) -> peer_fabric::TransportTag {
            peer_fabric::TransportTag::Iroh
        }
        async fn fetch(
            &self,
            _content: &peer_fabric::Blake3Digest,
            offer: &peer_fabric::TransportOffer,
            expected_size: Option<SignedNarSize>,
            _envelope: &SafetyEnvelope,
        ) -> Result<Vec<u8>, peer_fabric::TransferError> {
            let peer_fabric::TransportOffer::Iroh { node } = offer else {
                panic!("test records carry iroh offers");
            };
            if Some(*node) == self.frozen {
                self.down.lock().unwrap().push(*node);
                return std::future::pending().await;
            }
            if Some(*node) == self.dropped {
                // The header-phase transport condition a fail-closed non-serving peer produces:
                // the stream was dropped, no decline frame was read.
                return Err(peer_fabric::TransferError::Unavailable(
                    "stream dropped by the peer during the NAR header phase".into(),
                ));
            }
            if Some(*node) == self.oversized {
                let limit = expected_size.map_or(4, |size| size.get());
                return Err(peer_fabric::TransferError::TooLarge {
                    limit,
                    streamed: limit + 1,
                });
            }
            self.served.lock().unwrap().push(*node);
            Ok(self.nar.to_vec())
        }
    }

    /// A source whose directory and LAN holdings both list `first` then `second`.
    fn two_holder_source(
        first: NodeId,
        second: NodeId,
        transfer: PerProviderTransfer,
    ) -> PeerFabricNarSource {
        two_holder_source_over(
            first,
            second,
            transfer,
            Arc::new(fake_directory(Lookup::Found(vec![
                record_from(first),
                record_from(second),
            ]))),
        )
    }

    /// [`two_holder_source`] over an explicit provider directory, so a test can observe
    /// (and count) directory consultations.
    fn two_holder_source_over(
        first: NodeId,
        second: NodeId,
        transfer: PerProviderTransfer,
        directory: Arc<dyn peer_fabric::ProviderDirectory>,
    ) -> PeerFabricNarSource {
        let down = Arc::clone(&transfer.down);
        let fabric = HoldingsFabric {
            inner: FakeFabric::upstream_only(NodeId::from_bytes([0x01; 32]))
                .with_provider_directory(directory)
                .with_transfer(Arc::new(transfer)),
            holders: Some(vec![first, second]),
            down,
        };
        PeerFabricNarSource::new(
            Arc::new(fabric),
            DiscoveryBudget::default(),
            SafetyEnvelope::default(),
        )
    }

    async fn body_of(resp: crate::source::UpstreamResponse) -> Vec<u8> {
        use http_body_util::BodyExt;
        resp.body.collect().await.expect("body").to_bytes().to_vec()
    }

    /// A provider that freezes after it was selected ends its stream open within about one
    /// liveness recheck, although the other holder is live, and the live one serves.
    #[tokio::test(start_paused = true)]
    async fn a_frozen_selected_holder_fails_over_to_the_live_one_at_once() {
        let frozen = NodeId::from_bytes([0x31; 32]);
        let live = NodeId::from_bytes([0x32; 32]);
        let source = two_holder_source(
            frozen,
            live,
            PerProviderTransfer {
                frozen: Some(frozen),
                dropped: None,
                oversized: None,
                nar: b"live nar",
                down: Arc::default(),
                served: Arc::default(),
            },
        );
        let started = tokio::time::Instant::now();
        let resp = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            source.resolve(&signed_key(), Some(SignedNarSize::from_verified_narinfo(8))),
        )
        .await
        .expect("the live holder must serve instead of waiting on the frozen one")
        .expect("the live holder serves");
        assert!(
            started.elapsed() <= std::time::Duration::from_millis(100),
            "failover took {:?}, more than about one recheck",
            started.elapsed()
        );
        assert_eq!(body_of(resp).await, b"live nar");
    }

    /// A provider directory wrapper that counts `find_providers` consultations, so a test
    /// can prove the recovery path never re-walks kad while a known holder is available.
    struct CountingDirectory {
        inner: FakeProviderDirectory,
        consults: Arc<Mutex<u32>>,
    }

    #[async_trait::async_trait]
    impl peer_fabric::ProviderDirectory for CountingDirectory {
        async fn find_providers(
            &self,
            key: &peer_fabric::ContentKey,
            budget: &DiscoveryBudget,
        ) -> Lookup<Vec<peer_fabric::ProviderRecord>> {
            *self.consults.lock().unwrap() += 1;
            self.inner.find_providers(key, budget).await
        }

        fn capabilities(&self) -> peer_fabric::DirectoryCapabilities {
            self.inner.capabilities()
        }

        fn declared_exposure(&self) -> peer_fabric::ExposureSurface {
            self.inner.declared_exposure()
        }
    }

    /// A header-phase stream failure from the FIRST known holder fails over to the second
    /// known holder's offer AT ONCE: the directory is consulted exactly ONCE for the whole
    /// resolve, so the recovery path pays no get_providers re-discovery while a known
    /// holder is available. MUTATION: a recovery that re-walks the directory (or exits to
    /// the upstream before the known holder is tried) reddens the `== 1` count.
    #[tokio::test]
    async fn a_header_phase_drop_fails_over_to_the_next_known_holder_without_re_discovery() {
        let drops = NodeId::from_bytes([0x41; 32]);
        let live = NodeId::from_bytes([0x42; 32]);
        let consults = Arc::new(Mutex::new(0));
        let served = Arc::new(Mutex::new(Vec::new()));
        let directory = Arc::new(CountingDirectory {
            inner: fake_directory(Lookup::Found(vec![record_from(drops), record_from(live)])),
            consults: Arc::clone(&consults),
        });
        let source = two_holder_source_over(
            drops,
            live,
            PerProviderTransfer {
                frozen: None,
                dropped: Some(drops),
                oversized: None,
                nar: b"live nar",
                down: Arc::default(),
                served: Arc::clone(&served),
            },
            directory,
        );
        let resp = source
            .resolve(&signed_key(), Some(SignedNarSize::from_verified_narinfo(8)))
            .await
            .expect("the second known holder serves after the first dropped the stream");
        assert_eq!(
            resp.source.as_deref(),
            Some(format!("peer:{}", live.to_hex()).as_str()),
            "peer resolve must carry the selected provider's source label"
        );
        assert_eq!(body_of(resp).await, b"live nar");
        assert_eq!(*served.lock().unwrap(), vec![live]);
        assert_eq!(
            *consults.lock().unwrap(),
            1,
            "the header-phase failure must fail over to the next KNOWN holder without a \
             get_providers re-discovery"
        );
    }

    /// A measured provider is tried before an unmeasured one: the old rule ranked a
    /// provider without samples as 0 ms, ahead of every measured one, so a known-slow
    /// peer lost to a fresh stranger. The unmeasured provider still sorts into the list
    /// (last) and would be tried if the measured one failed.
    #[tokio::test]
    async fn a_measured_provider_is_tried_before_an_unmeasured_one() {
        let measured = NodeId::from_bytes([0x51; 32]);
        let unmeasured = NodeId::from_bytes([0x52; 32]);
        peer_fabric::transfer_stats::global().record(
            &measured.to_hex(),
            peer_fabric::transfer_stats::Sample {
                ttfb_ms: 10,
                bytes: 1_000,
                total_ms: 1_010,
            },
        );
        let served = Arc::new(Mutex::new(Vec::new()));
        let source = two_holder_source(
            unmeasured,
            measured,
            PerProviderTransfer {
                frozen: None,
                dropped: None,
                oversized: None,
                nar: b"some nar",
                down: Arc::default(),
                served: Arc::clone(&served),
            },
        );
        let resp = source
            .resolve(&signed_key(), Some(SignedNarSize::from_verified_narinfo(8)))
            .await
            .expect("a holder serves");
        assert_eq!(body_of(resp).await, b"some nar");
        assert_eq!(
            *served.lock().unwrap(),
            vec![measured],
            "the unmeasured provider must sort after the measured one"
        );
    }

    /// A provider declaring more than the signed NarSize is one bad offer: the next holder
    /// serves. Without a signed NarSize the bound is local policy and the abort propagates.
    #[tokio::test]
    async fn a_holder_over_the_signed_nar_size_is_one_bad_offer() {
        // Fresh node ids per source: the process-wide transfer stats order the providers.
        let source = |id: u8| {
            let liar = NodeId::from_bytes([id; 32]);
            two_holder_source(
                liar,
                NodeId::from_bytes([id + 1; 32]),
                PerProviderTransfer {
                    frozen: None,
                    dropped: None,
                    oversized: Some(liar),
                    nar: b"good nar",
                    down: Arc::default(),
                    served: Arc::default(),
                },
            )
        };
        let resp = source(0x33)
            .resolve(&signed_key(), Some(SignedNarSize::from_verified_narinfo(8)))
            .await
            .expect("the honest second holder serves");
        assert_eq!(body_of(resp).await, b"good nar");
        match source(0x35).resolve(&signed_key(), None).await {
            Err(SourceError::TooLarge {
                limit: 4,
                declared: 5,
            }) => {}
            Ok(_) => panic!("a size abort against the local bound must not serve"),
            Err(other) => panic!("a size abort against the local bound propagates, got {other}"),
        }
    }

    /// The invariant itself, counted at the directory (not the metrics boundary): a key whose
    /// narinfo was passed through as-is never reaches the provider directory, even when the
    /// directory would answer, so no peer can be chosen and no raw bytes can follow under an
    /// xz narinfo. The fake directory records one ledger entry per `find_providers` call.
    /// MUTATION: dropping the transport guard makes the compressed key call the directory and
    /// reddens the `is_empty` assertion.
    #[tokio::test]
    async fn a_compressed_key_never_calls_the_provider_directory() {
        let ledger = Arc::new(ExposureLedger::new());
        let directory = FakeProviderDirectory::new(
            Lookup::Found(Vec::new()),
            vec![peer_fabric::Exposure::new(
                peer_fabric::Recipient::DhtNode,
                peer_fabric::Disclosed::ContentKey,
            )],
            ExposureSurface::none(),
            ledger.clone(),
        );
        let peer = source_over(directory);
        match peer.resolve(&compressed_key(), None).await {
            Err(SourceError::Unreachable(why)) => assert!(why.contains("not the raw NAR"), "{why}"),
            Ok(_) => panic!("a compressed key must never be served by a peer"),
            Err(other) => panic!("expected the transport refusal, got {other}"),
        }
        assert!(
            ledger.is_empty(),
            "the directory was called for a compressed key"
        );
        let _ = peer.resolve(&signed_key(), None).await;
        assert_eq!(ledger.len(), 1, "a raw key still calls the directory");
    }

    /// A NAR whose narinfo was passed through as-is (compressed or unstated
    /// transport) makes NO p2p lookup and is served by the upstream; a raw-transport key still
    /// consults the peer directory first. The directory lookup count is read off the metrics
    /// boundary. MUTATION: dropping the transport guard in `resolve` records a lookup for the
    /// compressed key and reddens the `(0, 0, 0)` assertions.
    #[tokio::test]
    async fn only_a_raw_transport_key_reaches_the_peer_directory() {
        use crate::discovery::FallbackNarSource;
        use crate::observ::RuntimeMetrics;
        use crate::source::UpstreamResponse;
        use http_body_util::BodyExt;

        struct StubUpstream;
        #[async_trait::async_trait]
        impl NarSource for StubUpstream {
            async fn resolve(
                &self,
                _key: &NarKey,
                _expected_size: Option<SignedNarSize>,
            ) -> Result<UpstreamResponse, SourceError> {
                Ok(UpstreamResponse {
                    status: 200,
                    headers: http::HeaderMap::new(),
                    body: http_body_util::Full::new(bytes::Bytes::from_static(b"upstream"))
                        .map_err(|never| match never {})
                        .boxed(),
                    source: None,
                })
            }
        }

        let metrics = Arc::new(RuntimeMetrics::new());
        let peer = source_over(fake_directory(Lookup::Miss)).with_metrics(metrics.clone());
        let fallback = FallbackNarSource::new(Arc::new(peer), Arc::new(StubUpstream));

        let unstated = NarKey::SignedNarHash {
            hash: NarHash::new(NarHashKey::from_sha256_bytes([0x11; 32]).to_string()),
            upstream_hint: NarPathToken::new("nar/deadbeef.nar.xz"),
            transport: NarinfoTransport::default(),
        };
        for key in [compressed_key(), unstated] {
            let resp = fallback.resolve(&key, None).await.expect("upstream serves");
            let body = resp.body.collect().await.expect("body").to_bytes();
            assert_eq!(
                &body[..],
                b"upstream",
                "a non-raw key is served by upstream"
            );
            assert_eq!(
                metrics.lookup_totals(),
                (0, 0, 0),
                "a non-raw-transport key must make no p2p lookup"
            );
        }

        let resp = fallback
            .resolve(&signed_key(), None)
            .await
            .expect("upstream serves");
        drop(resp);
        assert_eq!(
            metrics.lookup_totals(),
            (0, 1, 0),
            "a raw-transport key still consults the peer directory first"
        );
    }

    #[tokio::test]
    async fn peer_resolve_carries_peer_source_and_authoritative_eof_through_stats_body() {
        let holder = NodeId::from_bytes([0x61; 32]);
        let other = NodeId::from_bytes([0x62; 32]);
        let source = two_holder_source(
            holder,
            other,
            PerProviderTransfer {
                frozen: None,
                dropped: None,
                oversized: None,
                nar: b"peer payload",
                down: Arc::default(),
                served: Arc::default(),
            },
        );
        let mut resp = source
            .resolve(
                &signed_key(),
                Some(SignedNarSize::from_verified_narinfo(12)),
            )
            .await
            .expect("peer serves");
        assert_eq!(
            resp.source,
            Some(format!("peer:{}", holder.to_hex())),
            "resolved peer response carries selected provider identity"
        );
        use http_body::Body;
        use http_body_util::BodyExt;
        let frame = resp
            .body
            .frame()
            .await
            .expect("data frame")
            .expect("ok frame");
        assert_eq!(frame.data_ref().map(|b| &b[..]), Some(&b"peer payload"[..]));
        assert!(
            resp.body.is_end_stream(),
            "authoritative EOF on final verified leaf must survive StatsBody without an extra poll"
        );
    }

    #[tokio::test]
    async fn a_directory_miss_folds_to_fallback_too() {
        // The deliberate collapse: a genuine decentralized MISS folds the same way, so the
        // fault case above is not distinguishable at THIS output BY DESIGN - the typed
        // distinction that matters lives in peer-fabric (classify_lookup) upstream of here,
        // and this source never caches either as a negative (no negative cache exists).
        let source = source_over(fake_directory(Lookup::Miss));
        assert!(
            matches!(
                source.resolve(&signed_key(), None).await,
                Err(SourceError::Unreachable(_))
            ),
            "a directory miss folds to a fast Unreachable (upstream fallback), never a serve"
        );
    }
}

#[cfg(test)]
mod narstreambody_tests {
    //! TASK-62 MED-4: the shipped-daemon NarStream -> HTTP-body seam ([`NarStreamBody`]) itself,
    //! not just the server observability wrapper or the discovery fold. Proves a mid-body Err
    //! reaches the HTTP client as a body ERROR (a client-visible partial -> Nix cross-substituter
    //! retry, AC#3), and is NEVER laundered into a clean EOF that would present a partial as
    //! complete.

    use super::{NarStreamBody, streaming_response};
    use bytes::Bytes;
    use http_body_util::BodyExt;
    use peer_fabric::{NarChunkSource, NarStream, SignedNarSize};
    use std::io;

    /// Emits `leaves` as verified chunks, then ONE terminal Err (a mid-body peer abort), then EOF.
    struct GoodThenFail {
        leaves: Vec<Bytes>,
        idx: usize,
    }

    #[async_trait::async_trait]
    impl NarChunkSource for GoodThenFail {
        async fn next_chunk(&mut self) -> Option<Result<Bytes, io::Error>> {
            if self.idx < self.leaves.len() {
                let out = self.leaves[self.idx].clone();
                self.idx += 1;
                return Some(Ok(out));
            }
            if self.idx == self.leaves.len() {
                self.idx += 1;
                return Some(Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "peer aborted mid-body",
                )));
            }
            None
        }
    }

    async fn drain(mut body: NarStreamBody) -> (Vec<u8>, bool, bool) {
        let mut delivered = Vec::new();
        let mut saw_err = false;
        let mut clean_eof = false;
        loop {
            match body.frame().await {
                Some(Ok(frame)) => {
                    if let Some(data) = frame.data_ref() {
                        delivered.extend_from_slice(data);
                    }
                }
                Some(Err(_)) => {
                    saw_err = true;
                    break;
                }
                None => {
                    clean_eof = true;
                    break;
                }
            }
        }
        (delivered, saw_err, clean_eof)
    }

    #[tokio::test]
    async fn midbody_err_becomes_a_client_visible_body_error_never_a_clean_eof() {
        let leaves = vec![Bytes::from_static(b"abc"), Bytes::from_static(b"de")];
        let stream = NarStream::new(5, Box::new(GoodThenFail { leaves, idx: 0 }));
        let (delivered, saw_err, clean_eof) = drain(NarStreamBody::new(stream)).await;
        assert_eq!(
            delivered, b"abcde",
            "the honest verified prefix reaches the client BEFORE the abort"
        );
        assert!(
            saw_err,
            "a mid-body Err MUST surface as a client-visible body error (the truncated NAR Nix retries)"
        );
        assert!(
            !clean_eof,
            "a mid-body Err must NEVER be laundered into a clean EOF (a silent partial)"
        );
    }

    #[tokio::test]
    async fn a_clean_stream_ends_in_eof_with_the_exact_bytes() {
        let stream = NarStream::from_collected(b"hello world".to_vec());
        let (delivered, saw_err, clean_eof) = drain(NarStreamBody::new(stream)).await;
        assert_eq!(delivered, b"hello world");
        assert!(!saw_err, "a clean stream yields no body error");
        assert!(clean_eof, "a clean stream ends in a clean EOF");
    }

    #[tokio::test]
    async fn nar_stream_body_ends_authoritatively_at_final_chunk_without_extra_poll() {
        use http_body::Body;

        struct TwoChunks(u8);
        #[async_trait::async_trait]
        impl NarChunkSource for TwoChunks {
            async fn next_chunk(&mut self) -> Option<Result<Bytes, io::Error>> {
                let step = self.0;
                self.0 += 1;
                match step {
                    0 => Some(Ok(Bytes::from_static(b"abc"))),
                    1 => Some(Ok(Bytes::from_static(b"de"))),
                    _ => None,
                }
            }
        }

        let stream = NarStream::new(5, Box::new(TwoChunks(0)));
        let mut body = NarStreamBody::new(stream);
        let first = body.frame().await.expect("first").expect("ok");
        assert_eq!(first.data_ref().map(|b| &b[..]), Some(&b"abc"[..]));
        assert!(!body.is_end_stream(), "not ended before final chunk");
        let second = body.frame().await.expect("second").expect("ok");
        assert_eq!(second.data_ref().map(|b| &b[..]), Some(&b"de"[..]));
        assert!(
            body.is_end_stream(),
            "clean stream EOF must mark final chunk authoritatively without another poll"
        );
    }

    #[tokio::test]
    async fn nar_stream_body_with_pending_error_at_declared_size_is_not_end_stream() {
        use http_body::Body;

        // 3 + 2 == declared_size (5), followed by a terminal error: must NOT report is_end_stream.
        let leaves = vec![Bytes::from_static(b"abc"), Bytes::from_static(b"de")];
        let stream = NarStream::new(5, Box::new(GoodThenFail { leaves, idx: 0 }));
        let mut body = NarStreamBody::new(stream);
        let first = body.frame().await.expect("first").expect("ok");
        assert_eq!(first.data_ref().map(|b| &b[..]), Some(&b"abc"[..]));
        assert!(!body.is_end_stream());
        let second = body.frame().await.expect("second").expect("ok");
        assert_eq!(second.data_ref().map(|b| &b[..]), Some(&b"de"[..]));
        assert!(
            !body.is_end_stream(),
            "matching declared size must NOT mark end-of-stream when an error is pending"
        );
        assert!(body.frame().await.expect("error frame").is_err());
    }

    #[tokio::test]
    async fn correlated_path_content_length_is_the_signed_size_not_the_collected_len() {
        // AC#4 / MED-6: on the correlated path the Content-Length is the SIGNED expected_size,
        // even for a buffering `from_collected` adapter whose body is shorter (Nix then sees a
        // truncation and refetches; gate-2 backstops correctness).
        let stream = NarStream::from_collected(vec![0u8; 50]); // declared/collected = 50
        let resp = streaming_response(
            stream,
            Some(SignedNarSize::from_verified_narinfo(100)),
            "peer:test".to_string(),
        ); // signed size = 100
        assert_eq!(
            resp.headers
                .get(http::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok()),
            Some("100"),
            "Content-Length is the SIGNED size (100), not the collected len (50)"
        );

        // Cold-start None path: no Content-Length (chunked).
        let stream2 = NarStream::from_collected(vec![0u8; 50]);
        let resp2 = streaming_response(stream2, None, "peer:test".to_string());
        assert!(
            resp2.headers.get(http::header::CONTENT_LENGTH).is_none(),
            "the cold-start None path is chunked (no Content-Length)"
        );
    }
}
