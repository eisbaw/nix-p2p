//! [`Libp2pTransport`] - the libp2p [`NarTransfer`]: fetch a NAR from a provider peer by
//! streaming it over the shared swarm's Bao-authenticated `/nix-p2p/<scope>/nar/4`
//! libp2p-stream protocol. It honours the [`SafetyEnvelope`] and signed NarSize header,
//! and exposes only leaves authenticated against the requested BLAKE3. TASK-62 inc3 adds the
//! true-streaming [`NarTransfer::fetch_stream`] override (leaves reach the HTTP body as they
//! authenticate); the legacy collecting [`NarTransfer::fetch`] `Vec` path remains for callers
//! not yet migrated off it.
//!
//! # ADR (TASK-156): native libp2p dispatch + rollout-only legacy reader
//!
//! [`Libp2pTransport`] is registered under its real [`TransportTag::Libp2p`] and
//! accepts only [`TransportOffer::Libp2p`]. This lets one registry hold real iroh and
//! libp2p backends simultaneously under distinct keys.
//!
//! Coordinated rollout still has to consume records written before tag 2 existed.
//! [`LegacyIrohTagLibp2pAdapter`] is the explicit, internal reader for those records:
//! it translates the old self-serve NodeId locator into a libp2p offer with no relay
//! hints, then calls the native transport. It does NOT implement iroh and is never
//! installed as a native backend. [`peer_fabric::TransferRegistry`] stores it in a
//! separate compatibility-fallback namespace where a future real iroh backend always
//! wins, independent of registration order. New records are never written through
//! this adapter.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use libp2p::PeerId;
use peer_fabric::{
    Blake3Digest, InflightMeter, Lookup, NarStream, NarTransfer, NodeId, RelayHints,
    SafetyEnvelope, SignedNarSize, TransferError, TransportOffer, TransportTag,
};

use crate::keys::peer_id_of_provider;
use crate::locator::Libp2pNodeLocator;
use crate::nar::MeteredNarStream;
use crate::swarm::{
    AuthorizedConnection, FetchOutcome, NarFetchRequest, NarStreamOutcome, SwarmHandle,
};

/// Smallest ping RTT up to which a provider is offered LZ4 fast plus raw instead of zstd: a LAN
/// segment, as opposed to a WireGuard-like or wider link. zstd level 3 compresses ~120 MB/s
/// per core and the holder runs it once per stream, so under Nix's 16 parallel downloads it
/// was the holder's bottleneck at a 1 ms LAN (1-24 MB/s per stream against the 9 MB/s
/// upstream; 27 MiB NAR: zstd 221 ms vs dump 44 ms + BLAKE3 16 ms). Bandwidth calibration
/// cannot draw this line (at 1 ms it read 9-34 MB/s under host load, at 20 ms 6-20 MB/s),
/// nor can the smoothed RTT: pings queue behind the bulk data on the same connection.
pub const RAW_NAR_MAX_RTT: Duration = Duration::from_millis(5);

/// Whether to offer zstd to a provider with smallest ping RTT `min_rtt`. Unknown RTT (not
/// a pinged LAN peer) keeps zstd, the safe choice on a slow link.
pub fn offer_zstd(min_rtt: Option<Duration>) -> bool {
    min_rtt.is_none_or(|rtt| rtt > RAW_NAR_MAX_RTT)
}

fn nar_accept(min_rtt: Option<Duration>) -> u8 {
    if offer_zstd(min_rtt) {
        peer_fabric::ACCEPT_RAW_AND_ZSTD
    } else {
        peer_fabric::ACCEPT_RAW_AND_LZ4
    }
}

/// The libp2p [`NarTransfer`]. Holds a [`SwarmHandle`] to drive the shared swarm's NAR
/// request-response protocol, and the in-fabric [`Libp2pNodeLocator`] so every dial is
/// driven by the current offer plus explicit DHT resolution, never by an unqualified
/// provider address an earlier query happened to leave in the shared routing table.
pub struct Libp2pTransport {
    handle: SwarmHandle,
    /// The SAME locator instance the fabric exposes on its `node_locator()` axis (a
    /// shared [`Arc`], so it appends to the fabric's ONE [`peer_fabric::ExposureLedger`]).
    /// Reusing it keeps the `DialInfo` inside the fabric (the seam keeps it out of the
    /// serving layer, `peer-fabric/src/capabilities.rs`) and keeps the OurNodeId->DhtNode
    /// exposure accounting in one place rather than re-threading the ledger here.
    locator: Arc<Libp2pNodeLocator>,
}

impl Libp2pTransport {
    /// A transport driving `handle`, resolving provider dial addresses through `locator`.
    pub fn new(handle: SwarmHandle, locator: Arc<Libp2pNodeLocator>) -> Self {
        Libp2pTransport { handle, locator }
    }

    /// Resolve WHERE `node` (libp2p `peer`) is dialable and establish ONE exact authorized
    /// connection, returning it plus the remaining stream-open budget. Shared by the collecting
    /// [`fetch`](NarTransfer::fetch) and the streaming [`fetch_stream`](NarTransfer::fetch_stream)
    /// so BOTH dial identically: one absolute `dial_timeout` covers route establishment AND the
    /// exact stream-open (spending it independently on each would silently double the caller's
    /// latency bound), and no caller injects the provider or relay address. A locator
    /// miss/unavailable or a failed connect is a pre-open `NotOpened`-class
    /// [`TransferError::Unavailable`] - the provider was UNREACHABLE at every resolved candidate.
    async fn establish_authorized_route(
        &self,
        node: NodeId,
        relay_hints: RelayHints,
        peer: PeerId,
        dial_timeout: Duration,
        reuse_existing: bool,
    ) -> Result<(AuthorizedConnection, Duration), TransferError> {
        match self.locator.locate_libp2p_offer(&node, relay_hints).await {
            Lookup::Found(plan) => {
                let addresses: Vec<String> = plan
                    .direct
                    .iter()
                    .chain(plan.circuits.iter())
                    .map(ToString::to_string)
                    .collect();
                tracing::info!(
                    provider = %node,
                    addresses = %addresses.join(", "),
                    direct_candidates = plan.direct.len(),
                    transient_circuit_candidates = plan.circuits.len(),
                    "fabric-libp2p: resolved provider dial address(es); establishing an exact authorized route"
                );

                // One absolute budget covers BOTH route establishment and exact stream-open.
                // Explicit DialOpts carry the candidate addresses and disable behaviour extension,
                // so neither direct nor circuit coordinates are persisted as ambient provider
                // routing state.
                let dial_deadline = tokio::time::Instant::now() + dial_timeout;
                let connect_budget =
                    dial_deadline.saturating_duration_since(tokio::time::Instant::now());
                let connected = if plan.circuits.is_empty() {
                    self.handle
                        .connect_direct(peer, plan.direct, connect_budget, reuse_existing)
                        .await
                } else {
                    self.handle
                        .connect_transient(peer, plan.circuits, connect_budget, reuse_existing)
                        .await
                };
                let connection = match connected {
                    Ok(connection) => connection,
                    Err(error) => {
                        tracing::warn!(
                            provider = %node,
                            %peer,
                            error = %error,
                            addresses = %addresses.join(", "),
                            "fabric-libp2p: NAR fetch UNREACHABLE - no exact authorized route established, so the NAR substream was NotOpened"
                        );
                        return Err(TransferError::Unavailable(format!(
                            "libp2p NAR substream was NotOpened: exact authorized route to provider {node} failed at every resolved candidate: {error}"
                        )));
                    }
                };
                if let Some(relay) = connection.relay_peer() {
                    self.locator.record_selected_relay(peer, relay);
                }
                tracing::debug!(
                    provider = %node,
                    %peer,
                    connection = %connection.id,
                    route = ?connection.route,
                    "fabric-libp2p: selected exact authorized connection for NAR fetch"
                );

                let stream_budget =
                    dial_deadline.saturating_duration_since(tokio::time::Instant::now());
                Ok((connection, stream_budget))
            }
            Lookup::Miss => Err(TransferError::Unavailable(format!(
                "libp2p NAR substream was NotOpened: node-locator knows no DHT dial \
                 address for provider {node} right now (kad peer-routing miss)"
            ))),
            Lookup::Unavailable(why) => Err(TransferError::Unavailable(format!(
                "libp2p NAR substream was NotOpened: node-locator could not resolve \
                 provider {node}: {why}"
            ))),
        }
    }
}

#[async_trait]
impl NarTransfer for Libp2pTransport {
    fn tag(&self) -> TransportTag {
        TransportTag::Libp2p
    }

    async fn fetch(
        &self,
        content: &Blake3Digest,
        offer: &TransportOffer,
        expected_size: Option<SignedNarSize>,
        envelope: &SafetyEnvelope,
    ) -> Result<Vec<u8>, TransferError> {
        // The locator is the provider's ed25519 NodeId; derive its libp2p PeerId.
        let (node, relay_hints) = match offer {
            TransportOffer::Libp2p { node, relay_hints } => (*node, *relay_hints),
            other => {
                return Err(TransferError::WrongOffer {
                    expected: TransportTag::Libp2p,
                    got: other.tag(),
                });
            }
        };
        let peer = peer_id_of_provider(&node).ok_or_else(|| {
            TransferError::Unavailable(format!(
                "provider {node} is not a valid ed25519 peer id, cannot dial over libp2p"
            ))
        })?;

        // Resolve WHERE the provider is dialable inside the fabric. The locator first queries the
        // provider through raw kad and retains only direct coordinates. A reachable direct route
        // wins and performs no relay-hint queries. Otherwise it reads the exact offer's bounded,
        // signature-bound RelayHints, resolves each relay address through raw kad, and constructs
        // transient circuit candidates; the provider-independent known-relay set is rollout-only
        // fallback for an actually empty legacy hint set. No caller injects the provider or relay
        // address.
        //
        // Neither direct nor circuit candidates enter kad: exact DialOpts carry them for this one
        // route establishment, and the resulting ConnectionId's observed route is checked against
        // current offer authority. This prevents an ambient unsigned circuit from satisfying the
        // request while preserving every unrelated connection for concurrent transfers.
        // Miss/Unavailable fail verbosely so the fetch driver can continue to another offer or
        // upstream.
        //
        // Resolution runs per FETCH (i.e. per offer), so a record with N libp2p offers
        // would record N OurNodeId disclosures for the same provider; libp2p is one offer
        // per record today, so this is once-per-provider in practice.
        //
        // TOTAL-TIMEOUT SCOPE (TASK-157, codex DEEP-gate finding): the envelope's total bound
        // wraps the WHOLE remote operation - DHT resolution AND the dial+stream - so a hanging
        // kad resolution is bounded too. Previously it wrapped only the transfer, so a stuck
        // `locate` escaped the envelope (bounded only by kad's own query timeout) and the whole
        // `NarTransfer::fetch` could run for that PLUS `total_timeout`. `dial_timeout` and
        // `body_idle_timeout` remain the finer-grained bounds enforced INSIDE the transfer.
        let content = *content;
        let total_timeout = envelope.total_timeout;
        let dial_timeout = envelope.dial_timeout;
        let body_idle_timeout = envelope.body_idle_timeout;
        let remote = async {
            // STREAM the NAR over the exact route authorized by `establish_authorized_route`.
            // The connection ID is passed unchanged into the vendored libp2p-stream control;
            // there is no peer-wide random selection, auto-dial, or fallback to an ambient
            // wrong-relay connection.
            let (connection, stream_budget) = self
                .establish_authorized_route(node, relay_hints, peer, dial_timeout, true)
                .await?;
            match self
                .handle
                .fetch_nar_streaming_attributed_on_connection(
                    peer,
                    connection.id,
                    NarFetchRequest::new(
                        content,
                        expected_size,
                        stream_budget,
                        body_idle_timeout,
                        nar_accept(self.handle.lan_min_rtt(&peer)),
                    ),
                )
                .await?
            {
                FetchOutcome::Ok(fetch) => Ok(fetch.bytes),
                FetchOutcome::NotOpened(err) | FetchOutcome::DroppedBeforeRequest(err) => {
                    tracing::warn!(
                        provider = %node, %peer, error = %err,
                        connection = %connection.id,
                        route = ?connection.route,
                        "fabric-libp2p: NAR fetch UNREACHABLE - the exact authorized NAR substream never opened"
                    );
                    Err(err)
                }
                FetchOutcome::ProtocolIncompatible(err) => {
                    tracing::info!(
                        provider = %node, %peer, error = %err,
                        connection = %connection.id,
                        route = ?connection.route,
                        "fabric-libp2p: provider reached but required /nar/4 is unsupported; no /nar/3 downgrade"
                    );
                    Err(err)
                }
                FetchOutcome::OpenedThenFailed(err) => {
                    tracing::info!(
                        provider = %node, %peer, error = %err,
                        connection = %connection.id,
                        route = ?connection.route,
                        "fabric-libp2p: NAR fetch reached the provider on the exact authorized connection but the transfer failed - NOT an unreachability"
                    );
                    Err(err)
                }
            }
        };

        match tokio::time::timeout(total_timeout, remote).await {
            Ok(result) => result,
            Err(_elapsed) => Err(TransferError::Unavailable(format!(
                "libp2p fetch exceeded the total timeout {total_timeout:?}"
            ))),
        }
    }

    /// TASK-62 AC#6: the TRUE-STREAMING override. Dial identically to [`fetch`](Self::fetch),
    /// but instead of collecting the whole NAR into a `Vec`, hand the OWNED substream to the
    /// promoted [`nar::open_nar_response_stream`](crate::nar) reader and return a
    /// [`NarStream`] whose Bao-authenticated leaves are pulled by the HTTP body as they arrive.
    /// So `PeerFabricNarSource` commits the `200` and begins the body BEFORE the final peer
    /// leaf arrives (time-to-first-byte overlap; fetcher RSS decouples from NarSize).
    async fn fetch_stream(
        &self,
        content: &Blake3Digest,
        offer: &TransportOffer,
        expected_size: Option<SignedNarSize>,
        envelope: &SafetyEnvelope,
    ) -> Result<NarStream, TransferError> {
        let (node, relay_hints) = match offer {
            TransportOffer::Libp2p { node, relay_hints } => (*node, *relay_hints),
            other => {
                return Err(TransferError::WrongOffer {
                    expected: TransportTag::Libp2p,
                    got: other.tag(),
                });
            }
        };
        let peer = peer_id_of_provider(&node).ok_or_else(|| {
            TransferError::Unavailable(format!(
                "provider {node} is not a valid ed25519 peer id, cannot dial over libp2p"
            ))
        })?;
        let content = *content;
        let total_timeout = envelope.total_timeout;
        let dial_timeout = envelope.dial_timeout;
        let body_idle_timeout = envelope.body_idle_timeout;
        // The in-flight meter for THIS transfer's fetch->HTTP handoff (AC#2/AC#7). The
        // depth-bounded channel inside `open_nar_response_stream` is what actually caps
        // resident bytes; the meter records the high-water mark for the backpressure oracle.
        let meter = Arc::new(InflightMeter::new());

        // THE ABSOLUTE TRANSFER DEADLINE (TASK-62 HIGH-1): one envelope over the WHOLE operation
        // - route + header AND the streamed body - matching the collecting `fetch`, which wrapped
        // everything in `total_timeout`. The header phase is bounded by `timeout_at(deadline,..)`
        // below; the SAME deadline is carried into the producer, which cancels the pump/verifier
        // and surfaces a terminal Err on expiry. Without this the streamed body would have only
        // the RENEWABLE `body_idle_timeout`, letting a dribbling hostile peer hold the committed
        // response open past `total_timeout`.
        let transfer_deadline = tokio::time::Instant::now() + total_timeout;
        // The immutable inputs of every attempt (the meter is shared: one high-water mark per
        // TRANSFER, not per attempt).
        let fetch = StreamFetch {
            node,
            relay_hints,
            peer,
            content,
            expected_size,
            meter: Arc::clone(&meter),
            dial_timeout,
            body_idle_timeout,
            transfer_deadline,
        };
        // First attempt: a pooled live connection is reused when one exists.
        let metered = match self.attempt_stream_fetch(&fetch, true).await {
            AttemptOutcome::Ok(metered) => metered,
            // The provider never saw the request — typically a substream that opened on a
            // pooled connection the remote had already closed, so only the request write
            // failed. That is not a provider verdict: this holder is still the KNOWN holder,
            // so the never-slower recovery is ONE fresh exact dial — no directory
            // re-discovery, no provider re-ranking, no exit to the upstream fallback —
            // bounded by the REMAINING transfer deadline so it can never be slower than
            // the single attempt it replaces.
            AttemptOutcome::NotReached(err) => {
                let remaining =
                    transfer_deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    return Err(err);
                }
                tracing::info!(
                    provider = %node,
                    %peer,
                    error = %err,
                    "fabric-libp2p: the NAR request never reached the provider - one fresh-dial \
                     retry, no re-discovery"
                );
                let retry = StreamFetch {
                    dial_timeout: remaining.min(fetch.dial_timeout),
                    ..fetch
                };
                match self.attempt_stream_fetch(&retry, false).await {
                    AttemptOutcome::Ok(metered) => metered,
                    AttemptOutcome::NotReached(retry_err) | AttemptOutcome::NoRetry(retry_err) => {
                        return Err(retry_err);
                    }
                }
            }
            // Dialing again cannot remedy local saturation or a provider verdict.
            AttemptOutcome::NoRetry(err) => return Err(err),
        };
        let declared_size = metered.declared_size;
        Ok(NarStream::new(declared_size, Box::new(metered)))
    }
}

/// Only a route, negotiation or delivery failure warrants a fresh dial to the same holder.
enum AttemptOutcome {
    Ok(MeteredNarStream),
    NotReached(TransferError),
    NoRetry(TransferError),
}

/// The inputs of one streamed fetch attempt over a KNOWN holder. Built once per
/// [`NarTransfer::fetch_stream`] and reused by its one recovery attempt (only the dial
/// budget shrinks, to the REMAINING transfer deadline, so the retry can never be slower
/// than the single attempt it replaces).
struct StreamFetch {
    node: NodeId,
    relay_hints: RelayHints,
    peer: PeerId,
    content: Blake3Digest,
    expected_size: Option<SignedNarSize>,
    meter: Arc<InflightMeter>,
    dial_timeout: Duration,
    body_idle_timeout: Duration,
    transfer_deadline: tokio::time::Instant,
}

impl Libp2pTransport {
    /// One streamed fetch attempt: route establishment (reusing a pooled live connection iff
    /// `reuse_existing`), exact substream open, request delivery, header phase. Bounded by the
    /// caller's absolute `transfer_deadline` (TASK-62 HIGH-1), so a retry inside the same
    /// deadline can never be slower than the single attempt it replaces.
    async fn attempt_stream_fetch(
        &self,
        fetch: &StreamFetch,
        reuse_existing: bool,
    ) -> AttemptOutcome {
        let established = async {
            let started = std::time::Instant::now();
            let (connection, stream_budget) = match self
                .establish_authorized_route(
                    fetch.node,
                    fetch.relay_hints,
                    fetch.peer,
                    fetch.dial_timeout,
                    reuse_existing,
                )
                .await
            {
                Ok(route) => route,
                Err(err) => return AttemptOutcome::NotReached(err),
            };
            let dial_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            match self
                .handle
                .open_nar_stream_attributed_on_connection(
                    fetch.peer,
                    connection.id,
                    NarFetchRequest::new(
                        fetch.content,
                        fetch.expected_size,
                        stream_budget,
                        fetch.body_idle_timeout,
                        nar_accept(self.handle.lan_min_rtt(&fetch.peer)),
                    ),
                    Arc::clone(&fetch.meter),
                    fetch.transfer_deadline,
                )
                .await
            {
                NarStreamOutcome::Ok(metered) => {
                    let dial_and_headers_ms =
                        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    tracing::debug!(
                        target: "request_timing",
                        provider = %fetch.node,
                        peer = %fetch.peer,
                        content = %fetch.content,
                        declared_size = metered.declared_size,
                        dial_ms,
                        dial_and_headers_ms,
                        reuse_existing,
                        "PEER-DIAL-AND-HEADERS"
                    );
                    AttemptOutcome::Ok(metered)
                }
                NarStreamOutcome::LocalQueueFull(err) => AttemptOutcome::NoRetry(err),
                NarStreamOutcome::NotOpened(err) => {
                    tracing::warn!(
                        provider = %fetch.node, peer = %fetch.peer, error = %err,
                        "fabric-libp2p: NAR stream UNREACHABLE - the exact authorized NAR substream never opened"
                    );
                    AttemptOutcome::NotReached(err)
                }
                NarStreamOutcome::ProtocolIncompatible(err) => {
                    tracing::info!(
                        provider = %fetch.node, peer = %fetch.peer, error = %err,
                        "fabric-libp2p: provider reached but required /nar/4 is unsupported; no /nar/3 downgrade"
                    );
                    AttemptOutcome::NoRetry(err)
                }
                NarStreamOutcome::OpenedThenFailed(err) => {
                    tracing::info!(
                        provider = %fetch.node, peer = %fetch.peer, error = %err,
                        "fabric-libp2p: NAR stream reached the provider but the header phase failed - NOT an unreachability"
                    );
                    AttemptOutcome::NoRetry(err)
                }
            }
        };
        match tokio::time::timeout_at(fetch.transfer_deadline, established).await {
            Ok(outcome) => outcome,
            Err(_elapsed) => AttemptOutcome::NotReached(TransferError::Unavailable(
                "libp2p fetch_stream header phase exceeded the total timeout".to_string(),
            )),
        }
    }
}

/// Rollout-only reader for pre-TASK-156 records whose libp2p provider was encoded
/// using the historical `Iroh { node }` offer. This adapter performs libp2p I/O;
/// its name and logs keep that fact explicit. It is registered only in the
/// compatibility-fallback namespace, never under the native backend map.
pub(crate) struct LegacyIrohTagLibp2pAdapter {
    native: Arc<Libp2pTransport>,
}

impl LegacyIrohTagLibp2pAdapter {
    pub(crate) fn new(native: Arc<Libp2pTransport>) -> Self {
        Self { native }
    }

    fn translate_offer(offer: &TransportOffer) -> Result<TransportOffer, TransferError> {
        let node = match offer {
            TransportOffer::Iroh { node } => *node,
            other => {
                return Err(TransferError::WrongOffer {
                    expected: TransportTag::Iroh,
                    got: other.tag(),
                });
            }
        };
        tracing::debug!(
            provider = %node,
            "fabric-libp2p: reading legacy Iroh-tag provider record through the rollout-only libp2p adapter"
        );
        Ok(TransportOffer::Libp2p {
            node,
            relay_hints: RelayHints::empty(),
        })
    }
}

#[async_trait]
impl NarTransfer for LegacyIrohTagLibp2pAdapter {
    fn tag(&self) -> TransportTag {
        // This is the legacy OFFER tag consumed by the adapter, not the transport it
        // runs. The real backend remains registered as TransportTag::Libp2p.
        TransportTag::Iroh
    }

    async fn fetch(
        &self,
        content: &Blake3Digest,
        offer: &TransportOffer,
        expected_size: Option<SignedNarSize>,
        envelope: &SafetyEnvelope,
    ) -> Result<Vec<u8>, TransferError> {
        let translated = Self::translate_offer(offer)?;
        self.native
            .fetch(content, &translated, expected_size, envelope)
            .await
    }

    async fn fetch_stream(
        &self,
        content: &Blake3Digest,
        offer: &TransportOffer,
        expected_size: Option<SignedNarSize>,
        envelope: &SafetyEnvelope,
    ) -> Result<NarStream, TransferError> {
        let translated = Self::translate_offer(offer)?;
        self.native
            .fetch_stream(content, &translated, expected_size, envelope)
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    use peer_fabric::{PeerFabric, ServeBudget};
    use proc_supervisor::TaskSupervisor;

    use super::*;
    use crate::fabric::Libp2pFabric;
    use crate::nar::{CatalogNarSupplier, CatalogProbe, ProbedSource, ProbedSupply, ServeGate};
    use crate::swarm::NodeConfig;

    #[test]
    fn raw_nars_only_on_a_low_rtt_lan() {
        assert_eq!(nar_accept(None), peer_fabric::ACCEPT_RAW_AND_ZSTD);
        assert_eq!(
            nar_accept(Some(RAW_NAR_MAX_RTT)),
            peer_fabric::ACCEPT_RAW_AND_LZ4
        );
        assert_eq!(
            nar_accept(Some(RAW_NAR_MAX_RTT + Duration::from_nanos(1))),
            peer_fabric::ACCEPT_RAW_AND_ZSTD
        );
        assert!(offer_zstd(None), "unknown RTT keeps zstd");
        assert!(!offer_zstd(Some(Duration::from_millis(1))));
        assert!(!offer_zstd(Some(RAW_NAR_MAX_RTT)));
        assert!(
            offer_zstd(Some(Duration::from_millis(20))),
            "WireGuard-like"
        );
    }

    struct BlockingPass2Probe {
        content: Blake3Digest,
        body: PathBuf,
        counter: PathBuf,
        pass2_ready: PathBuf,
        pass2_release: PathBuf,
    }

    impl CatalogProbe for BlockingPass2Probe {
        fn probe(&self, content: &Blake3Digest) -> Option<ProbedSupply> {
            (content == &self.content).then(|| {
                let script = "n=$(cat \"$1\" 2>/dev/null || printf 0); n=$((n + 1)); \
                     printf %s \"$n\" > \"$1\"; \
                     if [ \"$n\" -eq 1 ]; then cat \"$2\"; exit $?; fi; \
                     head -c 65536 \"$2\"; : > \"$3\"; \
                     while [ ! -e \"$4\" ]; do sleep 0.01; done; \
                     tail -c +65537 \"$2\"";
                ProbedSupply {
                    declared_size: std::fs::metadata(&self.body)
                        .expect("test NAR exists")
                        .len(),
                    source: ProbedSource::Process {
                        program: PathBuf::from("sh"),
                        args: vec![
                            OsString::from("-c"),
                            OsString::from(script),
                            OsString::from("compat-stream-probe"),
                            self.counter.clone().into_os_string(),
                            self.body.clone().into_os_string(),
                            self.pass2_ready.clone().into_os_string(),
                            self.pass2_release.clone().into_os_string(),
                        ],
                    },
                }
            })
        }
    }

    struct TempTestFiles(Vec<PathBuf>);

    impl Drop for TempTestFiles {
        fn drop(&mut self) {
            for path in &self.0 {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    fn test_file_path(stem: &str, nonce: &str) -> PathBuf {
        std::env::temp_dir().join(format!("nix-p2p-compat-stream-{stem}-{nonce}"))
    }

    async fn listen_loopback(fabric: &Libp2pFabric) -> libp2p::Multiaddr {
        fabric
            .handle()
            .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .expect("listen bound");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(addr) = fabric.handle().listen_addrs().await.into_iter().next() {
                return addr;
            }
            assert!(Instant::now() < deadline, "no listen address bound in time");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The compatibility fallback adapter must delegate `fetch_stream` to the native streaming
    /// transport rather than falling back to the trait default (`NarStream::from_collected`),
    /// so the first authenticated leaf reaches the consumer before the provider finishes the
    /// transfer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn legacy_iroh_tag_adapter_streams_first_leaf_before_transfer_completes() {
        let body = (0..((64 * 1024) + 37))
            .map(|index| (index as u8).wrapping_mul(31))
            .collect::<Vec<_>>();
        let content = Blake3Digest::from_raw_nar(&body);
        let nonce = format!(
            "{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        );
        let body_path = test_file_path("body", &nonce);
        let counter = test_file_path("counter", &nonce);
        let pass2_ready = test_file_path("pass2-ready", &nonce);
        let pass2_release = test_file_path("pass2-release", &nonce);
        let _cleanup = TempTestFiles(vec![
            body_path.clone(),
            counter.clone(),
            pass2_ready.clone(),
            pass2_release.clone(),
        ]);
        std::fs::write(&body_path, &body).expect("write test NAR");

        let scope = format!("compat-stream-{nonce}");
        let bootstrap = Libp2pFabric::start(
            NodeConfig::new([0x31; 32])
                .with_network_scope(scope.clone())
                .with_relay_server(false),
        )
        .expect("start bootstrap fabric");
        let boot_addr = listen_loopback(&bootstrap).await;
        let boot_peer = bootstrap.peer_id();

        let provider = Libp2pFabric::start(
            NodeConfig::new([0x32; 32])
                .with_network_scope(scope.clone())
                .with_relay_server(false),
        )
        .expect("start provider fabric");
        let _provider_addr = listen_loopback(&provider).await;

        let consumer = Libp2pFabric::start(
            NodeConfig::new([0x33; 32])
                .with_network_scope(scope)
                .with_relay_server(false),
        )
        .expect("start consumer fabric");
        let _consumer_addr = listen_loopback(&consumer).await;

        let supervisor = TaskSupervisor::new();
        let supplier = Arc::new(CatalogNarSupplier::new(
            BlockingPass2Probe {
                content,
                body: body_path.clone(),
                counter: counter.clone(),
                pass2_ready: pass2_ready.clone(),
                pass2_release: pass2_release.clone(),
            },
            "unused-helper",
        ));
        let gate = Arc::new(
            ServeGate::new(
                ServeBudget {
                    max_nar_bytes_uncompressed_nar: 1 << 20,
                    max_inflight_bytes_uncompressed_nar: 1 << 20,
                    max_serve_duration: Duration::from_secs(15),
                },
                supplier,
                supervisor.handle(),
            )
            // Force the two-pass streaming path so pass 2 pauses after the first 64 KiB leaf.
            .with_inline_pass1_buffer_max(None),
        );
        provider.handle().install_serve(gate).await;

        for fabric in [&provider, &consumer] {
            fabric
                .handle()
                .add_address(boot_peer, boot_addr.clone())
                .await;
            fabric
                .handle()
                .dial(boot_addr.clone())
                .await
                .expect("dial bootstrap");
            let _ = fabric.handle().bootstrap().await;
            let deadline = Instant::now() + Duration::from_secs(10);
            while fabric.handle().routing_peers().await < 1 {
                assert!(
                    Instant::now() < deadline,
                    "routing table did not reach bootstrap peer in time"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }

        let legacy_reader = consumer
            .transfer(TransportTag::Iroh)
            .expect("compatibility fallback adapter registered on Libp2pFabric");
        assert_eq!(legacy_reader.tag(), TransportTag::Iroh);

        let envelope = SafetyEnvelope {
            dial_timeout: Duration::from_secs(5),
            body_idle_timeout: Duration::from_secs(5),
            total_timeout: Duration::from_secs(15),
        };

        // Wrong offer tag is rejected cleanly before dialing.
        let wrong = legacy_reader
            .fetch_stream(
                &content,
                &TransportOffer::libp2p(provider.node_id()),
                Some(SignedNarSize::from_verified_narinfo(body.len() as u64)),
                &envelope,
            )
            .await;
        assert!(
            matches!(
                wrong,
                Err(TransferError::WrongOffer {
                    expected: TransportTag::Iroh,
                    got: TransportTag::Libp2p,
                })
            ),
            "expected WrongOffer for Libp2p offer on compat adapter, got {wrong:?}"
        );

        // Wait until the consumer's DHT peer-routing can resolve the provider.
        let locator = consumer.node_locator().expect("locator present");
        let locate_deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if matches!(
                locator
                    .locate(
                        &provider.node_id(),
                        &peer_fabric::ResolutionPolicy::PublicInfrastructure
                    )
                    .await,
                Lookup::Found(_)
            ) {
                break;
            }
            assert!(
                Instant::now() < locate_deadline,
                "consumer never located provider through bootstrap DHT"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let offer = TransportOffer::Iroh {
            node: provider.node_id(),
        };

        // Opening the stream and receiving the first authenticated 64 KiB leaf must succeed
        // BEFORE `pass2_release` exists. Without `LegacyIrohTagLibp2pAdapter::fetch_stream`,
        // the trait default collects the entire NAR and deadlocks here until timeout.
        let mut stream = tokio::time::timeout(
            Duration::from_secs(5),
            legacy_reader.fetch_stream(
                &content,
                &offer,
                Some(SignedNarSize::from_verified_narinfo(body.len() as u64)),
                &envelope,
            ),
        )
        .await
        .expect("compat fetch_stream must return headers before pass 2 completes")
        .expect("compat fetch_stream header phase succeeds");
        assert_eq!(stream.declared_size(), body.len() as u64);

        let first_leaf = tokio::time::timeout(Duration::from_secs(5), stream.next_chunk())
            .await
            .expect("first authenticated leaf must arrive before pass-2 EOF is released")
            .expect("stream yields a first leaf")
            .expect("first leaf authenticates cleanly");
        assert_eq!(&first_leaf[..], &body[..64 * 1024]);

        tokio::time::timeout(Duration::from_secs(5), async {
            while !pass2_ready.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("provider reached the intentional pass-2 pause");
        assert!(
            !pass2_release.exists(),
            "first authenticated leaf reached consumer before pass-2 tail/EOF was released"
        );

        std::fs::write(&pass2_release, []).expect("release pass 2");
        let mut received = first_leaf.to_vec();
        while let Some(chunk) = tokio::time::timeout(Duration::from_secs(5), stream.next_chunk())
            .await
            .expect("remaining chunks arrive promptly after pass-2 release")
        {
            received.extend_from_slice(&chunk.expect("chunk authenticates cleanly"));
        }
        assert_eq!(received, body);
        assert_eq!(
            std::fs::read_to_string(&counter).unwrap().trim(),
            "2",
            "two-pass streaming path executed"
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            while supervisor.process_jobs().active_len() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("supervised child exits cleanly");
    }
}

#[cfg(kani)]
mod offer_proofs {
    use super::*;

    #[kani::proof]
    fn proof_lan_offers_keep_raw_and_only_one_compressor() {
        let nanos: u32 = kani::any();
        kani::assume(nanos < 1_000_000_000);
        let seconds: u64 = kani::any();
        let known: bool = kani::any();
        let rtt = known.then_some(Duration::new(seconds, nanos));
        let mask = nar_accept(rtt);
        assert_eq!(
            mask,
            if known && seconds == 0 && nanos <= 5_000_000 {
                0b101
            } else {
                0b011
            }
        );
        assert_ne!(mask & peer_fabric::ACCEPT_RAW, 0);
    }
}
