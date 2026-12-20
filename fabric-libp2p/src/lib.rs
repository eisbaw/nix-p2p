//! `fabric-libp2p` - the libp2p BACKEND behind the `peer-fabric` seam, and the
//! project's MANDATORY decentralized content-discovery layer (owner: libp2p-PRIMARY,
//! 2026-08-12; `PRD.md` "Pluggable P2P substrate", `docs/peer-fabric-seam.md`).
//!
//! It implements [`peer_fabric::ProviderDirectory`] and
//! [`peer_fabric::AvailabilityAnnouncer`] over `rust-libp2p`'s `kad::Behaviour` - the
//! robust existing Kademlia. We do NOT hand-roll Kademlia and do NOT run
//! Kademlia-over-iroh. The FROZEN `peer_fabric` `ContentKey` / `ProviderRecord` /
//! `record_codec` are used verbatim as the record wire form (no frozen byte is
//! touched here).
//!
//! The only cross edge is `daemon -> fabric-libp2p`; this crate never depends on the
//! daemon, and `testproxy` depends on none of it (`scripts/check-independence.py`).
//!
//! # ADR (TASK-103): how the frozen record maps onto libp2p-kad - HYBRID
//!
//! libp2p-kad offers two primitives, and NEITHER alone fits our frozen record:
//!
//!   * **provider records** (`start_providing` / `get_providers`): a key -> {`PeerId`}
//!     set, multi-provider, with built-in TTL and republish. But a provider record
//!     carries NO value - just the `PeerId` - so it cannot carry `offers` / `sequence`
//!     / `expiry` / the signature, and a signed [`peer_fabric::ProviderRecord`] must be
//!     learnable WITHOUT the provider being online (AC#6). Insufficient alone.
//!   * **opaque value store** (`put_record` / `get_record`): a key -> ONE opaque
//!     `Vec<u8>`. It carries our signed bytes, but it is single-valued: the default
//!     `MemoryStore` holds one record per key per node, and every provider's
//!     `put_record` for a `ContentKey` converges on the SAME k-closest nodes, so
//!     provider B's put overwrites provider A's. Keying by `ContentKey` alone would
//!     structurally break multi-provider (AC#5/#6 concurrent providers).
//!
//! **Decision - HYBRID:** use the provider-record set as the multi-provider INDEX and
//! the value store for the per-provider signed record, under a per-provider COMPOSITE
//! key so the two never collide:
//!
//!   * [`AvailabilityAnnouncer::announce`](peer_fabric::AvailabilityAnnouncer::announce):
//!     `start_providing(RecordKey = ContentKey bytes)` (the exact-key, no-enumeration
//!     multi-provider index) **and** `put_record(RecordKey = derive_key(VALUE_KEY_CONTEXT,
//!     ContentKey || PeerId) -> encode_provider_record(record))`. One provider per
//!     composite key => no collision; stored on the k-closest => learnable offline.
//!   * [`ProviderDirectory::find_providers`](peer_fabric::ProviderDirectory::find_providers):
//!     `get_providers(ContentKey)` -> `{PeerId}`; for each, `get_record(composite)` ->
//!     [`peer_fabric::decode_provider_assertion`]`(value, expected_key = ContentKey, now)`
//!     with the FROZEN codec (self-verifying ed25519, SSOT key check, expiry). Collect
//!     `Vec<ProviderRecord>`.
//!
//! The signed record lives in the value store (learnable offline); `get_providers` is
//! added ONLY as the multi-provider index the value store cannot provide without
//! enumeration. The composite key uses `PeerId::to_bytes()` - exactly what
//! `get_providers` returns - so the resolver needs no ed25519<-PeerId extraction (it
//! DOES do the cheap FORWARD check: it derives the fetched record's `provider` ed25519
//! back to a `PeerId` and rejects a record that does not match the index entry, closing
//! provider-spoofing of the index). A node's libp2p identity is built from the SAME
//! ed25519 secret that signs its records, so `NodeId` (verifying key) == `provider` and
//! its `PeerId` corresponds. The `request-response` alternative for carrying the record
//! (online only) is TASK-151's shared path; the value store is primary here.
//!
//! ## Honest caveats (do not let this ADR overclaim)
//!
//!   * SEAM-DOC TENSION: `peer_fabric`'s frozen trait doc says "Kademlia VALUE store
//!     ... NOT `get_providers`, on every backend." This backend DOES use
//!     `get_providers` - for the index only, never to carry the record. We read that
//!     frozen sentence as *illustrative of where the SIGNED RECORD lives* (the value
//!     store, learnable offline), which we honor, not as forbidding a provider index;
//!     a pure value-store backend cannot be multi-provider (see above). Flagged for the
//!     owner as a real reconciliation, not papered over (TASK-147 doc-sync territory).
//!   * NON-ATOMIC, TWO KEYSPACES: the index (`ContentKey`) and the value
//!     (`derive_key(ctx, ContentKey||PeerId)`) are separate keys on separate k-closest
//!     sets, written by two operations with independent TTLs. They can transiently
//!     desync (index present, value not-yet/expired - or the reverse). The resolver
//!     classifies these honestly (below); full lifecycle reconciliation is TASK-152.
//!   * "OFFLINE-LEARNABLE" is bounded: a record is learnable for up to its TTL after
//!     the provider was last online; republish of both the value and the provider entry
//!     needs the publisher online. Not unconditional.
//!
//! `Lookup` arms (as the code classifies them):
//!   * `Found` = at least one provider-index entry resolved to a valid, in-date,
//!     provider-matched signed record.
//!   * `Miss` = a healthy completed lookup with NO positive record and NO consultation
//!     failure: either `get_providers` was empty, or the indexed providers' records
//!     were all withdrawn / expired / absent (`Ok(None)`). Authoritative absence.
//!   * `Unavailable(reason)` = the lookup could not be trusted: `InsufficientRouting`
//!     (empty k-buckets - see the honest limit that this is a TOTAL-routing bar, not a
//!     near-the-key bar; TASK-174. TASK-153 added the >=3-bootstrap join set + proved an
//!     admitted network survives losing any one bootstrap, and documents in `directory.rs`
//!     why BootstrapOutage vs Partition is not cleanly detectable at the read path),
//!     `DeadlineExceeded` (budget), or `Backend` when the
//!     index named providers but their value records could not be CONSULTED (a
//!     `get_record` failure), which must never collapse to `Miss`.
//!
//! # What is here vs deferred
//!
//! Here: the crate and swarm worker, the kad-backed [`Libp2pProviderDirectory`] and
//! [`Libp2pAvailabilityAnnouncer`], node locator, `NarTransfer` / `NarServer`, and a
//! `Libp2pFabric` exposing them. TASK-156 gives that transfer its native Libp2p
//! ProviderRecord tag; the tag-Iroh adapter is rollout compatibility only. TASK-219
//! completes the general multi-relay path: providers sign their current accepted
//! reservations as bounded relay identities, and consumers resolve those relays through
//! raw kad immediately before a transient circuit dial. No provider-keyed relay cache is
//! kept beside the exact signed record.

mod admission;
mod announcer;
pub mod calibration;
mod directory;
mod fabric;
mod floor_store;
#[cfg(test)]
mod fuzz;
pub mod holdings;
mod keys;
mod lan;
pub mod liveness;
mod locator;
pub use locator::ipv4_is_public;
pub mod metadata;
mod nar;
mod nar_v4;
mod persist;
mod proof_cache;
mod server;
mod swarm;
mod transport;

pub use announcer::{Libp2pAvailabilityAnnouncer, MAX_RECORD_TTL_SECS};
pub use directory::Libp2pProviderDirectory;
pub use fabric::{
    ANNOUNCE_SEQ_FILENAME, Libp2pFabric, PROVIDER_FLOOR_FILENAME, STATE_INITIALIZED_FILENAME,
};
pub use keys::{
    RelayHintDerivationError, VALUE_KEY_CONTEXT, node_id_of_peer_id,
    relay_hints_from_circuit_addresses,
};
pub use lan::{
    LAN_SHARE_NETWORK_SCOPE, ip_is_lan_literal, ip_is_provably_private, multiaddr_lan_provenance,
};
pub use locator::Libp2pNodeLocator;
pub use nar::{
    CatalogNarSupplier, CatalogProbe, Libp2pNarSupplier, MemoryNarSupplier, NarSupplyPlan,
    ProbedSource, ProbedSupply, RAW_NAR_HELPER_ARG, SERVE_DUMP_PASSES, ServeCounters,
    ServeDeriveAdmission, ServeGate, ServeObservation, ServeUploadShaper, UnionNarSupplier,
    raw_nar_helper_authorized,
};
pub use nar_v4::NarV4WireAccounting;
pub use persist::{
    StateDirInit, StateDirLock, check_state_dir_trichotomy, init_empty_floor_sidecars,
    validate_floor_sidecar_headers, validate_state_initialized_marker,
    write_state_initialized_marker,
};
pub use server::Libp2pServer;
pub use swarm::{
    ConnPath, DEFAULT_KAD_QUERY_TIMEOUT, DEFAULT_LISTEN_READY_TIMEOUT, FetchOutcome,
    MAX_LAN_SERVABLE_PATHS, Node, NodeConfig, NodeError, ProviderFanOut, QueryFail, QueryReach,
    StreamedFetch, SwarmHandle,
};
pub use transport::Libp2pTransport;

// Re-export libp2p's address/peer types the composition root and tests need to drive
// connectivity, so a consumer does not depend on libp2p directly for the seam-level
// wiring.
pub use libp2p::multiaddr::Protocol;
pub use libp2p::{Multiaddr, PeerId};

/// Current Unix time in seconds, for the record expiry gate and TTL reconciliation. A
/// clock BEFORE the epoch is a real system fault; it is logged and treated as `0`
/// (which, on the read path, makes every record appear fresh - a conscious fail-soft
/// so a transient clock glitch never drops a valid provider; the frozen decode's own
/// `Stale` check and the store TTL remain the authoritative freshness gates).
pub(crate) fn unix_now() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(dur) => dur.as_secs(),
        Err(err) => {
            tracing::error!(%err, "system clock is before the Unix epoch; using 0");
            0
        }
    }
}

#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzz_support {
    use std::io;

    pub use crate::persist::sweep_and_cap_seqs;
    pub use crate::swarm::lifecycle_fuzz::peer_lifecycle;
    use peer_fabric::{SignedNarSize, TransferError, WireCodec};

    pub fn parse_nar_v4_header(
        bytes: &[u8],
        expected_size: Option<SignedNarSize>,
        accept: u8,
    ) -> Result<(WireCodec, u64, usize), TransferError> {
        crate::nar::parse_nar_header_bytes(bytes, expected_size, accept)
    }

    pub fn decode_nar_v4_bao(
        bytes: &[u8],
        root: [u8; 32],
        raw_size: u64,
        codec: WireCodec,
    ) -> io::Result<u64> {
        let mut cursor = io::Cursor::new(bytes);
        let hash = bao_tree::blake3::Hash::from_bytes(root);
        crate::nar_v4::decode_verified(&mut cursor, hash, raw_size, codec, |_| Ok(()))
    }
}
