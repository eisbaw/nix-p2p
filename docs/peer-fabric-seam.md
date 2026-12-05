# `PeerFabric` — intention-level P2P seam

Status: **IMPLEMENTED.** The seam (`peer-fabric`), the libp2p backend
(`fabric-libp2p`), the stack-neutral frontend (`daemon-core`), and the thin binary
(`daemon-libp2p`) exist and are gated. The iroh backend (`fabric-iroh`) and the
iroh+libp2p composite `daemon` binary were removed as unused; they are recoverable
from commit 6868d31. iroh text below is design history. The realised decisions: **dynamic
dispatch (trait objects)** and **per-backend binaries**; this supersedes the
hand-rolled-Kademlia framing of TASK-126.

> **Direction: libp2p only.** iroh is a connectivity substrate with **no
> content-provider routing** ("who has hash X?" — it answers only "where is this
> node?"), so **`libp2p-kad` is the mandatory discovery layer**. iroh was planned as
> an optional `NarTransfer` and was removed unmeasured; libp2p now carries discovery
> and transfer. `PRD.md` ("Pluggable P2P substrate" + the P2P-substrate decision row)
> is the durable authority; this note records how the seam realises it.

## Why this exists

(History: the state before the seam.) The daemon was iroh-native below the `NarSource`/`Transport` seam: the serving
core (`server`/`source`/`upstream`/`catalog`/`rewrite`/`narinfo_cache`) held
**zero** iroh types, but the node runtime, node/content discovery and
publication (`iroh_runtime`, `iroh_node_*`, `iroh_publication*`, `pinned_http`,
~195 refs) were welded to iroh with no stack-neutral interface. The decision then
— adopt a proven prior DHT (`iroh-dht-experiment` vs `libp2p-kad`) instead of
hand-rolling one — was entangled with the networking stack precisely because that
layer had no seam.

This proposes the missing seam **at the intentional level**: it names *what the
daemon wants from any peer substrate*, not how a stack does it. Defined first, so
the backend becomes a **compile-time selection**.

## Two orthogonal selections (keep them separate)

| Selection | When | Mechanism |
|---|---|---|
| **Backend** — libp2p today, future others | **compile time** | which `fabric-*` crate the thin binary links; an unselected backend is **not linked** |
| **Participation profile** — `upstream_only` / `consume_only` / `lan_share` / `public_share` | **run time** (operator config) | which capabilities the constructed fabric exposes (`Some`/`None`) |

## Crate topology — one backend linked

```
peer-fabric      seam only: the 7 capability traits, PeerFabric, value types
                 (ContentKey, ProviderRecord, NodeId, Blake3Digest), Lookup,
                 Exposure, budgets, FakeFabric.  NO p2p stack.
      ^   ^
daemon-core      the FRONTEND: serving core, correlation, policy, budgets,
      |   |      orchestration.  Depends on peer-fabric only.  NO p2p stack.
      |   |
      |   +-- fabric-libp2p   Libp2pFabric = peer-fabric + libp2p
      |
   daemon-libp2p the thin binary = daemon-core + fabric-libp2p (+ mainline-rendezvous
                 as an opt-in bootstrap).  The shipped daemon (flake
                 `packages.daemon` is an alias of it).
```

- The binary links exactly one `fabric-*` crate, so its closure contains exactly
  one p2p stack; `daemon-libp2p/tests/no_iroh_closure_guard.rs` fails if an iroh
  crate ever enters it. No feature, no `cfg`, no `compile_error!` — composition is
  by which `fabric-*` crate the binary's `fn main()` assembles.
- `daemon-core` and `peer-fabric` carry **zero** p2p-lib deps, so the frontend
  compiles and unit-tests without any stack — which also *proves*
  stack-neutrality by construction: a `FakeFabric` is the only backend the core
  tests ever link.
- A second backend would be a second `fabric-*` crate plus a second thin binary
  (`fn main()` constructing its fabric and calling `daemon_core::run`), so tests
  and tournament runs bind to a named binary, never to a feature combination.

Independence guard unaffected: these crates are shared **among the daemon's own
components**, never with `testproxy` (which stays an independent wire witness and
depends on none of them); `scripts/check-independence.py` separates
`daemon-libp2p` from `testproxy`.

## Dispatch — dynamic trait objects (decided)

Your directive was "static, and compile-time-selectable which backend." The
architect pushed back on *static dispatch* specifically: every axis here is
I/O-bound by 3–9 orders of magnitude over a vtable call (network RTTs, MiB over
QUIC, LAN), so associated-type monomorphisation buys nothing measurable while
costing object-safety and per-axis test doubles, and it regresses the seams that
are already `dyn` today (`Arc<dyn NarSource>`, `Box<dyn Transport>`).

**What "one backend per binary" needs is dep-exclusion — not static dispatch**
(see Crate topology): each binary links one backend crate, so the other's deps
never appear. The fabric is a *concrete struct* whose capabilities are
`Option<Arc<dyn …>>` — dynamic dispatch, chosen deliberately: every axis is
I/O-bound so the vtable hop is unmeasurable, while trait objects keep the
frontend non-generic (no viral `<F>`), make per-axis test doubles trivial, and
let a dual-stack fabric mix a libp2p directory with an iroh transfer.
`#[async_trait]` already boxes every call, so "static is faster" is moot anyway.

```rust
pub struct Fabric {  // illustrative shape, a plain struct; the real one: fabric-libp2p/src/fabric.rs
    directory:  Option<Arc<dyn ProviderDirectory>>,
    announcer:  Option<Arc<dyn AvailabilityAnnouncer>>,
    locator:    Option<Arc<dyn NodeLocator>>,
    transfers:  TransferRegistry,           // the runtime, tag-keyed registry
    server:     Option<Arc<dyn NarServer>>,
    hold_query: Option<Arc<dyn PeerHoldQuery>>,
    local:      Option<Arc<dyn LocalPeerDiscovery>>,
    ledger:     ExposureLedger,
}

// each backend crate constructs its own fabric; the binary IS the choice:
// daemon-libp2p bin (primary):  fn main() { daemon_core::run(fabric_libp2p::Libp2pFabric::new(cfg)) }
```

`None` then means exactly one thing — "this profile turned this axis off." The
composition root asserts the selected profile's required axes are present and
**fails fast**. This dissolves the `Unsupported`-ZST dilemma entirely (no
backend categorically lacks an axis, so a compile-time "can't do X" guard
protects against a miswiring that cannot occur).

> **Decided (owner 2026-08-11):** dynamic trait objects (`Option<Arc<dyn …>>`),
> two per-backend binaries. Associated-type static dispatch was considered and
> rejected: separate binaries already remove its only real upside
> (monomorphisation bloat), leaving only its costs — viral generics, all-axes
> test doubles, no dual-stack mixing.

## Design principles

1. **Intentional vocabulary** aligned to the PRD's six participation axes — not
   `kademlia_lookup`.
2. **MISS ≠ UNAVAILABLE.** Every exact-key consultation returns a 3-way
   `Lookup<T>`; healthy-absent and could-not-consult are peers, not error-vs-ok.
3. **Exposure is a single-sink ledger, and it is cooperative.** Disclosures are
   written to one `ExposureLedger` as they happen; each capability also answers
   `declared_exposure()` a-priori for TASK-120 preflight. Honest caveat: the
   ledger is *self-reported* — the adversarial audit is the packet/source
   mutation guard (TASK-132/103), not the ledger.
4. **Policy above the seam.** Eligibility (TASK-102), profile selection, and
   budget *numbers* (TASK-120) are the daemon's; the fabric only enforces the
   mechanism bounds it is handed.
5. **Untrusted hint infrastructure.** `NarTransfer::fetch` returns gate-1
   (BLAKE3) verified bytes; Nix does gate-2. A hostile substrate costs a
   fallback, never a bad store path — which is *why* we need no IPFS-grade attack
   hardening in the directory.

## Shared vocabulary

```rust
use crate::{Blake3Digest, NodeId, KnownTransport, TransportTag,
            BatchHoldQuery, BatchHoldResponse, SafetyEnvelope, ServeBudget};

/// Domain-separated discovery key derived from the signed NarHash. NEW.
pub struct ContentKey([u8; 32]);

/// WHO can serve WHAT, HOW, until WHEN — signed. No dialable address, no
/// StorePath. Stored in the DHT as an OPAQUE value (see freeze note). NEW.
pub struct ProviderRecord {
    pub key: ContentKey,
    pub provider: NodeId,
    pub offers: Vec<KnownTransport>,
    pub sequence: u64,
    pub issued_at: u64,
    pub expiry: u64,          // reconciled against the store's record TTL
    pub signature: [u8; 64],
}

/// What a NodeLocator yields — stays INSIDE the fabric, never reaches the core.
pub struct DialInfo { /* direct/relay locations, opaque above the seam */ }
```

## Outcome / exposure types

```rust
pub enum Lookup<T> { Found(T), Miss, Unavailable(Unavailable) }
pub enum Unavailable {
    BootstrapOutage, Partition, DeadlineExceeded, InsufficientRouting, Backend(String),
}

pub struct Exposure { pub to: Recipient, pub disclosed: Disclosed }
pub enum Recipient { LanPeer, Tracker, DnsResolver, Relay, DhtNode, Bootstrap }
pub enum Disclosed { OurAddress, OurNodeId, ContentKey }

/// The single sink. Capabilities append; preflight/status read.
pub struct ExposureLedger { /* … */ }
/// A-priori surface: which Recipients an enabled capability WILL touch.
pub struct ExposureSurface { /* … */ }
```

## Capability traits (seven intentions)

```rust
/// "Find who can give me this NAR." Decentralized, exact-key, no enumeration.
/// Backed by a Kademlia VALUE store, so the signed record is learnable without
/// the provider being online. (libp2p-kad: put_record/get_record — NOT get_providers.)
#[async_trait]
pub trait ProviderDirectory: Send + Sync {
    async fn find_providers(&self, key: &ContentKey, budget: &DiscoveryBudget)
        -> Lookup<Vec<ProviderRecord>>;              // exposure -> ledger
    fn declared_exposure(&self) -> ExposureSurface;
}

/// "Tell the network I can serve this NAR." Eligibility decided above the seam.
#[async_trait]
pub trait AvailabilityAnnouncer: Send + Sync {
    async fn announce(&self, record: &ProviderRecord, budget: &AnnounceBudget)
        -> Result<Receipt, AnnounceError>;
    async fn withdraw(&self, key: &ContentKey) -> Result<Receipt, AnnounceError>;
    fn declared_exposure(&self) -> ExposureSurface;
}

/// "Learn how to dial this NodeId." PRD axis 2 — its own gate-able seam, used BY
/// transfer/announce internally; DialInfo never surfaces to the core, the policy
/// choice (explicit peer list vs pkarr/Mainline/DNS) and the exposure do.
#[async_trait]
pub trait NodeLocator: Send + Sync {
    async fn locate(&self, node: &NodeId, policy: &ResolutionPolicy)
        -> Lookup<DialInfo>;                         // exposure -> ledger
    fn declared_exposure(&self) -> ExposureSurface;
}

/// "Get the bytes from a provider." gate-1-verified raw NAR, size-aborted.
/// == today's `Transport`. Selected at request time by TransportTag (a claim
/// carries several offers) — a legitimately-runtime axis, kept in a registry.
#[async_trait]
pub trait NarTransfer: Send + Sync {
    fn tag(&self) -> TransportTag;
    async fn fetch(&self, content: &Blake3Digest, offer: &KnownTransport,
                   envelope: &SafetyEnvelope) -> Result<Vec<u8>, TransportError>;
}

/// "Hand out bytes to whoever asks, within budget." A lifecycle, not a call.
/// TASK-150: the supply SOURCE is bound to the concrete server at construction, not
/// passed here — declared-size-before-production (task-72 GAP-1) and
/// cancellation-safety are runtime-layer invariants the backend's own sealed,
/// plan-based supplier enforces below this seam (see the ADR in capabilities.rs).
#[async_trait]
pub trait NarServer: Send + Sync {
    async fn serve(&self, budget: ServeBudget) -> Result<ServeHandle, ServeError>;
}

/// "Ask THIS peer, directly, whether it holds these NARs." Named-key only.
#[async_trait]
pub trait PeerHoldQuery: Send + Sync {
    async fn ask_holds(&self, peer: &NodeId, query: &BatchHoldQuery, budget: &DiscoveryBudget)
        -> Lookup<BatchHoldResponse>;                // exposure -> ledger
    fn declared_exposure(&self) -> ExposureSurface;
}

/// "Notice peers near me." LAN-scoped; admitted only after the global gate.
#[async_trait]
pub trait LocalPeerDiscovery: Send + Sync {
    async fn nearby_peers(&self) -> Vec<NodeId>;     // exposure -> ledger
    fn declared_exposure(&self) -> ExposureSurface;
}
```

## The umbrella

```rust
pub trait PeerFabric: Send + Sync {
    fn node_id(&self) -> NodeId;

    fn provider_directory(&self) -> Option<&Arc<dyn ProviderDirectory>>;
    fn announcer(&self)          -> Option<&Arc<dyn AvailabilityAnnouncer>>;
    fn node_locator(&self)       -> Option<&Arc<dyn NodeLocator>>;
    fn transfer(&self, tag: TransportTag) -> Option<&dyn NarTransfer>; // via registry
    fn server(&self)             -> Option<&Arc<dyn NarServer>>;
    fn hold_query(&self)         -> Option<&Arc<dyn PeerHoldQuery>>;
    fn local_peers(&self)        -> Option<&Arc<dyn LocalPeerDiscovery>>;

    fn exposure_ledger(&self) -> &ExposureLedger;

    // Defaulted hints a backend may answer from local state (the libp2p backend does
    // on a lan-share node: ping liveness and the holdings exchange, docs/lan-holdings.md).
    fn peer_usable(&self, provider: &NodeId) -> bool { true }       // false: known down
    fn peer_rtt(&self, provider: &NodeId) -> Option<Duration> { None }
    fn known_holders(&self, nar_hash_sha256: &[u8; 32]) -> Option<Vec<NodeId>> { None }
    fn listed_holders(&self, nar_hash_sha256: &[u8; 32]) -> Option<Vec<NodeId>>; // default: known_holders
}
```

The defaulted methods are hints, never authority: a listed holder may still fail to
serve, and the caller falls back. `None` means "no such knowledge, ask the directory".

Downstream code takes `&dyn PeerFabric` (or the concrete `Fabric`); `App` is a
plain type, no `where F: PeerFabric + …` spread. A `FakeFabric` (per-axis fakes)
exercises the whole daemon substrate-free.

## Leech / consume-only, at the seam (TASK-78)

A **leech** fetches from the swarm but gives nothing back: it does not SERVE and
does not ANNOUNCE. Because participation is expressed as `Some`/`None` on the
umbrella, the leech is a **transport/discovery-agnostic decorator** —
`peer_fabric::LeechFabric` — that wraps ANY `Arc<dyn PeerFabric>` and forces the
two GIVE axes to `None` while passing every CONSUME axis (directory, locator,
transfer, hold-query, local-peers) and the exposure ledger through unchanged:

```rust
fn announcer(&self) -> Option<&Arc<dyn AvailabilityAnnouncer>> { None } // GIVE — masked
fn server(&self)    -> Option<&Arc<dyn NarServer>>            { None } // GIVE — masked
// every other accessor delegates to the inner fabric
```

This is the AC#4 realisation: **any backend inherits the same
remote-observation contract with no per-backend code**, because the mask sits on
the seam, not inside a stack. Two properties make it airtight rather than
cosmetic:

- **Non-bypassable, fail-closed at the seam, not scattered `if leech` checks.**
  `LeechFabric` deliberately exposes **no accessor that hands the wrapped `inner`
  back out** — exposing it would let a holder call `leech.inner().server()` and
  reach the very axes the mask removes. The only way to read a leech's
  capabilities is the `PeerFabric` impl, whose `server()`/`announcer()` are
  hard-coded `None`. On the libp2p backend serving is a lifecycle armed only by
  `NarServer::serve()` (which installs the inbound gate); with `server()` masked
  to `None`, no composition root / `run()` / future caller can reach the inner
  server to start it, and with no installed gate the accept loop drops every inbound
  `/nar` stream before reading the request (`nar.rs`: `admit_accepted_stream`,
  `None => Decline`), so the fetcher gets `Unavailable` and falls back to its next
  offer or the upstream substituter.
- **The mask is load-bearing over CONTENT, and each give-axis is proven
  independently.** `fabric-libp2p/tests/leech_seam.rs` wraps a **content-bearing**
  fabric (a real supplier, so it *could* serve) in `LeechFabric` and shows a
  reachable peer that dials it directly still gets nothing (`Unavailable`); the reddening
  mutation *unwraps* the fabric and installs the gate through the inner server, so
  the very same fetch returns the bytes — proving the mask, not an empty node, is
  what withholds the content. A sibling test does the same for the **announce**
  axis (wrapped ⇒ `find_providers` misses; unwrap + announce ⇒ Found). Each
  mutation flips exactly one axis (the serve test never announces; the announce
  test never serves), so a serve-only or announce-only re-enablement is caught on
  its own. The peer-fabric unit tests mirror this per-axis independence at the
  seam.
- **The e2e exercises the seam.** `daemon-libp2p --libp2p-leech` threads the
  `LeechFabric` into `daemon_core::run` (behavioural enforcement). The `libp2p-leech` e2e scenario
  launches **`/bin/daemon-libp2p`** for the node under test, so the end-to-end
  proof (a second consumer gets nothing from the leech and falls back; the serving
  mutation flips it to 0 upstream) exercises the actual `LeechFabric` seam.

- **HONEST LIMIT — a leech still SENDS its lookups (AC#5).** Consume-only is NOT
  private lookup. The CONSUME axes stay present and are exactly what a leech uses:
  `provider_directory` sends `get_record` queries and `node_locator` sends
  peer-routing queries, both disclosing this node's interest to the DHT nodes
  they touch — and those disclosures still land in the **same** exposure ledger
  (passed through unchanged), so status/preflight read them identically to a
  non-leech consumer. A leech hides what it SERVES and ANNOUNCES; it does **not**
  hide what it LOOKS UP. The shipped `daemon-libp2p --libp2p-leech` prints this
  distinction verbatim at startup (`LIBP2P-LEECH consume-only …`) and refuses,
  fail-fast, to be combined with any give-side flag (`--libp2p-provider`,
  `--libp2p-announce-after-fetch`, seed/store supply, the public-allowlist door).

## How both stacks map onto it

The iroh column is the design as planned; that backend is removed.

| Intention | Trait | iroh backend (removed) | libp2p backend |
|---|---|---|---|
| find providers | `ProviderDirectory` | iroh-dht-experiment value store | `libp2p-kad` `get_providers` index, then `get_record` per provider |
| announce | `AvailabilityAnnouncer` | value `Set` over the DHT | `libp2p-kad` `start_providing` + `put_record` |
| dial a NodeId | `NodeLocator` | pkarr / Mainline (TASK-138) | Identify + Kademlia |
| fetch NAR | `NarTransfer` | `iroh-blobs get_blob` | libp2p request-response / stream |
| serve NAR | `NarServer` | `iroh-blobs` provider | libp2p stream handler |
| ask a peer | `PeerHoldQuery` | BatchHoldQuery ALPN | libp2p request-response |
| nearby peers | `LocalPeerDiscovery` | iroh mDNS | `libp2p-mdns` |

**Directory: provider index plus value store (hybrid)** — libp2p-kad's
`get_providers` returns PeerIds only (no offers/expiry/signature), so it serves as
the multi-provider index, and each provider's signed `ProviderRecord` lives in the
value store under a per-provider composite key (`put_record`/`get_record`), which keeps
`find_providers → Vec<ProviderRecord>` honest. The ADR is at the top of
`fabric-libp2p/src/lib.rs`.

(History.) A **dual-stack** arrangement (iroh-blobs transfer + libp2p-kad directory) is one
`Fabric` returning impls from two libraries — the core never knows. It was once **the
default** (Mark-emulator decision 2026-08-12, TASK-147); the iroh half was later removed
and the shipped daemon is single-stack libp2p. The reasoning, forced by the TASK-126
spike: `libp2p-kad` is the only substrate that stores our opaque `ContentKey →
signed ProviderRecord`, while iroh-blobs is the proven, green NAR transfer — so
the shipping fabric mixes them. The honest cost: there is **no `NodeRuntime`
abstraction beneath the fabric**, so dual-stack runs two event loops / two
holepunchers and links two dependency closures; the shared-ed25519 `PeerId ==
NodeId` derivation unifies *identity, not connectivity* (a peer is dialable once
per stack). This is acceptable because the directory is **untrusted,
availability-only hint infrastructure** — a bad or missing record costs an
upstream fallback, never a bad store path (Nix re-verifies) — so we buy the
second stack for the *one* primitive iroh lacks, not for trust. The collapse to one
stack happened without the planned iroh-vs-libp2p transfer measurement: the iroh
backend was unused, and the single-stack `daemon-libp2p` is the only binary.

## The freeze surface (RESOLVED by TASK-126's spike + freeze)

TASK-126 freezes `ContentKey` + `ProviderRecord` under deep review. You cannot
freeze a codec on top of an experimental substrate whose *own* record format
moves. So the freeze surface must be **our schema inside an opaque value the DHT
merely stores** (`ContentKey → signed opaque bytes`). If iroh-dht-experiment only
exposes its *own typed* records (no opaque value store), the freeze leaks into
it and **libp2p-kad's stable `put_record`/`get_record` becomes the safer freeze
target — flipping primary/fallback.** Decide empirically; do not freeze on faith.

### SPIKE DECISION (2026-08-12) — primary/fallback FLIPPED, evidence-based

Read `iroh-dht-experiment`'s source (github.com/n0-computer/iroh-dht-experiment,
`src/lib.rs`). It stores a **fixed typed `Value` enum**, NOT a generic opaque
`Vec<u8>`:

```rust
pub enum Value { Blake3Provider(..), ED25519SignedMessage(..), Blake3Immutable(..) }
```

Its opaque-carrier variants each **bind the storage key to the value**, none of
which is our content-derived `ContentKey → mutable, multi-provider, signed record`:
- `Blake3Immutable { timestamp, data }` — key MUST equal `blake3(data)`; immutable,
  so no sequence / refresh / withdrawal.
- `ED25519SignedMessage { timestamp, signature, data<=1024B }` — key IS the signer's
  **public key**, i.e. keyed by *provider identity*, not by content (multiple
  providers of one content cannot share a key). Wrong lookup axis.
- `Blake3Provider { timestamp, node_id }` — a bare provider tuple, no
  offers/sequence/signature.

Also experimental (record validation is a `TODO`). **Conclusion: it cannot store
`ContentKey → signed ProviderRecord` as an opaque value under a content-derived,
mutable, multi-provider key.**

**→ libp2p-kad `put_record`/`get_record` is the PRIMARY freeze target** — its
`Record { key: arbitrary, value: opaque Vec<u8> }` is exactly the opaque-value
model. **iroh-dht-experiment is the FALLBACK / future candidate** (blocked today
for our keying model; if it later grows a content-keyed opaque value, our record
already fits its 1024-byte `ED25519SignedMessage.data` carrier — which is why
`MAX_PROVIDER_RECORD_BYTES = 1024`). The **freeze is safe regardless**: the codec
emits `ContentKey → signed opaque bytes`, and libp2p-kad *guarantees* opaque-value
storage, so the opaque-value model holds no matter which backend TASK-103 adopts.

### What is now FROZEN (peer-fabric)

- **`ContentKey` recipe** (`content.rs`): `BLAKE3 derive_key(CONTENT_KEY_CONTEXT,
  signed_sha256_NarHash)`, domain-separated ON PURPOSE (the inverse of
  `Blake3Digest`'s plain unkeyed recipe), pinned by a compile-assert + golden
  vectors + a one-byte namespace-mutation control + an independent python
  `blake3 derive_key` anchor (`scripts/check-content-key-derivation.py`).
- **`ProviderRecord` / `ProviderWithdrawal` codec** (`record_codec.rs`): a versioned,
  canonical **fixed-layout binary** opaque value, ed25519-signed over
  `SIGNING_DOMAIN || body`; the `provider` `NodeId` **is** the verifying key
  (self-verifying). A fixed layout structurally forecloses any IP/port/relay
  **address**/StorePath/second-digest/unasked field (AC#2). Fail-closed decode
  (`decode_provider_assertion`) with a distinct typed rejection — oversized,
  truncated, trailing-bytes, unknown-version, unknown-kind, unknown-offer,
  too-many-offers, bad-provider-key, bad-signature, **wrong-key (SSOT)**, stale —
  each with a bite test. The original tag-0 Iroh/tag-1 BitTorrent bytes remain
  pinned, byte-for-byte, in `peer-fabric/tests/golden/provider_record_v1.json`.
- **Additive ProviderRecord tag 2** (TASK-156): schema and signing domain stay v1;
  the explicit union gains `OFFER_LIBP2P = 2` with
  `tag:u8 | provider_node:32 | hint_count:u8 | relay_node:32 * count`. The provider
  node is self-serve. Relay identities are signed, strict non-small-order ed25519
  keys, strictly ascending and unique, distinct from the provider, and capped at
  two. Relay addresses are intentionally absent. There may be at most one Libp2p
  offer per record. A historical v1 reader fails closed with `UnknownOffer { tag:
  2 }`; an upgraded reader accepts both the original v1 vectors and tag 2. The
  additive bytes live in the separate
  `peer-fabric/tests/golden/provider_record_libp2p_tag2.json`, checked by the Rust
  byte-pin and the independent pure-Python decoder/signature oracle
  `scripts/check-provider-record-libp2p-tag2.py`; the TASK-126 anchor is not edited.
- **Signed relay-hint runtime** (TASK-219): both binaries pass every listen and
  external address through the same construction path. All listeners are registered
  before one bounded, `ListenerId`-correlated readiness wait. The provider builder
  returns a private-field readiness token; all four initial seed/store, LAN/public
  announce doors require it. After the whole batch is content/allowlist verified and
  immediately before signing, the door crosses the token and captures the live
  listener set exactly once, so every record in that batch carries one consistent
  snapshot (an empty batch still crosses the barrier). Relay `NodeId`s must be strict
  ed25519 identities; self, malformed, non-canonical, and over-two sets fail closed.
  Configured or attempted reservations are never publication truth. Announce-after-fetch
  remains event-scoped and derives live truth for that event; no event-driven churn
  reannouncement exists yet, so an already-published stale hint remains TTL-bounded.
  No separate mutable provider-to-relay state is kept.
- **Consumer route order** (TASK-219): query P through raw kad and try direct first;
  a live/public/loopback direct route performs zero hint queries. Otherwise read
  P's exact signed `RelayHints`, query each relay identity through raw kad (at most
  two), and compose bounded circuit addresses transiently. The flat provider-independent
  `known_relays` rollout fallback is used only for an actually empty legacy hint set;
  a non-empty signed set remains authoritative even when every member is unresolved.
  Raw kad may supply relay transport addresses, but an unsigned raw P-to-relay circuit
  address is not authority and is ignored as a candidate. Any connection it opened may
  remain live for concurrent work, but cannot carry this offer unless its exact observed
  relay is authorized. No candidate enters a provider-keyed address map/cache.
- **Live-route authorization** (TASK-219): transient success is tied to the exact
  `DialOpts` `ConnectionId`. Current `ConnectedPoint` facts classify each live
  connection as direct, relayed-via-R, or unknown. The vendored, provenance-pinned
  `libp2p-stream` delta opens the NAR protocol on that exact `(PeerId, ConnectionId)`
  atomically and has no peer-wide random fallback or auto-dial. Mismatched/unknown
  routes remain live but are ineligible for this request. Dropped/timed-out exact dials
  leave bounded authority tombstones until their terminal event; a late success is
  closed before it can become selectable. One absolute dial deadline covers both exact
  connection establishment and stream open. The tests exercise simultaneous substitutions
  on one R2 route and conflicting R2-only/R1-only requests without peer-wide teardown.
- **Rollout dispatch compatibility**: `Libp2pTransport` registers natively under
  `TransportTag::Libp2p`. A separate fallback namespace may translate a historical
  Iroh-tagged offer to the libp2p implementation during rollout, but it reports and
  consumes the Iroh tag explicitly; it does not pretend to be an Iroh transport.
  Native registration always wins regardless of registration order, so the fallback
  cannot clobber a real Iroh backend in a later dual-stack composition.
- **Validation rules** (`record_store.rs`, the salvaged `FakeProviderDirectory`
  oracle — NOT a running DHT, which is TASK-103): monotonic sequence, idempotent
  refresh, explicit signed withdrawal, expiry, replay rejection, concurrent-provider
  merge, no expired/withdrawn resurrection.

### Forward-carried notes (TASK-140/141) — RESOLVED
- **key SSOT**: `record.key` is kept AND signature-bound; `decode_provider_assertion`
  takes the storage key as `expected_key` and rejects `WrongKey`. Duplication is a
  checked invariant, not an accident.
- **`.content` redundancy**: NOT redundant — `content` is the plain-BLAKE3 *fetch*
  identity, `ContentKey` derives from the *sha256* NarHash; neither is derivable from
  the other, so `content` is LEARNED from the record and STAYS.
- **privacy framing**: routing-only nodes see an opaque key in a separate keyspace;
  a k-closest *storing* node learns `content` (narrows, does not hide). Full
  adversarial analysis remains TASK-132.

## Backlog surgery (done)

- **TASK-140** (this seam) — deps `TASK-114` only; built first as the standalone
  `peer-fabric` crate, zero p2p deps.
- **TASK-126** — re-scoped from "implement our own Kademlia" to "select + freeze
  the `ProviderDirectory` backend + opaque-value schema." AC#3 (implement RPCs)
  dropped; spike-gate AC added; deps `+TASK-140`. Hand-rolled work salvaged as a
  `FakeProviderDirectory`.
- **TASK-100** — re-scoped from a duplicate "ContentDiscovery seam" to
  "ProviderDirectory contract hardening" on the TASK-140 seam; deps `+TASK-140`.
- **TASK-103** — "implement the *selected* backend behind the seam"; deps `+TASK-140`.
- **TASK-141** (new) — **IrohFabric adapter + crate split**: extract the welded
  iroh modules (`iroh_runtime` / `iroh_node_*` / `iroh_publication*` /
  `pinned_http`) into a `fabric-iroh` crate; split the frontend into `daemon-core`
  (peer-fabric only); wire the one-backend build + guard; wire `NodeLocator` onto
  TASK-138. Without it the seam is aspirational.
- **TASK-132** (global gate) — unchanged; it is indifferent to hand-rolled vs
  adopted as long as the mechanism is decentralized and the packet guards pass.

## Sequencing

TASK-140 lands **before** TASK-126's freeze — the `ProviderRecord` shape the seam
names and the codec TASK-126 freezes must agree on the opaque-value model.
Build the seam → freeze the schema inside it → adopt the backend.
