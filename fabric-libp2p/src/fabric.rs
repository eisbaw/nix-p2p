//! [`Libp2pFabric`] - the concrete [`PeerFabric`] for the libp2p backend. It exposes
//! the content-discovery axes (directory + announcer) AND, from TASK-151, the transport
//! (always) and the serve axis (when built with a supplier), all over the SAME swarm.
//! From TASK-159 the node-locator axis resolves a provider's dial address through kad
//! peer-routing; TASK-169 has the transport drive its dial off that SAME locator (the
//! resolve-then-dial lives inside the fabric). The hold-query / LAN axes remain `None`
//! (hold-query is unimplemented; NAT traversal for residential peers is TASK-168).

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use libp2p::PeerId;
use peer_fabric::{
    AvailabilityAnnouncer, ContentKey, Disclosed, Exposure, ExposureLedger, LocalPeerDiscovery,
    NarServer, NarTransfer, NodeId, NodeLocator, PeerFabric, PeerHoldQuery, ProviderDirectory,
    Recipient, RelayHints, TransferRegistry, TransportTag,
};
use proc_supervisor::TaskSupervisor;

use crate::announcer::Libp2pAvailabilityAnnouncer;
use crate::directory::Libp2pProviderDirectory;
use crate::keys::{RelayHintDerivationError, relay_hints_from_circuit_addresses};
use crate::locator::Libp2pNodeLocator;
use crate::nar::Libp2pNarSupplier;
use crate::persist::{
    StateDirInit, StateDirLock, check_state_dir_trichotomy, init_empty_floor_sidecars,
    validate_floor_sidecar_headers, validate_state_initialized_marker,
    write_state_initialized_marker,
};
use crate::server::Libp2pServer;
use crate::swarm::{Node, NodeConfig, NodeError, SwarmHandle};
use crate::transport::{LegacyIrohTagLibp2pAdapter, Libp2pTransport};

/// Revalidate requested reservations under one absolute deadline, including every listener
/// snapshot await. Factored from the fabric method so a pending snapshot can bite the timeout
/// contract without constructing a deliberately wedged swarm worker.
async fn wait_for_live_relay_hints_with<Snapshot, SnapshotFuture>(
    requested: RelayHints,
    timeout: Duration,
    mut snapshot: Snapshot,
) -> Result<RelayHints, RelayHintDerivationError>
where
    Snapshot: FnMut() -> SnapshotFuture,
    SnapshotFuture: Future<Output = Result<RelayHints, RelayHintDerivationError>>,
{
    let requested_count = requested.len();
    let mut latest_live_requested = 0usize;
    let poll = async {
        loop {
            let live = snapshot().await?;
            let live_requested = requested
                .as_slice()
                .iter()
                .filter(|relay| live.as_slice().contains(relay))
                .count();
            latest_live_requested = live_requested;
            if live_requested == requested_count {
                return Ok(live);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };

    match tokio::time::timeout(timeout, poll).await {
        Ok(result) => result,
        Err(_) if requested_count == 0 => {
            Err(RelayHintDerivationError::ListenerReadTimedOut { timeout })
        }
        Err(_) => Err(RelayHintDerivationError::RequestedReservationsNotLive {
            requested: requested_count,
            live: latest_live_requested,
            timeout,
        }),
    }
}

/// The durable sidecar filenames a fabric writes under its `state_dir`. Exposed as the
/// single source for these names so the composition root and fabric enforce the same
/// atomic-initialization trichotomy without string drift.
pub const PROVIDER_FLOOR_FILENAME: &str = "provider-floor-v1.txt";
/// See [`PROVIDER_FLOOR_FILENAME`].
pub const ANNOUNCE_SEQ_FILENAME: &str = "announce-seq-v1.txt";
/// Eager commit marker written last on genuine first boot once all durable files exist.
pub const STATE_INITIALIZED_FILENAME: &str = "state-initialized-v1";

/// The libp2p [`PeerFabric`]. Holds the running [`Node`] (its worker stays alive as
/// long as the fabric does) and the kad-backed capabilities.
pub struct Libp2pFabric {
    node_id: NodeId,
    peer_id: PeerId,
    handle: SwarmHandle,
    ledger: Arc<ExposureLedger>,
    directory: Arc<dyn ProviderDirectory>,
    announcer: Arc<dyn AvailabilityAnnouncer>,
    /// The SAME announcer as `announcer`, kept concretely so the composition root can reach
    /// the durable sequence allocator ([`next_announce_sequence`](Self::next_announce_sequence))
    /// - the seam trait deliberately carries no sequence-allocation method (TASK-185, AC#2).
    announcer_seq: Arc<Libp2pAvailabilityAnnouncer>,
    locator: Arc<dyn NodeLocator>,
    transfers: TransferRegistry,
    server: Option<Arc<dyn NarServer>>,
    /// The SAME server as `server`, kept CONCRETELY (like `announcer_seq`) so the composition
    /// root can wire the per-authenticated-PeerId regenerate amplification cap onto it
    /// ([`set_serve_derive_admission`](Self::set_serve_derive_admission), TASK-297) - the
    /// substrate-neutral [`NarServer`] seam deliberately carries no such method, because the
    /// budget is a `daemon_core` type the fabric cannot name. Both `Arc`s point at the ONE
    /// `Libp2pServer`, so a wiring through this handle is seen by the trait-object serve path.
    /// `None` for a pure consumer (no serve axis).
    provider_server: Option<Arc<Libp2pServer>>,
    /// The supervisor OFF-loop supervised NAR production runs under, owned by a SERVING
    /// fabric so that dropping the fabric SIGKILL-reaps any in-flight `nix-store --dump`
    /// production group (RAII cancellation-safety; TASK-193). `None` for a pure consumer.
    _serve_supervisor: Option<TaskSupervisor>,
    _node: Node,
    /// Exclusive advisory lock on `<state_dir>/.state.lock` held for the lifetime of a durable
    /// fabric. Declared after `_node` so the swarm worker stops before the lock releases.
    _state_lock: Option<Arc<StateDirLock>>,
}

impl Libp2pFabric {
    /// Start a libp2p node for `config` with discovery + the fetch transport, but NOT
    /// serving (no supplier). A pure CONSUMER fabric: `server()` is `None`. The
    /// anti-rollback floor is IN-MEMORY (session-scoped); [`start_durable`] persists it
    /// across restart.
    ///
    /// NON-DURABLE BY CHOICE: this is the session-scoped path for an ephemeral/throwaway
    /// node. The shipped `daemon-libp2p` routes to [`start_durable`] whenever a
    /// `--libp2p-state-dir` is configured (TASK-185), so a production node reloads its floor
    /// and announce sequence on restart; only a node started WITHOUT a state dir uses this
    /// constructor and accepts the session-fresh consequence.
    ///
    /// [`start_durable`]: Self::start_durable
    pub fn start(config: NodeConfig) -> Result<Libp2pFabric, NodeError> {
        Self::assemble(config, None, None)
    }

    /// Start a CONSUMER fabric whose anti-rollback floor + per-key announce sequence are
    /// DURABLY persisted under `state_dir` (TASK-176 #1), so a restarted node still
    /// rejects a rolled-back record and mints a network-effective withdrawal. Each node
    /// needs its OWN `state_dir` (the files are keyed by directory, not identity).
    ///
    /// PRODUCTION-WIRED (TASK-185): the `daemon-libp2p` composition root
    /// (`start_and_join_libp2p`) routes here whenever `Libp2pSourceConfig::state_dir` is
    /// `Some` (from `--libp2p-state-dir`), so the shipped consumer reloads its anti-rollback
    /// floor on restart through the production `run()` path. The provider sibling
    /// [`start_with_supplier_durable`] plus the durable positive-sequence source
    /// ([`Libp2pFabric::next_announce_sequence`]) make a restarted PROVIDER's re-announce win.
    ///
    /// [`start`]: Self::start
    /// [`start_with_supplier_durable`]: Self::start_with_supplier_durable
    pub fn start_durable(
        config: NodeConfig,
        state_dir: PathBuf,
    ) -> Result<Libp2pFabric, NodeError> {
        Self::assemble(config, None, Some(state_dir))
    }

    /// Start a libp2p node that ALSO serves NARs from `supplier` (a substrate-internal
    /// supply seam; the daemon's real catalog-backed supplier is TASK-146). `server()`
    /// is `Some`.
    pub fn start_with_supplier(
        config: NodeConfig,
        supplier: Arc<dyn Libp2pNarSupplier>,
    ) -> Result<Libp2pFabric, NodeError> {
        Self::assemble(config, Some(supplier), None)
    }

    /// A serving fabric ([`start_with_supplier`]) whose floor + announce sequence are
    /// DURABLY persisted under `state_dir` (TASK-176 #1).
    ///
    /// [`start_with_supplier`]: Self::start_with_supplier
    pub fn start_with_supplier_durable(
        config: NodeConfig,
        supplier: Arc<dyn Libp2pNarSupplier>,
        state_dir: PathBuf,
    ) -> Result<Libp2pFabric, NodeError> {
        Self::assemble(config, Some(supplier), Some(state_dir))
    }

    fn assemble(
        mut config: NodeConfig,
        supplier: Option<Arc<dyn Libp2pNarSupplier>>,
        state_dir: Option<PathBuf>,
    ) -> Result<Libp2pFabric, NodeError> {
        // Acquire the cross-process advisory lock BEFORE spawning the swarm or touching
        // durable state files, so two nodes sharing one state_dir fail loud at startup.
        // Then enforce the durable initialization trichotomy:
        //   (a) marker + all fabric sidecars present and valid -> load;
        //   (b) none present (and no orphaned identity file) -> genuine first boot;
        //   (c) any partial/inconsistent subset -> fail closed naming the inconsistency.
        let state_lock = match &state_dir {
            Some(dir) => {
                let lock = StateDirLock::acquire(dir).map_err(NodeError::StateLock)?;
                let required = [
                    STATE_INITIALIZED_FILENAME,
                    ANNOUNCE_SEQ_FILENAME,
                    PROVIDER_FLOOR_FILENAME,
                ];
                match check_state_dir_trichotomy(dir, &required)
                    .map_err(NodeError::StateInconsistent)?
                {
                    StateDirInit::Fresh => {
                        if dir.join("identity-seed-v1").exists() {
                            return Err(NodeError::StateInconsistent(format!(
                                "libp2p state dir {} is INCONSISTENT: identity-seed-v1 exists \
                                 but {STATE_INITIALIZED_FILENAME}, {ANNOUNCE_SEQ_FILENAME}, and \
                                 {PROVIDER_FLOOR_FILENAME} are missing",
                                dir.display()
                            )));
                        }
                        init_empty_floor_sidecars(dir).map_err(NodeError::StateInconsistent)?;
                        write_state_initialized_marker(dir)
                            .map_err(NodeError::StateInconsistent)?;
                    }
                    StateDirInit::Initialized => {
                        validate_state_initialized_marker(dir)
                            .map_err(NodeError::StateInconsistent)?;
                        validate_floor_sidecar_headers(dir)
                            .map_err(NodeError::StateInconsistent)?;
                    }
                }
                Some(Arc::new(lock))
            }
            None => None,
        };
        // The node identity IS the record-signing secret (self-serve v1). Capture it
        // BEFORE `Node::start` consumes `config`, so the announcer can sign its own
        // withdrawal tombstones (TASK-152, AC#1) with the same key `node_id` derives from.
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&config.identity_seed);
        // The static peer address book (TASK-168 AC#2) is a pure LOCATOR concern - a local
        // lookup consulted under ExplicitPeersOnly - so it NEVER enters the swarm. Take it
        // out of `config` BEFORE `Node::start` consumes it, and flatten each Multiaddr to
        // the opaque location string the seam's `DialInfo` carries (the same shape the kad
        // path yields via `Multiaddr::to_string`; the fetch transport reparses it).
        let peer_address_book: std::collections::BTreeMap<NodeId, Vec<String>> =
            std::mem::take(&mut config.peer_address_book)
                .into_iter()
                .map(|(node, addrs)| (node, addrs.iter().map(|a| a.to_string()).collect()))
                .collect();
        // TASK-218: the relays this node knows from bootstrap config are a pure LOCATOR
        // concern (used to CONSTRUCT a NAT'd provider's /p2p-circuit dial-address), so take
        // them out of `config` BEFORE `Node::start` consumes it and hand them to the locator.
        // They never enter the swarm here (the composition root separately dials the
        // bootstrap peers to JOIN the DHT; this is only the address-construction input).
        let known_relays = std::mem::take(&mut config.known_relays);
        // The publication-eligibility authority (TASK-231, AC#2) is the announcer's per-fabric
        // gate; capture it (an Arc clone) BEFORE `Node::start` consumes `config`, like the
        // signing key above. It never enters the swarm.
        let publication_eligibility = Arc::clone(&config.publication_eligibility);
        // TASK-257 F-3: whether this node runs LAN mDNS. Capture BEFORE `Node::start` consumes the
        // config, so the disclosure can be recorded in the ledger created just below.
        let mdns_enabled = config.mdns_enabled;
        let node = Node::start(config)?;
        let ledger = Arc::new(ExposureLedger::new());
        // TASK-257 F-3 (AC#6): the ExposureLedger is the SINGLE source of truth for what this
        // fabric discloses, read by preflight/status. LAN mDNS, when active, broadcasts THIS host's
        // NodeId and its dialable listen ADDRESS to every device on the link-local segment (and
        // answers any querier), so record BOTH disclosures to the `LanPeer` recipient AS the mDNS
        // node comes up. Without this the mDNS disclosure would be only a status LABEL and the
        // ledger - the audited disclosure history - would omit it (the F-3 gap). Recorded once here
        // rather than per-advertisement: the disclosure is intrinsic to running mDNS at all, and the
        // ledger records WHAT is disclosed to WHOM, not a packet count.
        if mdns_enabled {
            ledger.record_all([
                Exposure::new(Recipient::LanPeer, Disclosed::OurNodeId),
                Exposure::new(Recipient::LanPeer, Disclosed::OurAddress),
            ]);
        }

        // The durable-floor files (TASK-176 #1) live under `state_dir` when configured:
        // the directory's anti-rollback floor and the announcer's per-key sequence, each
        // in its own greppable text file. Without a `state_dir` both stay in-memory
        // (session-scoped), exactly as before.
        let directory: Arc<dyn ProviderDirectory> = Arc::new(match &state_dir {
            Some(dir) => Libp2pProviderDirectory::durable(
                node.handle.clone(),
                ledger.clone(),
                dir.join(PROVIDER_FLOOR_FILENAME),
            )
            .with_state_lock(state_lock.clone()),
            None => Libp2pProviderDirectory::new(node.handle.clone(), ledger.clone()),
        });
        // Build the announcer CONCRETELY (so the composition root can reach its durable
        // sequence allocator) and share the same instance behind the seam trait object.
        let announcer_seq = Arc::new(match &state_dir {
            Some(dir) => Libp2pAvailabilityAnnouncer::durable(
                node.handle.clone(),
                ledger.clone(),
                node.node_id,
                node.peer_id,
                signing_key,
                publication_eligibility,
                (
                    dir.join(ANNOUNCE_SEQ_FILENAME),
                    state_lock
                        .clone()
                        .expect("durable state directory is locked"),
                ),
            )
            .map_err(|e| NodeError::StateInconsistent(format!("loading announce sequence: {e}")))?,
            None => Libp2pAvailabilityAnnouncer::new(
                node.handle.clone(),
                ledger.clone(),
                node.node_id,
                node.peer_id,
                signing_key,
                publication_eligibility,
            ),
        });
        let announcer: Arc<dyn AvailabilityAnnouncer> = announcer_seq.clone();
        // The node-locator resolves a provider's dial address THROUGH kad peer-routing.
        // ONE concrete instance is shared (TASK-169): the fetch transport drives its dial
        // off this SAME locator (so the resolve-then-dial lives inside the fabric, and its
        // OurNodeId->DhtNode disclosure lands on the fabric's single `ledger`), and the
        // `node_locator()` axis (TASK-159, gate-able + unit-tested) exposes it too.
        let node_locator = Arc::new(Libp2pNodeLocator::new(
            node.handle.clone(),
            ledger.clone(),
            peer_address_book,
            known_relays,
        ));

        // The fetch transport is always available (a consumer needs it). Its native
        // registration is the distinct Libp2p tag. A separate rollout-only fallback
        // reads historical records that used the Iroh tag for this libp2p path; the
        // registry keeps compatibility fallbacks outside the native namespace, so a
        // future actual Iroh backend deterministically wins that key without collision.
        // Both paths resolve the provider through the same locator before dialing.
        let mut transfers = TransferRegistry::new();
        let libp2p_transport = Arc::new(Libp2pTransport::new(
            node.handle.clone(),
            node_locator.clone(),
        ));
        transfers.register(libp2p_transport.clone());
        transfers.register_compatibility_fallback(
            TransportTag::Iroh,
            Arc::new(LegacyIrohTagLibp2pAdapter::new(libp2p_transport)),
        );

        let locator: Arc<dyn NodeLocator> = node_locator;

        // The serve axis exists only when a supplier was provided (a serving node). A
        // serving fabric OWNS a TaskSupervisor (TASK-193): OFF-loop supervised Process
        // production (a store-dump `nix-store --dump` regenerated on demand) runs under it,
        // and dropping the fabric drops the supervisor -> SIGKILL-reaps any in-flight
        // production group (RAII cancellation-safety). A pure consumer fabric owns none.
        // (TASK-191 may instead thread the daemon's own supervisor handle for a unified
        // capacity ceiling; the ServeGate/Libp2pServer seam already takes a handle.)
        let serve_supervisor = supplier.as_ref().map(|_| TaskSupervisor::new());
        // Build the server CONCRETELY (like the announcer) so the composition root can wire the
        // TASK-297 amplification cap onto it, then also expose it behind the seam trait object.
        // Both `Arc`s point at the ONE `Libp2pServer`.
        let provider_server: Option<Arc<Libp2pServer>> = supplier.map(|supplier| {
            let supervisor = serve_supervisor
                .as_ref()
                .expect("a supplier implies a serve supervisor")
                .handle();
            let mut server = Libp2pServer::new(node.handle.clone(), supplier, supervisor);
            server.proof_dir = state_dir.clone().zip(state_lock.clone());
            Arc::new(server)
        });
        let server: Option<Arc<dyn NarServer>> =
            provider_server.clone().map(|s| s as Arc<dyn NarServer>);

        Ok(Libp2pFabric {
            node_id: node.node_id,
            peer_id: node.peer_id,
            handle: node.handle.clone(),
            ledger,
            directory,
            announcer,
            announcer_seq,
            locator,
            transfers,
            server,
            provider_server,
            _serve_supervisor: serve_supervisor,
            _node: node,
            _state_lock: state_lock,
        })
    }

    /// The next durably-allocated POSITIVE announce sequence for `key` (TASK-185, AC#2).
    /// The composition root calls this to mint a provider record whose sequence is strictly
    /// greater than every record this node previously published for `key` - reseeded from
    /// disk when the fabric was built via [`start_durable`](Self::start_durable) /
    /// [`start_with_supplier_durable`](Self::start_with_supplier_durable), so a restarted
    /// provider does NOT re-mint `sequence: 1` and self-rollback. For a non-durable fabric
    /// this is session-fresh (always 1 at first announce), which is the honest consequence of
    /// running without a `state_dir`.
    ///
    /// CONTRACT (non-reserving read, TOCTOU): this only READS the floor - the reservation
    /// happens when [`AvailabilityAnnouncer::announce`](peer_fabric::AvailabilityAnnouncer::announce)
    /// persists it. So for a given key the caller must ALLOCATE -> sign -> announce before the
    /// next allocation on that same key; two allocations for one key before either announces
    /// both return `last + 1`. The shipped provider loop honours this (one awaited announce per
    /// seed, and each seed is a distinct key).
    pub fn next_announce_sequence(&self, key: &ContentKey) -> u64 {
        self.announcer_seq.next_sequence(key)
    }

    /// Wire the per-authenticated-PeerId regenerate AMPLIFICATION cap (TASK-297) onto this
    /// SERVING fabric's server, so every subsequent serve session charges a hostile peer's
    /// repeated cold regenerates against it. The composition root calls this ONCE at startup,
    /// BEFORE activating the serve gate (`server().serve(budget)`), because the budget is a
    /// `daemon_core::PeerDeriveLedger` the substrate-neutral [`NarServer`] seam cannot name -
    /// so it is injected through this concrete handle behind an
    /// [`Arc<dyn ServeDeriveAdmission>`](crate::ServeDeriveAdmission). A no-op on a pure
    /// consumer fabric (no serve axis); returns whether a server was present to wire.
    pub fn set_serve_derive_admission(
        &self,
        admission: Arc<dyn crate::ServeDeriveAdmission>,
    ) -> bool {
        match &self.provider_server {
            Some(server) => {
                server.set_derive_admission(admission);
                true
            }
            None => false,
        }
    }

    /// Wire the node-wide serve-side EGRESS (upload-rate) shaper (TASK-299) onto this SERVING
    /// fabric's server, so every subsequent serve session bounds this node's compressed-wire egress
    /// per window. Same lifecycle as [`set_serve_derive_admission`](Self::set_serve_derive_admission):
    /// called ONCE at startup BEFORE activating the serve gate, because the budget is a
    /// `daemon_core::UploadRateLedger` the substrate-neutral [`NarServer`] seam cannot name — so it
    /// is injected through this concrete handle behind an
    /// [`Arc<dyn ServeUploadShaper>`](crate::ServeUploadShaper). A no-op on a pure consumer fabric
    /// (no serve axis); returns whether a server was present to wire.
    pub fn set_serve_upload_shaper(&self, shaper: Arc<dyn crate::ServeUploadShaper>) -> bool {
        match &self.provider_server {
            Some(server) => {
                server.set_upload_shaper(shaper);
                true
            }
            None => false,
        }
    }

    /// Wire the per-profile CONCURRENT-SERVE COUNT ceiling (`concurrent_serves_count`, TASK-120
    /// AC#3) onto this SERVING fabric's server, so every subsequent serve session admits at most
    /// `max_concurrent_serves` serves in flight at once. Same lifecycle as
    /// [`set_serve_upload_shaper`](Self::set_serve_upload_shaper): called ONCE at startup BEFORE
    /// activating the serve gate, with the active profile's frozen count (known only above the
    /// substrate-neutral seam). A no-op on a pure consumer fabric (no serve axis); returns whether a
    /// server was present to wire.
    pub fn set_serve_concurrency(&self, max_concurrent_serves: u64) -> bool {
        match &self.provider_server {
            Some(server) => {
                server.set_serve_concurrency(max_concurrent_serves);
                true
            }
            None => false,
        }
    }

    /// Snapshot the relay reservations that are LIVE in the swarm's accepted listener set and
    /// convert them to the bounded canonical identities carried by a signed libp2p offer.
    ///
    /// This is the only production source for relay hints. Configured/attempted bootstrap or
    /// circuit addresses do not enter: a relay contributes only after libp2p reports the accepted
    /// `/p2p-circuit` listener. Initial batch doors capture this once immediately before their
    /// signing loop; announce-after-fetch captures it per event. No provider-keyed hint cache can
    /// drift from the swarm.
    pub async fn live_relay_hints(&self) -> Result<RelayHints, RelayHintDerivationError> {
        let listeners = self
            .handle
            .try_listen_addrs()
            .await
            .map_err(|reason| RelayHintDerivationError::ListenerReadFailed { reason })?;
        relay_hints_from_circuit_addresses(self.node_id, &listeners)
    }

    /// Wait until every requested circuit relay is present in the swarm's CURRENT accepted
    /// listener set. Listener installation itself awaits `NewListenAddr`; this revalidation at the
    /// signing boundary catches a reservation that disappeared between startup and first announce.
    ///
    /// `requested` is already a bounded canonical typed value (normally parsed from configured
    /// circuit addresses). The wait is integer-duration bounded and reports how many requested
    /// relays were actually live; it never promotes the request itself into record truth.
    pub async fn wait_for_live_relay_hints(
        &self,
        requested: RelayHints,
        timeout: Duration,
    ) -> Result<RelayHints, RelayHintDerivationError> {
        wait_for_live_relay_hints_with(requested, timeout, || self.live_relay_hints()).await
    }

    /// The libp2p `PeerId` of this node (for a peer to dial / for tests to assert
    /// which provider answered).
    pub fn peer_id(&self) -> PeerId {
        self.peer_id
    }

    /// The swarm handle, so connectivity (listen / dial / bootstrap) can be driven.
    /// TASK-151 will fold the standard connectivity setup behind a config; for now the
    /// composition root / tests drive it explicitly.
    ///
    /// The handle deliberately does NOT expose raw publishing: `put_record` /
    /// `start_providing` are `pub(crate)` (TASK-100 codex BLOCKER, AC#6), so an external
    /// caller holding this handle CANNOT publish an unverified value to the kad DHT -
    /// the verified [`crate::Libp2pAvailabilityAnnouncer`] is the only publisher. This is
    /// enforced at compile time; the doc-test below is a COMPILE-GUARD proving the raw
    /// publish is not publicly reachable (it fails with E0624, "method is private"):
    ///
    /// ```compile_fail,E0624
    /// # async fn raw_publish_is_sealed(fabric: fabric_libp2p::Libp2pFabric) {
    /// // `put_record` is pub(crate): an external caller cannot reach it through handle().
    /// fabric.handle().put_record(todo!(), todo!(), todo!()).await.ok();
    /// # }
    /// ```
    pub fn handle(&self) -> &SwarmHandle {
        &self.handle
    }
}

impl PeerFabric for Libp2pFabric {
    fn node_id(&self) -> NodeId {
        self.node_id
    }

    fn provider_directory(&self) -> Option<&Arc<dyn ProviderDirectory>> {
        Some(&self.directory)
    }

    fn announcer(&self) -> Option<&Arc<dyn AvailabilityAnnouncer>> {
        Some(&self.announcer)
    }

    fn node_locator(&self) -> Option<&Arc<dyn NodeLocator>> {
        // TASK-159 AC#1: the kad peer-routing NodeLocator - resolves a provider's dial
        // address THROUGH the DHT (get_closest_peers), so the address is no longer
        // injected. NAT traversal (AutoNAT/DCUtR/relay) for residential peers is TASK-168.
        Some(&self.locator)
    }

    fn transfer(&self, tag: TransportTag) -> Option<&dyn NarTransfer> {
        // Native libp2p dispatch plus the rollout-only legacy-record fallback described
        // at construction. TransferRegistry always prefers a native backend.
        self.transfers.get(tag)
    }

    fn server(&self) -> Option<&Arc<dyn NarServer>> {
        // `Some` iff this fabric was built with a supplier (start_with_supplier).
        self.server.as_ref()
    }

    fn hold_query(&self) -> Option<&Arc<dyn PeerHoldQuery>> {
        None // TASK-151
    }

    fn local_peers(&self) -> Option<&Arc<dyn LocalPeerDiscovery>> {
        None
    }

    fn exposure_ledger(&self) -> &ExposureLedger {
        self.ledger.as_ref()
    }

    /// A provider that stopped answering LAN pings (TASK-337), or is overdue on one
    /// (TASK-335), is not usable.
    fn peer_usable(&self, provider: &NodeId) -> bool {
        crate::keys::peer_id_of_provider(provider)
            .is_none_or(|peer| !self.handle().peer_unusable(&peer))
    }

    fn peer_rtt(&self, provider: &NodeId) -> Option<Duration> {
        self.handle()
            .lan_srtt(&crate::keys::peer_id_of_provider(provider)?)
    }

    fn known_holders(&self, nar_hash_sha256: &[u8; 32]) -> Option<Vec<NodeId>> {
        let handle = self.handle();
        handle.lan_holdings_protocol().ok()?;
        let mut holders = Vec::new();
        let mut any_unknown = false;
        for (peer, _) in handle.lan_connected_peers() {
            // Every peer whose PUSHED SET lists the NAR is reported, including one that
            // has since gone down or suspect: callers filter by usability themselves,
            // and dropping it here would turn "a listed holder is frozen" into "no
            // information" - hiding from the hedge exactly the case it exists for.
            // A peer that never pushed (a content-free router, a node still starting)
            // returns `None`, which makes ABSENCE unknown (never turns a positive
            // holder into `None`): if at least one peer positively lists the NAR we
            // report those holders; only when NO peer lists it and at least one peer
            // never pushed do we return `None` (unknown).
            match handle.lan_holdings().may_hold_nar(&peer, nar_hash_sha256) {
                Some(true) => {
                    if let Some(node) = crate::keys::node_id_of_peer_id(&peer) {
                        holders.push(node);
                    }
                }
                Some(false) => {}
                None => any_unknown = true,
            }
        }
        if holders.is_empty() && any_unknown {
            None
        } else {
            Some(holders)
        }
    }
}

#[cfg(test)]
mod relay_hint_wait_tests {
    use std::cell::Cell;
    use std::future::pending;

    use super::*;
    use crate::keys::{keypair_from_seed, node_id_of};

    #[tokio::test]
    async fn empty_request_still_bounds_a_stalled_listener_snapshot() {
        let bound = Duration::from_millis(25);
        let started = tokio::time::Instant::now();
        let error = wait_for_live_relay_hints_with(RelayHints::empty(), bound, || {
            pending::<Result<RelayHints, RelayHintDerivationError>>()
        })
        .await
        .expect_err("an empty requested set must not make a stalled snapshot unbounded");

        assert!(
            started.elapsed() < Duration::from_secs(1),
            "stalled empty-request snapshot exceeded its injected bound: {:?}",
            started.elapsed()
        );
        assert_eq!(
            error,
            RelayHintDerivationError::ListenerReadTimedOut { timeout: bound }
        );
    }

    #[tokio::test]
    async fn timeout_reports_the_latest_observed_requested_relay_count() {
        let relay_a = node_id_of(&keypair_from_seed(&[31u8; 32]));
        let relay_b = node_id_of(&keypair_from_seed(&[32u8; 32]));
        let mut requested_nodes = [relay_a, relay_b];
        requested_nodes.sort();
        let requested = RelayHints::try_from(requested_nodes).expect("strict relay identities");
        let live = RelayHints::try_from([relay_a]).expect("one strict live relay identity");
        let calls = Cell::new(0usize);
        let bound = Duration::from_millis(80);

        let error = wait_for_live_relay_hints_with(requested, bound, || {
            let call = calls.get();
            calls.set(call + 1);
            async move {
                if call == 0 {
                    Ok(live)
                } else {
                    pending::<Result<RelayHints, RelayHintDerivationError>>().await
                }
            }
        })
        .await
        .expect_err("one of two requested reservations never became live");

        assert_eq!(
            error,
            RelayHintDerivationError::RequestedReservationsNotLive {
                requested: 2,
                live: 1,
                timeout: bound,
            }
        );
    }
}
