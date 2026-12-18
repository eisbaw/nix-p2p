# PRD — nix-p2p: decentralized Nix binary cache (Candidate B)

> **LAN custom-build extension (TASK-305, owner request 2026-09-28).** The
> upstream-only metadata/v2 deferral below is superseded for explicitly enabled
> LAN custom-build sharing. A producer may sign unsigned local outputs with
> an operator-configured Nix key. Relays preserve existing signatures. This
> setting defaults off. With LAN trust enabled every daemon narinfo request
> checks the configured upstream, including disk hits. The deadline is 20 s
> capped by the caller's remaining budget. A successful answer must verify
> under upstream trust and match the requested hash. Only an upstream 404
> permits a matching answer from any configured LAN signer. Nix independently
> verifies signatures and content. Peer lookups and custom NAR requests stay
> LAN confined. The upstream learns the requested store hash. Public
> publication eligibility is unchanged. The pool trusts the custom signer
> and its local store. Pool membership remains unauthenticated. Configuration, wire scope and bounds are in
> [docs/lan-custom-builds.md](docs/lan-custom-builds.md); acceptance requires the
> real multi-store `libp2p-lan-custom-build` regression, not a public-cache fixture.
> **Private routed discovery (TASK-307).** Explicit bootstrap peers may use the
> same strictly checked direct private-IP addresses as LAN transport. This
> enables private VPNs without multicast while preserving the LAN wire scope,
> connection guards and signing authority; public/DNS/relay bootstrap addresses
> remain forbidden without the separate public publication policy.

Status: **ACCEPTED (round 6) — owner declared good enough; handed to phase 2**
Tentative-vs-Committed: **experimental** (confirmed by owner, round 1)

> **Current authority (TASK-114, Wave 2c, experiment contract
> `nix-p2p-tournament-v1`).** This PRD deliberately retains the earlier owner
> decisions as provenance. The Wave-2c reconciliation at the end of this file
> supersedes, for this wave, the older phrases **“DHT-authoritative”**, **“public
> global swarm / announcing opt-out”**, and both historical forms of the
> project-wide **20% egress / 10% latency kill criterion**. Those statements are
> not silently deleted: they explain how the project arrived here, but they are
> no longer implementation instructions. Discovery is evidence-gated; a fresh
> install is upstream-only and joins/publishes to no public network; and
> performance is adjudicated per deployment profile against preregistered
> margins and hard constraints. When old and new prose conflict, the TASK-114
> section is normative.

## Essence / problem

cache.nixos.org is a single point of failure for the entire Nix
ecosystem's *bandwidth*. Its trust role (signing narinfos) is cheap,
replicable, and not the problem; its byte-serving role is. We
decentralize the bytes and only the bytes: a localhost substituter
daemon serves Nix the same binary-cache HTTP API it already speaks,
passing signed metadata through from cache.nixos.org and fetching NAR
payloads from an iroh p2p swarm, hash-verified against the signed
NarHash. An unmodified Nix client re-verifies signature and NarHash
itself, so the daemon and all peers stay outside the trusted
computing base.

**That one mechanism — decentralize the bytes only — serves three uses
(owner, 2026-08-21).** They are distinct products resting on the same
outside-the-TCB trust argument, not one:

1. **Trustless CDN offload** — take bandwidth load off cache.nixos.org
   without trusting any peer (the ecosystem-scale motivation).
2. **A LAN cache with no server** — machines on a LAN discover and serve
   store paths *for each other*, zero-config, with no central storage
   server to operate: the first fetch hits the CDN, the rest come from a
   neighbour. This is the honest first product — cross-nixpkgs-rev closure
   overlap in an open global swarm is structurally near-zero, so useful
   sharing is bounded to a **pin-cohort** (org/LAN), not the whole world.
3. **Trusted peer pools** — a pool on the same nixpkgs pin (an org, a
   team, a CI fleet) shares its already-built, signed packages among
   themselves, so one build — or one CDN fetch — serves the whole cohort.

**MVP promise (settled, round 1): bandwidth offload, not outage
resilience.** Metadata always comes from cache.nixos.org (plus the
daemon's local disk cache). Full outage resilience — p2p relay of
signed narinfos — is explicitly v2; the claim schema must not
preclude it.

**Value thesis to validate, not assume (architect review, round 2):**
peers must actually beat or usefully supplement a global CDN as a
byte source. Residential uplinks, thin seeders, and leech opt-outs
all argue against; the implementation strategy below is deliberately
measurement-first so this thesis is tested before any DHT code
exists.

**HISTORICAL SCOPE CHANGE (owner directive, 2026-08-08; superseded as a
Wave-2c decision rule by TASK-114): the kill criterion was DESCOPED to a
non-blocking metric.** The project proceeded to the p2p wave regardless of the
wave-1 measurement outcome. That remains the provenance for task-16 and for why
the p2p implementation exists; it no longer means “performance cannot reject a
deployment profile.” The measurement instrument (task-9) remains the stable
comparison basis. See the current, context-specific profile rules below.


## Implementation strategy (settled, round 2, owner)

**Wave 0 is a transparent proxy**: a daemon that does nothing but
intercept binary-cache HTTP traffic and pass it to the real
cache.nixos.org. This is the hook point everything else grows from,
and it is independently useful: it carries the measurement
instrumentation (net cache egress, request timing, narinfo→nar gaps
from real builds) that validates or kills the value thesis.

Capabilities are then added gradually behind **module interfaces**:

- `NarinfoSource` — narinfo lookup (upstream HTTP now; disk cache;
  mock for tests; p2p relay in v2).
- `NarSource` — resolve(NarHash) → verified NAR stream (upstream
  HTTP now; iroh whole-blob later; chunked castore in C).
- The upstream cache itself is mockable: tests run against a fake
  cache.nixos.org with controlled latency, failures, and content.

**Two components, strictly separated (settled, round 4, owner):**

1. **The product daemon** (the decentralized proxy): very modular,
   everything behind the interfaces above.
2. **A local test cache-proxy**: a simple — hardcoding allowed —
   transparent *caching* proxy that fronts cache.nixos.org. It exists
   first as a pre-step: deep and broad test runs are developed against
   it so the real cache is never loaded needlessly. It remains
   permanently as the test fixture for fault injection (latency,
   failures, wrong/corrupt data), so adversarial-upstream logic never
   lives inside the product daemon. Product modularity is for
   capability growth; the test proxy earns none of that complexity.

   Code sharing between the two (settled, round 5, owner): **low-level
   crates only** — pure-data code such as narinfo parsing and shared
   types (likely nix-compat upstream anyway). No shared proxy or HTTP
   logic: the fixture stays an independent witness of wire behavior.

**Test strategy (settled, round 2, owner)**: container-based e2e from
the start — controlled `nix.conf`, controlled networking, multiple
daemon nodes connected to each other. Both docker-compose-style
container setups and NixOS VM tests are in scope (VM tests give real
nix-daemon + systemd semantics; compose gives fast iteration and
adversarial network shaping). The e2e harness is wave-0 scope, not an
afterthought: the additive invariant and crash behavior (below) must
be tested from the first release.

Standing test topologies (settled, round 4, owner):
- nix client → product daemon → local test proxy → (mock | real
  cache), the everyday development loop;
- **long-chain**: multiple proxies chained (client → daemon → daemon
  → … → test proxy → upstream) to prove composition — correct
  passthrough, no header/metadata mangling, sane timeout behavior —
  survives depth;
- multi-node p2p topologies with fault injection at the test proxy.

## Users / actors

- **Operator**: a NixOS/Nix user who installs the daemon and adds it
  as the preferred substituter. Expects zero behavioral change except
  bandwidth offload and bounded latency.
- **Peers**: other instances of the same daemon; untrusted byte
  sources, DHT publishers, optional gossip participants.
- **cache.nixos.org** is the default upstream metadata authority and
  HTTP fallback. Explicit LAN trust permits custom signatures after an
  upstream 404 as described above.
- **HISTORICAL deployment model (round 1; superseded for Wave 2c): public
  global swarm, documented privacy risk.** Announcing was opt-out (leech mode).
  The provenance is retained, but current installs are upstream-only/private
  and every LAN or public participation mode is explicit opt-in; see TASK-114.
- **Privacy invariant (settled, round 3): no enumeration, ever.**
  Peers answer yes/no to a concrete NarHash query and serve bytes on
  request; there is no endpoint that lists holdings. Precisely: this
  protects *unguessable* paths (secret/private derivations — their
  store hashes cannot be constructed by an outsider). It does NOT
  prevent targeted membership probing of guessable public paths
  (anyone can compute the store path of any nixpkgs derivation);
  that residual leak stays documented under the public-swarm risk.
  **Owner decision 2026-12-03 (TASK-335): one scoped exception.** Inside
  the trusted, LAN-confined `lan_share` pool (explicit LAN signing keys,
  LAN-only connections) each node pushes its peers the set of paths it can
  serve (fingerprints of store hashes and NarHashes; exact or Bloom), so
  "which LAN peer holds X?" is a local probe. The exchange is never
  installed without LAN confinement, is refused on any non-LAN connection,
  and does not exist for `public_share`, `consume_only` or the public DHT:
  there the no-enumeration rule holds unchanged. A listed path is only a
  hint; trust and integrity checks are untouched (docs/lan-holdings.md).
  **Owner decision 2026-12-04 (TASK-341):** the list also marks each path
  public (upstream-signed) or custom, and pool nodes measure each other's
  bandwidth (1 MB probe per peer per minute). These measurements guide the
  choice of payload source for public NARs. The upstream metadata check
  takes precedence over the earlier custom-hash privacy rule. Holdings
  cannot suppress it, even when every peer reports a custom path.

## What good looks like

- **Net egress at cache.nixos.org measurably drops** with the daemon
  enabled vs without, on a realistic multi-node testbed. (Gross
  "bytes from peers" is not the metric — hedges that lose the race
  still pull cache bytes.)
- `nix build` tail latency bounded at (cache latency + hedge window),
  holding even with completely cold daemon state. Cold start degrades
  offload ratio, never latency.
- **No penalty over cache.nixos.org, under load too** (owner, 2026-12-05):
  with nix-p2p first, a realise is never slower than Nix fetching from
  cache.nixos.org directly, in every peer state (none, healthy, busy,
  frozen, slow link) and also when the host is under CPU or I/O load.
  Load is a test condition, not noise: it is measured by running both
  sides interleaved under the same bounded load, and the daemon's own
  CPU per realise counts, because under load it becomes wall time.
  **Accepted exception** (owner, 2026-12-16): the cold no-peer state may
  run up to ~2% over direct (measured 101-103%), once per path per hour
  (Nix negative-caches the delegation's 404; warm no-peer is 99-100%).
  The ~2% is the per-path LAN ask that recovers a freshly built custom
  path while its holdings push lags; Nix's own two-substituter floor was
  measured at 100% by a stub substituter, and the ask is load-bearing
  (removing it loses those paths). Full-peer is 57-62% of direct; every
  other arm is at or below direct. Evidence: evidence/task-347/RESULTS.md.
  Removing the exception needs a protocol change (batch asks or a
  holdings-freshness signal), tracked as a task, not a shortcut.
  (Owner, 2026-12-16, second confirmation: the GOAL WORDING itself is relaxed
  to this carve-out - "at or below direct in every arm except cold no-peer,
  bounded at ~2%, once per path per hour" - after the 302 handoff lever was
  implemented, measured WORSE (103%), and reverted; the 2% is proven to be
  the cost of giving the peer a real chance on the ~40 shared-dep paths.)
- A daemon started with empty state can resolve claims via the DHT
  and fetch from peers on its first request — no warm-up requirement.
- **Additive invariant, precisely**: the daemon advertises correct
  `nix-cache-info` (priority below cache.nixos.org's 40,
  WantMassQuery set correctly); with the daemon stopped or killed
  mid-transfer, Nix falls back and the build still succeeds. This is
  a standing e2e test, not a slogan.
- A path fetched via p2p is byte-identical to cache-served —
  enforced by the NarHash gate.

## What bad looks like

- Everyday builds get slower — DHT resolve latency (1–4 s typical)
  leaking into the request path.
- Offload theater: dashboards show peer bytes while cache.nixos.org
  egress is unchanged or worse (lost hedge races, duplicated pulls).
- A frozen-surface change after peers exist (claim schema, DHT key
  derivation, addressed unit) that splits the network.
- The daemon must be trusted for integrity (design bug).
- DHT announce traffic that is abusive to the shared DHT or melts
  home NAT tables.
- Works in the container harness, fails behind real-world NAT.

## Scope & non-goals

In scope (MVP, in delivery order):
- **Wave 0**: local test cache-proxy (the pre-step shielding
  cache.nixos.org) + transparent product proxy + `nix-cache-info`
  semantics + narinfo/claims disk cache + measurement + container/VM
  e2e harness with mock upstream, long-chain, and multi-node
  topologies.
- **Then (historical round-3 discovery plan; superseded by TASK-114)**:
  iroh-blobs whole-NAR transfer (client + provider) behind
  `NarSource`; DHT-authoritative claim resolution **plus bounded
  fan-out yes/no queries to known peers** (this is how un-announced
  whole-store supply becomes reachable, and the gossip accelerant's
  real role: maintaining a set of live peers worth probing);
  speculative prefetch; HTTP hedge with **throughput-based abort** (a peer that
  starts fast then stalls at 50 KB/s must lose the race too — start
  latency alone is not the guardrail); announce-after-fetch with an
  explicit **announce budget**; leech-mode flag.
- **Seeding via `nix-store --dump`** (or equivalent): NARs are
  regenerated deterministically from /nix/store on demand — no
  second copy of the store, no retention policy problem, and NarHash
  for any local path is computable locally (no narinfo herd against
  the cache). Serving any bit-identical path — including locally
  built ones — is safe *by construction*: the consumer's NarHash gate
  is the arbiter, not the producer's provenance. (Reversed from
  round 2 after architect review; final scope = open question 2.)
  **SETTLED by task-61, 2026-08-09 — see "Supply model" below: this
  bullet is now implemented, not aspirational, and its costs are
  written down.**
- Linux first. NixOS module for deployment.

Non-goals (explicit):
- Outage resilience for metadata (v2; schema keeps the door open).
- Decentralizing *trust* (Trustix territory).
- Chunk-level dedup (Candidate C; seam kept open).
- Incentives/economics; long-tail availability guarantees. The long
  tail is where a CDN is strong and swarms are weak; MVP does not
  pretend otherwise.
- Private swarms / pre-shared topic keys (possible later).

## Key decisions (settled)

| Decision | Choice | Why |
|---|---|---|
| Integration | Native substituter daemon, not nginx proxy | Substituters list does fallback; daemon sees narinfo → prefetch; one moving part |
| Delivery | Transparent proxy first, capabilities behind module interfaces, mockable upstream (round 2, owner) | Hook point + measurement before p2p; value thesis tested before DHT code |
| Testing | Container + NixOS VM multi-node e2e from wave 0 (round 2, owner) | Controlled nix.conf/networking; real nix-daemon semantics; crash/fallback tests standing |
| Payload granularity | Whole-NAR blobs | One BLAKE3 per NAR; no chunking agreement; shippable (C deferred) |
| **Addressed unit** | **Raw (uncompressed) NAR**, BLAKE3 (round 3, owner) | Enables `--dump` seeding + C dedup; narinfo transport fields rewritten (unsigned, legal); ~3x wire bytes until per-connection zstd (a policy surface, not frozen) |
| **Seeding scope** | **Whole /nix/store via `--dump`**, but strictly **query-answer only: yes/no per NarHash, no enumeration** (round 3, owner) | Largest supply at zero storage cost; listing endpoint would leak secret path names — see privacy invariant below |
| **Announce policy** | **On-demand only**: publish a claim only when a path is fetched through the daemon (round 3, owner) | Demand-proven records; minimal DHT load; supply lags demand — un-announced holdings reachable via peer yes/no queries |
| **Kill criterion (historical; superseded by TASK-114)** | **<20% net cache-egress cut on the favorable testbed kills the p2p thesis**; p95 build latency regression must stay <10% (round 3, owner) | Preserved provenance; Wave 2c now applies profile-specific margins plus hard latency/privacy/resource constraints rather than killing every context at once |
| Transport | libp2p `/nar/4` streams (BLAKE3/Bao-verified 64 KiB leaves) behind the `PeerFabric` seam; the iroh / iroh-blobs backend was removed (TASK-327) | BLAKE3 incremental verified streaming, QUIC + holepunching; not the fixed stack — see P2P substrate row |
| Discovery (historical; superseded by TASK-114/TASK-126) | DHT-authoritative, gossip as accelerant (round 1, owner) | Preserved provenance; the chosen substrate remains evidence-gated, but production now requires a passing decentralized exact-key mechanism |
| **P2P substrate** (2026-08-12) | **libp2p-PRIMARY behind the `PeerFabric` seam: libp2p-kad is the mandatory discovery layer; iroh is an OPTIONAL transport** | iroh is a connectivity substrate with NO content-provider routing ("who has hash X?") — only address lookup; so discovery is `libp2p-kad` `get_providers`/`start_providing` (robust, IPFS-proven), adopted not invented (no hand-roll, no Kademlia-over-iroh). iroh-blobs was kept as an optional `NarTransfer` for its NAT traversal and removed unmeasured (TASK-327); discovery is libp2p-kad regardless. Serving core stays stack-neutral. See `docs/peer-fabric-seam.md` |
| Latency guardrails | Prefetch + hedge (throughput-abort) | The only thing keeping DHT seconds off the user path — load-bearing |
| Metadata | cache.nixos.org only + daemon disk cache | Bandwidth offload MVP (round 1, owner) |
| Privacy (historical; superseded by TASK-114/TASK-120) | Public swarm, documented risk, leech opt-out (round 1, owner) | Preserved provenance; fresh installs are upstream-only/private and LAN/public participation is explicit opt-in |
| Trust | Signed fields untouched; Nix verifies sig + NarHash | Daemon/peers outside TCB. Note: passthrough is **not byte-verbatim** — the settled addressed unit is the raw NAR, while link compression is transport policy |
| Language / toolchain | **Everything in Rust** (tokio); **nix flakes** for the dev/build environment (round 4, owner) | iroh is Rust; nix-compat crates exist; flakes pin the toolchain and feed the NixOS VM tests directly |
| Test upstream shield | Separate simple local caching proxy, permanent fixture, fault injection lives there — never in the product (round 4, owner) | Protects cache.nixos.org from test load; keeps adversarial logic out of the modular daemon |

## Modularity seam for Candidate C (load-bearing requirement)

- **Claim record versioned from day one**; payload is a tagged enum
  (`WholeNar { blake3 }` now, `CastoreRoot { digest }` later);
  reserved room for v2 narinfo relay and future claim signatures.
- **`NarSource` trait** hides whole-blob vs chunked assembly from the
  HTTP layer (and, in wave 0, hides plain upstream HTTP).
- **B→C is a supply contract, not just a schema swap** (architect):
  C nodes MUST remain able to serve whole-blob requests to B nodes —
  render the NAR from chunks and keep/compute the bao outboard for
  the whole-NAR BLAKE3. Without this stated requirement, C forks the
  supply network the day it ships.
- Transfer uses stock iroh-blobs ALPN.

## Irreversibility map

Frozen once peers exist (deep-review surfaces):
- **The addressed unit and hash function** — raw NAR vs compressed
  file, and BLAKE3-of-that-unit. This is settled as BLAKE3 of the raw
  NAR; once peers exist, bytes they already hold cannot be re-addressed.
  It freezes *harder* than the schema, which can at least be versioned.
- **Claim record schema** (version field, payload enum, reserved
  fields).
- **Any selected global discovery mechanism & key derivation** (substrate,
  NarHash→key mapping, record contents). Historically this assumed a DHT;
  TASK-126 now **adopts** (does not hand-roll) one viable decentralized substrate
  behind the `PeerFabric` seam and freezes OUR key/record schema as an *opaque
  value inside it*, so the substrate's own wire format may churn without touching
  the freeze. Failure to find one blocks production qualification rather than
  completing the gate.
- **Trust invariant**: signed narinfo fields untouched + NarHash
  gate. Changes here are security events, not refactors.

Fixed externally (cannot change, must conform):
- Nix binary-cache HTTP API (incl. `nix-cache-info`
  priority/WantMassQuery semantics, narinfo compression/transport
  fields); ed25519 signature scheme; Nix's client-side narinfo cache
  behavior (30-day positive TTL — see risk 5); (if mainline) BEP
  semantics and rate norms.

Tentative / replaceable (velocity surfaces):
- ~~Whether a local blob copy exists at all (`--dump`-on-demand vs
  stored blobs — but note: switching *from* stored blobs later means
  re-hashing and a seeding gap; decide deliberately in phase 2).~~
  **DECIDED (task-61, 2026-08-09): no local blob copy exists at rest.
  See "Supply model" below for the arms, the numbers, and the costs
  paid — the re-hash and the seeding gap are now REAL, accepted and
  quantified, not hypothetical.**
- Narinfo/claims disk-cache format; gossip accelerant (optional by
  design); hedge/prefetch/announce policies; NixOS module interface;
  metrics; the container harness internals.

## Supply model (task-61, settled 2026-08-09) — how a node produces the bytes it serves

The question the owner asked: *must a node publish and hold in memory what it
has cached locally?* **No.** This section records the decision, the arms that
lost, and what the winner costs. It decides the irreversibility-map entry
"whether a local blob copy exists at all".

### The measurement that forced the decision

Measured on the owner's real store. **Corrected 2026-08-10** — the first
version of this table used `nix path-info --all`, which counts `.drv` files.
Those are local evaluation artifacts that cache.nixos.org does not serve, and
they are 85.6% of all paths while holding 0.2% of the bytes, so they dragged
the path count up ~7× and the mean NAR *down* ~6×. Re-derived directly from
`/nix/var/nix/db/db.sqlite`:

| Quantity | Value |
|---|---|
| Valid paths (all) | 85,808 |
| — of which `.drv` | 73,412 (85.6%), only 263 MiB |
| **Servable output paths** | **12,396** |
| Total NAR (NarSize, uncompressed) | 105,713 MiB ≈ 103 GiB |
| — signed by cache.nixos.org | 6,769 paths / 53,854 MiB (**50.9% of bytes**) |
| — locally built (`ultimate`) | 2,250 paths / 35,870 MiB |
| Mean NAR (servable) | 8.53 MiB |
| p50 / p90 / p99 | 0.10 / 4.48 / 151.06 MiB |
| **p100** | **3186.03 MiB** |
| Byte concentration | top 151 paths = 73.5%, top 691 = 91.7% |

Two consequences the earlier table obscured. **Half the servable bytes carry no
upstream signature**, so under the no-enumeration rule they can never be
*published* and stay reachable only by direct hold-query — which makes the
batched hold-query load-bearing rather than an optimization. And the
distribution is far more extreme than "mean 1.44 MiB" suggested: the median is
100 KiB while 151 paths hold three quarters of all bytes.

Against task-65's fitted holder cost of **2.0033 bytes of peak RSS per byte of
uncompressed NAR** (95% CI 2.0021..2.0046, R² 1.0000, ≥5 NAR sizes):

- Holding the whole servable store in the iroh-blobs `MemStore` would cost
  **~206 GiB of RAM** (~105 GiB at the post-supply-model 1.02 slope).
  Disqualifying either way, and not by a small factor.
- The tail is the sharper problem: **one** p100 path costs **~6.2 GiB of RAM to
  serve** at the old slope (~3.2 GiB at the new one) — model output,
  extrapolated past the 8..128 MiB fitted grid, label it as such. The daemon is
  outside the trust base, so *any* peer can ask for the largest NAR we announce.

### The arms

**(a) Regenerate on demand via `nix-store --dump`; hold only bounded in-flight
state.** Optionally persist 64-KiB-leaf Bao outboards (~0.098% of NAR content ≈
103 MiB / 0.10 GiB for this corpus) rather
than content.

**(b) A bounded, evicting on-disk content store (`FsStore`).** An unbounded one
is a full second copy of the serialized NAR corpus — about 103 GiB for the
measured 105,713-MiB corpus, which does not even fit on this project's
development host (43 GiB free). A *bounded* one fits, but then supply
is capped at the budget, which throws away the exact property the "Seeding
scope: whole /nix/store via `--dump`" decision bought: **largest supply at zero
storage cost**.

### Decision: arm (a). No local blob copy exists at rest.

No local blob copy exists at rest. On the primary libp2p `/nar/4` process path,
not even a whole-NAR serve copy exists: a serve retains bounded process/codec
chunks, at most one raw and one encoded 64-KiB leaf, an O(tree-depth)
authentication stack, and a declared-size-derived ephemeral Bao outboard. The
optional iroh-blobs whole-object backend and memory-backed test supply still
materialize their input, and the current libp2p fetch compatibility collector
still builds one `Vec`; TASK-62 owns exposing the bounded verified-leaf primitive
through `peer-fabric::NarStream` and removing that fetch-side O(N) collector. The
PRD's "no second copy of the store, no retention policy problem" position is
**upheld and implemented**, with those boundaries stated rather than hidden.

### What arm (a) costs — stated, not hand-waved

1. **The primary libp2p process path pays two exact dumps per serve.** `/nar/4`
   pass 1 reads exactly `NarSize`, proves EOF + exit zero, prepares the ephemeral
   Bao outboard, and checks its root before status. Pass 2 regenerates exactly
   the same bytes, authenticates each leaf against that outboard before socket
   write, and again proves EOF + exit zero. This removes whole-NAR buffering but
   does not remove preparation latency and adds a second dump. The in-memory
   digest cache avoids rediscovering the address digest; it does not waive either
   serve-time replay because pass-2 nondeterminism must fail closed. Task-64's
   earlier ~204 MB/s whole-object measurement remains context, not evidence that
   the new two-pass path is free. The optional iroh-blobs backend retains its
   separate whole-object add/outboard behavior.
2. **A real, bounded seeding gap.** A restart empties the blob store *and* the
   in-memory digest cache. Until a hold-query re-derives a path's digest, a
   claim already published to the DHT naming that digest is undiallable: the
   fetching peer gets a bounded `Unavailable` and falls back to upstream. This
   is an AVAILABILITY cost, never an integrity one (Nix re-verifies sig +
   NarHash; the daemon is outside the TCB). Warming the whole cache at boot is
   NOT an option — it would re-dump and re-hash about 103 GiB of NAR content.
3. **In-flight memory becomes the whole memory cost, so every term is explicit.**
   Process serving uses bounded process/codec chunks, one ownership-preserving
   raw/encoded leaf handoff, O(tree depth), and the ephemeral outboard; task-72's
   declared-size reservation bounds concurrent admission. Memory-backed supply
   may own its input `Vec`. Fetch remains O(N) only at the named compatibility
   collector until TASK-62 wires the already-bounded internal leaf stream to
   HTTP. Those are hard boundaries of this decision, not implied follow-ups.

### Rejected sub-option: persisting bao outboards

The brief's candidate was the outboard. Under `/nar/4`'s fixed 64-KiB leaves,
64 proof bytes per internal node are ~0.098% of NAR content: about 103 MiB
(0.10 GiB) for this corpus, not the earlier estimate based on physical
`/nix/store` disk usage. It now buys real work on the primary libp2p path: a
valid persisted outboard would remove pass 1 and its proof-
preparation latency on repeat serves. It would not remove pass 2, because each
fresh `nix-store --dump` still has to authenticate against the requested root
before its leaves ship. It remains rejected for now because AC9 has not shown
enough measured repeat-serve benefit to justify ~103 MiB of retained derived
state plus its format, atomic durability, source binding/invalidation, and
operator lifecycle design. Revisit with that evidence; do not claim it buys
nothing.

The API constraint is backend-specific. The new libp2p `/nar/4` implementation
owns its wire and could be extended to load a designed persisted outboard.
Pinned iroh-blobs 0.103 still exposes only content-owning `mem`/`fs` writable
stores, so using the same on-demand-content scheme there would require a custom
`Store` implementation against an unstable trait. That iroh limitation is not a
reason to misdescribe what the libp2p path can do.

**What IS worth persisting now is the 32-byte digest, not the ~103 MiB outboard.**
Binding `NarHashKey -> (StorePath, Blake3Digest, NarSize)` on disk costs about
40 bytes per path beyond the registration already persisted — **~0.5 MB for the
12,396 servable paths, 0.0005% of content** — and closes cost #2 (the seeding gap)
outright, because a store path's content is immutable by Nix's own invariant, so
the digest cannot go stale. It is deliberately NOT done in task-61/72 (the
availability index's stated design is to persist only the source of truth, and
reversing that is its own reviewable change); it is filed as task-82.

### What is NOT in this decision

Task-61 AC#3 (a numeric disk budget, an eviction bite, a kill-9 reclamation
bite) was written **conditional on choosing an on-disk store**. Arm (a) was
chosen, so it does not apply as written, and it is not silently dropped: its
RAM analogue is a hard requirement of task-72 — a numeric served-bytes budget,
an eviction bite proving the store releases after a serve, and a residency
oracle that is not peak RSS.

## Weak assumptions & risks

1. **Value thesis** (the weakest point, per architect): peers may
   simply be a worse byte source than Fastly for everything the
   swarm can realistically hold (popular recent paths — exactly what
   a CDN caches well). Wave-0 measurement exists to answer this
   before p2p code is written. If it answers "no", the honest outcome
   is stopping.
2. **Prefetch window is structurally zero on repeat runs**: Nix's
   narinfo cache (30-day positive TTL) skips the narinfo GET, so the
   daemon gets no lead time. Mitigation: daemon's own persisted
   claim/narinfo cache makes repeat-path resolution local-instant;
   first-sight paths still enjoy the prefetch window. Offload on
   repeat paths depends entirely on this persistence working.
3. **DHT latency (1–4 s)** must be fully masked by prefetch + hedge;
   if real narinfo→nar gaps are shorter, hedge wins, offload
   collapses (latency stays bounded — the failure is thesis-level,
   not UX-level).
4. **Announce-on-demand means supply lags demand** (settled,
   round 3): a path never fetched through any daemon since deployment
   is undiscoverable via the DHT, regardless of how many stores hold
   it. First-sight fetches always hit the cache; peer yes/no probes
   partially compensate. A young network offloads little — the kill
   criterion measures steady state, not launch day.
5. **Raw-NAR wire cost**: the addressed unit is settled as the raw NAR,
   so an uncompressed peer transfer can ship roughly 3x the bytes of an
   xz cache transfer. `/nar/4` per-leaf zstd reduces link bytes for
   compressible content without changing identity; TASK-197 records the
   synthetic shaped-link cost and benefit. Raw fallback remains required,
   and real-corpus/field value remains an evidence question rather than an
   addressing decision. Choosing compressed-file identity instead would
   still break `--dump` seeding and Candidate C's dedup seam.
6. **Claim spam is amplification DoS, not merely wasteful**: a lying
   claim can point at an attacker-chosen huge blob; iroh verifies
   against the *claimed* hash, so the NarHash gate fires only after
   the full download. Requirement: abort any transfer exceeding the
   signed NarSize/FileSize. (Schema must also not preclude claim
   signatures later.)
7. **Seeder density**: leech opt-outs + laptops + long tail. Accepted
   and stated honestly.
8. **n0 relay dependence** for holepunching; self-hosted relays
   post-MVP.
9. **Privacy accepted, not solved**; leech mode is the mitigation.
10. **iroh API churn**: accepted maintenance tax.
11. **The peer path does ~13x TCP's CPU work per byte, and one
    connection recruits only ~2.7 of 14 cores to do it** (MEASURED,
    task-64, `daemon/examples/iroh_throughput.rs`, `just iroh-bench`,
    110 MiB loopback, medians of 5, 14-core host). Throughput and CPU
    per byte, same host, same payload, same run:

        loopback TCP, one write_all     1165 MB/s   0.98 cpu-ns/B
        loopback TCP, 1452 B writes     1154 MB/s   1.35
        plain UDP, 1452 B datagrams      287 MB/s   4.95
        raw QUIC on the iroh stack       445 MB/s   5.64
        iroh-blobs get_blob              318 MB/s   9.47
        IrohTransport::fetch (product)   204 MB/s  13.20

    CAUSE, with the control that pins it. Two hypotheses were tried and
    REFUTED before this one, so the discriminating experiment matters
    more than the story: `tcp_write_1452` hands the SAME socket and
    protocol the SAME bytes in QUIC-sized pieces — ~79 000 writes
    instead of one — and throughput does not move (1154 vs 1165) even
    though context switches rise 3.6x. So per-syscall granularity and
    handoff COUNT are not the binding term. What does bind is
    per-PACKET work: those 79 000 TCP writes are coalesced by the
    kernel into 3 723 segments of ~31 KB, while the UDP arm's 79 000
    writes become 79 492 real packets of 1451 B — and that difference
    alone costs +3.6 cpu-ns/B (~5.5 us of CPU per extra packet, both
    directions, including the userspace async wakeup). QUIC's GSO wins
    5.8x of that back (13 784 units at ~8.4 KB), which is why QUIC
    beats naive UDP while also doing crypto, congestion control and
    reliability. On top of the packet path, iroh-blobs+bao adds ~3.8
    cpu-ns/B of per-BYTE work at unchanged packet count.
    NOT the cause, each ruled out by measurement: CPU saturation (2.7
    of 14 cores; no OS thread above 0.61 on any iroh arm — though see
    the limits below); crypto; BLAKE3/bao alone (blake3 over the whole
    payload is 0.45 cpu-ns/B, ~3%); our own copies (~12%).
    OURS vs NOT OURS: ~72% of the per-byte cost sits below our code
    (stable at 68-73% across runs). Our `Vec` accumulation plus
    `verify_blake3` and the per-leaf timeouts are ~28%, so deleting ALL
    of our own overhead buys 1.4-1.6x — not the 3.6x the task-42
    framing implies. NOTE one impurity: a slice of the "not ours"
    bucket IS ours (`IrohProvider`'s own provider-event plumbing runs
    on the serve path).
    NOT a host ceiling: concurrent fetches aggregate 306 / 433 / 643
    MB/s at N = 1 / 2 / 4 — sublinear but still climbing at 4, so the
    limit is per-connection. That is the one large lever not yet
    pulled (task-67), and it costs ~3x the CPU for ~2x the bytes.
    WHAT THIS DOES **NOT** ESTABLISH. (a) Every number is zero-RTT
    loopback. Single-stream QUIC on a WAN is bounded by receive window
    over RTT, a regime NO arm here touches, and quinn's defaults can
    bind well below these figures at 30-100 ms RTT. So this is NOT
    "peers are fast enough on a real network" — that is unmeasured and
    is task-63's job. (b) Which per-byte term dominates INSIDE the
    transport is not resolved: the iroh-blobs-vs-our-overhead split
    swings by +-0.7 ns/B between runs of the same binary, so quote the
    ~72% headline, never the sub-percentages. (c) `busiest-thread`
    rules out a saturated OS THREAD, not a saturated tokio TASK — on a
    work-stealing runtime one pegged task migrates and reads as ~0.5
    on several threads. Settling that needs a `current_thread` arm
    that does not exist yet.
    HONEST LIMITS OF THE INSTRUMENT: provider and client share ONE
    process and ONE tokio runtime, so absolute figures are likely
    pessimistic — which is why `fetch` reads 204 MB/s here while
    task-42's in-daemon figure is 210 MB/s for a path that ALSO
    contains all of nix. Conclusions rest on ratios between arms
    measured under identical conditions. One host; load average moved
    2.7-6.5 between runs and several arms move 20% with it; treat
    sub-10% differences as noise.
    NEGATIVE RESULT worth keeping: pre-sizing the receive buffer was
    measured in situ before being written and is worth 0-3% (inside
    noise), against 12% for the same change in isolation. Not shipped;
    it would also let an unverified narinfo NarSize trigger a huge
    eager allocation, and allocation failure in Rust aborts.
12. **Stale figures, twice superseded**: fig-candidate-B/C SVGs show
    gossip-first with tracker cold-start. Round 1 superseded that with a
    DHT-authoritative decision; TASK-114 has now superseded both with an
    evidence-gated mechanism set. Tournament reports may retain unsupported
    cells, but the product gate requires a passing decentralized global cell.
    The figures are provenance only until revised to the current contract.
13. **lan-share public-internet isolation — CONFINED by TASK-280, and the
    `lan-share.v1` scope string is now a FROZEN wire surface.** A
    `--profile lan-share` provider must be given an explicit provably-private
    (RFC1918/ULA) `--libp2p-listen` — a bare lan-share with no listener FAILS
    LOUD (the interface auto-resolve was removed; nix-p2p never guesses a bind).
    Given such a listen, the guard admits it and refuses a wildcard/global/
    relay-circuit listen before any bind, so the INBOUND serve port is
    LAN-scoped. TASK-280 then closes the *transitive* egress leg codex found —
    a dual-homed same-`v1` peer bridging the LAN provider to the public DHT —
    with THREE composed mitigations, all gated on the no-allowlist lan-share
    path only (public-share / consume-only are unchanged):

    - **egress dial VETO** — a swarm-level `LanDialGuard` (`fabric-libp2p`,
      ordered FIRST in the behaviour so it denies before any sibling can act)
      denies any outbound connection to a non-LAN address, under an EXACT
      positive multiaddr grammar (one LAN IP literal + one direct transport
      TCP/QUIC-v1 + an optional terminal `/p2p/<id>`; a COMPOUND address with a
      second public hop is rejected — the terminal pair is what the transport
      dials), including kad's autonomous by-`PeerId` dials of query-learned
      addresses (the per-address `handle_established_outbound_connection` hook is
      the real chokepoint; the `add_address` callsites are gated too, as k-bucket
      hygiene). Honest residual (corrected): because the swarm calls that hook
      only AFTER the transport upgrade, a non-LAN dial COMPLETES A NOISE SESSION
      before the deny — the remote learns our peer-id and observes our source
      address — but NO kad/identify/nar application substream ever opens on it
      (the connection handler is never built), so no record, membership, or
      content byte crosses. A pre-Noise (transport-level) filter would need a
      dial predicate the pinned libp2p 0.57 phased `SwarmBuilder`
      (`.with_tcp/.with_quic/.with_relay_client`) exposes no hook for; the leak
      is the connection metadata of one dropped session (disclosed residual).
    - **serve PROVENANCE (per CONNECTION)** — a lan-share node serves `/nar`
      only over the EXACT connection a stream arrived on AND only if THAT
      connection has recorded LAN provenance. Keying on `(PeerId, ConnectionId)`
      — not "the peer has SOME LAN connection" — closes the connection-confusion
      leg: a peer with one LAN connection AND a second connection over a non-LAN
      address (a serve back over an outbound connection we opened, or a relay
      circuit) is refused on the non-LAN connection. This required threading
      `ConnectionId` through the vendored `libp2p-stream` (its `IncomingStreams`
      item became `(PeerId, ConnectionId, Stream)`).
    - **distinct scope (WIRE FREEZE)** — a lan-share node's KAD and NAR
      substreams negotiate SCOPED protocol names
      (`/nix-p2p/<scope>/{kad/1.0.0,nar/4}`) under
      `LAN_SHARE_NETWORK_SCOPE = "lan-share.v1"` (single-sourced in
      `fabric-libp2p`), so a same-`v1` bridge is cross-scope on the two protocols
      that carry records and content and can never relay a lan-share record onto
      the public DHT. IDENTIFY is DIFFERENT: it negotiates the FIXED libp2p name
      `/ipfs/id/1.0.0` and carries the scope only in its `protocol_version`
      METADATA (`/nix-p2p/<scope>/id/1.0.0`) — it is NOT a scoped substream, so
      the scope split alone does not stop a cross-scope peer from completing
      identify. The swarm therefore also REJECTS, under confinement, an identify
      whose advertised `protocol_version` is not this node's scoped id string,
      dropping its addresses before they seed routing. FROZEN WIRE STRINGS: the
      kad name `/nix-p2p/<scope>/kad/1.0.0`, the nar name `/nix-p2p/<scope>/nar/4`,
      AND (now) the identify `protocol_version` `/nix-p2p/<scope>/id/1.0.0`. The
      `#1` multiaddr grammar and the `#2` per-connection serve auth are LOCAL
      admission decisions, NOT frozen wire.
      **The scope string is a COMPATIBILITY SURFACE:** a lan-share PROVIDER and a
      lan-share CONSUMER both derive their scope from this ONE constant
      (parity is structural — one `effective_network_scope` decision; SCOPE names
      the AUDIENCE/pool a node joins, independent of role, so a LAN leech joins by
      passing `--libp2p-scope lan-share.v1`), so changing the string would
      silently break discovery between deployed nodes. It is VERSIONED (`.v1`) so
      an incompatible change mints `lan-share.v2` with a migration story rather
      than stranding nodes; picked now while cross-host lan-share serving is
      unreleased (no deployed lan-share-on-`v1` base to strand). `--libp2p-scope`
      overrides it for the deliberate advanced case of a shared scope.

    DELIBERATELY-BRIDGED INSIDER RESIDUAL (honest): these mitigations confine
    egress and serving to the LAN and namespace the DHT, but they do NOT defend
    against an operator who DELIBERATELY bridges the pool — e.g. runs a second
    node on `--libp2p-scope lan-share.v1` that is ALSO on the public network, or
    DNATs the serve port. Such a same-scope insider is inside the audience by
    construction; the disclosure names this and the "keep it on the LAN" guidance
    stands. The guarantee is "an ORDINARY public peer cannot join or fetch," not
    "no bridge can ever be built by a cooperating insider."

    Irreversibility: the frozen wire strings (kad + nar + identify
    `protocol_version`) are the durable surface here; the three enforcement
    mechanisms are internal and revisable, but those wire strings are not, once
    nodes ship on them.

## Open questions (remaining — deferred to phase 2 unless grilled further)

1. **Global DHT mechanism (historical question, now owned by TASK-126)**
   (frozen surface, needs a spike not a guess):
   an Iroh-native decentralized content mechanism if one exists vs a dedicated
   Kademlia/DHT substrate vs Mainline only after TASK-96. A centralized tracker
   is an optional comparator, not a candidate for this gate. The decision pins
   provider NodeId records, bootstrap independence, privacy and announce cost;
   TASK-89 separately owns NodeId-to-address dialability.
2. **Peer-query protocol details**: fan-out bound, timeout, how the
   known-peer set is maintained (gossip membership vs past-peer
   cache), and rate-limiting so yes/no probes do not become the new
   enumeration vector (an attacker sweeping queries at high rate).
3. **Figure revision** (housekeeping): fig-candidate-B/C still show
   gossip-first + tracker cold-start. The intermediate instruction to redraw
   them as DHT-authoritative is itself superseded; any revision must show the
   TASK-114 evidence-gated mechanism/profile contract.

## Wave 2 scope (owner goal, 2026-08-08; historical framing)

Build the actual decentralization and CHARACTERIZE it. Not just "make
iroh work" — model and profile the resource/performance envelope, then
derive policies from what the models show.

**Transports (pluggable behind the frozen `NarSource` seam):**
- iroh whole-NAR (Candidate B payload) — FIRST PRIORITY.
- BitTorrent — a SECOND transport backend; the transport interface and
  the claim schema must admit it without a network fork.
- (chunked/castore = Candidate C, later.)

**Discovery/claims (historical 2026-08-08 plan; superseded by TASK-114):**
DHT-authoritative (mainline vs BEP44 vs iroh-native — a spike, first frozen surface), gossip accelerant,
announce-on-demand, no-enumeration privacy (yes/no peer probes),
NodeId->addr via iroh discovery. Keyed on `NarKey::SignedNarHash`
(seam already frozen wave-1) via the correlation catalog.

**Modeling & profiling (load-bearing, reuse/extend task-18 S5
machinery):** scenario models covering TYPICAL and PATHOLOGICAL cases,
estimating **RAM, disk, latency, throughput, and speedup over
cache.nixos.org**. Pathological cases to model at minimum: a slow/
throttled peer on a HIT; a dead/unreachable holder after a positive
claim; DHT resolve timeout / cold-start empty index; NAT-blocked peer
needing relay; thundering herd on a popular path; a lying/spam claim;
seeder churn. Extrapolate to 10s/100s/1000s of peers per S5 (measure
1..30, regression-fit, honest resource-laws-only caveat).

**Policy derivation (findings -> backlog tasks):** the models surface
the decisions. The archetype the owner named: on a HIT whose transfer
is extremely slow, do we (a) abort and fall back to cache.nixos.org,
(b) delayed-race / hedge (start the cache fetch, first-past-the-gate
wins), or (c) adaptive by observed throughput? File a policy task per
such decision the scenarios expose; do NOT hardcode a policy the data
hasn't justified.

**Grounding:** the wave-1 measurement instrument (`net-upstream-egress-v2`,
which already counts a peer hit as a valid 0-egress crossing) is the
speedup/offload yardstick; task-35's real-upstream narinfo->nar gap is
the prefetch-vs-hedge design input.

## Wave 2c reconciliation and tournament decision contract (TASK-114)

This section is the current product/experiment authority. It reconciles the
historical decisions above without erasing them. The contract version is
**`nix-p2p-tournament-v1`**; TESTING.md pins the executable scenario and report
semantics. The experiment remains allowed to conclude that upstream-only, a
LAN-only deployment, consume-only operation, a static backend, or no acceptable
public P2P candidate is the correct result.

### Current product and privacy contract

The invariant boundary remains narrow: signed metadata and trust stay upstream;
only NAR payload bytes may be decentralized; Nix still enforces signature and
NarHash. Discovery is **evidence-gated**, but production qualification now
requires decentralized global exact-key discovery. Global DHT, bounded direct
hold-query, local discovery and the optional centralized tracker comparator are
independent mechanisms behind `ContentDiscovery`. TASK-126 must freeze a viable
decentralized NAR-identity-to-provider-NodeId contract and TASK-103 must
implement and pass it. An unsupported or central-only result leaves the product
gate blocked; it is not a completed discovery capability. Tracker and
named-candidate hold-query must never masquerade as the decentralized global
path.

The following operations are distinct configuration and evidence axes; enabling
one never implies another:

1. **Local discovery** — LAN-scoped presence/address discovery such as mDNS.
2. **Node/address discovery** — learning a NodeId and dialable direct/relay
   locations from an explicit peer list, prior rendezvous, tracker, DNS or DHT.
3. **Content discovery** — asking which named NarHash has an offer; direct
   hold-query remains named-key-only and is not global discovery.
4. **Publication** — emitting a content key/record to LAN, tracker, DHT or
   Mainline infrastructure.
5. **Serving** — accepting inbound requests and uploading payload bytes.
6. **Lookup leakage** — disclosing an IP, NodeId or queried content key to a LAN
   peer, tracker, DNS resolver, relay, DHT/Mainline participant or bootstrap
   service even when publication and serving are off.

A fresh installation selects **`upstream_only`**. Local/P2P discovery, inbound
serving, publication, public trackers, public DHT/Mainline server participation,
and public relay/network joining are all off. Merely installing or starting the
daemon therefore emits no P2P discovery traffic. `consume_only`, `lan_share`
and `public_share` require explicit operator selection; public lookup itself is
public-network participation and is not smuggled into consume-only. A
consume-only configuration can suppress publication and serving yet still leak
lookups if the operator explicitly enables a public lookup mechanism; preflight
must say so. TASK-120 owns the single typed configuration, budgets, preflight
and status proof. TASK-102 remains the publication gate: a public record may
name only content established as signed-public upstream. No public mode permits
inventory enumeration; the only holdings list is the LAN-confined `lan_share`
pool's (TASK-335, see the privacy invariant above and docs/lan-holdings.md).

### Pluggable P2P substrate — the PeerFabric seam (2026-08-11)

All p2p behaviour sits behind one intention-level internal seam, `PeerFabric`,
which names *what the daemon wants* of any substrate — find providers, announce
availability, locate a node, fetch a NAR, serve a NAR, ask a peer, discover LAN
peers — never how a stack does it. The API and its churn-prone detail live in
`docs/peer-fabric-seam.md`.

**Why libp2p is the primary stack and iroh is optional — iroh's shortcomings
(owner direction 2026-08-12).** iroh is a *connectivity substrate*, not a general
P2P framework. Its whole API is "give me a cryptographic `EndpointId` and I will
establish a good QUIC connection to it" — excellent NAT traversal, relay fallback,
QUIC multipath. What it does **not** provide is the thing a decentralized cache
most needs:
- **No content-provider routing.** iroh has no "who has hash X?" query — no
  Kademlia `GET_PROVIDERS`/`ADD_PROVIDER`, no generic content DHT. Its only DHT is
  an *address-lookup* mechanism (`EndpointId → signed pkarr record → addresses`,
  optionally via the BitTorrent Mainline DHT); you must already know the
  EndpointId. (TASK-126 spike: `iroh-dht-experiment` stores a fixed typed enum,
  not opaque bytes, so it cannot even be bent into our provider record.)
- **No generic distributed key/value store, no provider records, no rendezvous
  for unknown peers.** iroh's own docs say how peers learn about one another is an
  application concern (QR code, tracker, gossip, DHT — your problem, not iroh's).

So iroh gets you *from an EndpointId to bytes* superbly, but not *from a store-path
to an EndpointId*. A global, permissionless Nix cache needs the latter, and no
iroh project delivers it at Nix scale — so we do not build on iroh's discovery, we
adopt libp2p's. Durable decisions:

- **libp2p-kad is the discovery layer — mandatory, robust, adopted.**
  `start_providing`/`get_providers` is exactly our store-path→providers query, and
  it is IPFS-mainnet-proven (years of sybil/eclipse/republish hardening — an
  availability property that matters for a permissionless global DHT and that iroh
  and any fresh Kademlia lack). We **use the robust existing library**; we do NOT
  hand-roll a Kademlia and do NOT run Kademlia-over-iroh (rejected as fundamental
  research). `dig-dht` is an interesting standalone-Kad reference but is
  v0.11/unproven — a comparison arm at most, never the primary dependency.
- **iroh is an OPTIONAL transport, not the architecture.** iroh-blobs whole-NAR
  transfer works today (the s6-p2p peer-served build is green) and iroh's NAT
  traversal is genuinely strong for residential peers — so iroh is kept as a
  swappable `NarTransfer`/`NarServer` backend. Whether it beats libp2p's own
  transport (request-response/stream over AutoNAT/DCUtR/relay) on real NATs is what
  the transport tournament measures; if it does not, the product collapses to pure
  libp2p. **Discovery is always libp2p-kad regardless of transport.**
- **The frozen discovery surface is our schema as an opaque value inside the
  substrate** (`ContentKey → signed ProviderRecord bytes`); the multi-transport
  `offers` in that record are exactly right now that libp2p and iroh transports
  coexist. Substrate wire churn never touches the freeze (see the irreversibility
  map).
- **Seam packaging.** The frontend stays stack-neutral (crates: `peer-fabric` seam
  ← `daemon-core` frontend ← `fabric-libp2p` / `fabric-iroh`); the serving core
  holds zero p2p types. `ProviderDirectory` is always libp2p-kad; `NarTransfer` is
  libp2p (default) or iroh (optional). A pure `daemon-libp2p` links one stack; an
  iroh-transport build additionally links iroh for the data plane only. A single
  ed25519 keypair derives both the libp2p `PeerId` and the iroh `EndpointId`
  (same-keypair, not byte-equal).
  *Note (2026-12-03, TASK-327):* the iroh backend (`fabric-iroh`, vendored iroh)
  and the iroh+libp2p composite `daemon` binary were removed as unused; the only
  shipped binary is `daemon-libp2p`. Resurrect from commit 6868d31 if the iroh
  transport arm is ever revisited. Wire-level iroh variants are unchanged (TASK-328).
- **The seam changes packaging, not the gates.** Production still requires a
  passing decentralized exact-key mechanism (TASK-126 froze the contract, TASK-103
  implements + passes it over libp2p-kad); a backend swap is never a shortcut
  around evidence.

This reconciles the earlier "Transport: iroh/iroh-blobs" and "everything in Rust,
iroh is Rust" lines: still Rust, iroh still serves and transfers the bytes, but
**content discovery is libp2p-kad** and iroh is now one backend behind the seam
rather than the substrate itself. The default is therefore **dual-stack** — an
evidence-forced flip of the original iroh-first single-stack preference, not an
aesthetic choice. (Superseded by TASK-327: with the iroh backend removed, the shipped
daemon is single-stack libp2p.)

### Execution order (libp2p-primary — reconciled 2026-08-15)

*Note (TASK-327):* the iroh backend is removed, so the iroh transport arm and the
iroh-vs-libp2p transport tournament below have nothing to measure unless iroh is
restored from commit 6868d31. The libp2p items stand.

**Reconciliation note (2026-08-15, TASK-202).** This subsection historically
read as an "Iroh-first execution order" whose gate was to "prove global Iroh
peer and decentralized content discovery before LAN." That framing is aligned
here to the libp2p-primary authority above (2026-08-12) and to what has since
shipped. The alignment is a drift-fix, not a new product call: the authority
already decided that iroh has **no content-provider routing**, so an
"Iroh global content-discovery gate" was a category error; discovery is
libp2p-kad. Concretely this note (a) re-points the decentralized-discovery
production gate at libp2p-kad, which is **proven** — TASK-126 froze the exact-key
contract and TASK-103 implements and passes it (real multi-node decentralized
test green, TASK-155 evidence), with store-supply and byte-identical transfer
also proven (TASK-158/TASK-193/TASK-194, streamed NAR TASK-157); (b) marks the
iroh-framed discovery-gate tasks (TASK-132/TASK-133/TASK-136), the iroh
node/address-discovery arm (TASK-137/TASK-138/TASK-139/TASK-89) and the iroh LAN
tasks (TASK-130/TASK-116) as **superseded for discovery** — now Low priority +
`deferred-pending-202`, retained only as optional iroh-transport reference; and
(c) **preserves iroh as an optional, measured transport backend** — the transport
tournament is deferred basics-first (owner steer: decentralized discovery and
robust connectivity first), **not dropped**. TASK-156's typed-wire work is now
landed (native Libp2p tag 2 plus rollout compatibility), resolving TASK-183's
tag/collision prerequisite; the actual composition and measurement work (TASK-163
and later tournament tasks) stays deferred-not-cancelled. (Updated owner steer 2026-08-15:
fast link-compression is pulled EARLIER — it is the value-thesis lever that brings
the peer path to near-parity, an unsigned transport field that never touches the
frozen addressed unit — see TASK-203; content-addressed variable chunking à la
casync is a separate later demo-crate spike, distinct from this transport
tournament — see TASK-215.)
The build order below is implementation risk ordering only:

1. **libp2p-kad decentralized discovery is the production gate — and it is
   proven.** On the persistent shared runtime (TASK-115), TASK-126 freezes the
   mandatory decentralized exact-key contract (NAR identity → bounded provider
   NodeIds, no central tracker) and TASK-103 implements and passes it over
   libp2p-kad `start_providing`/`get_providers`. **Discovery is libp2p-kad, never
   global iroh content discovery** — iroh has no `GET_PROVIDERS`, so proving
   "global iroh content discovery" is a category error under the authority above.
   TASK-100 and TASK-102 establish the typed content seam and the single
   publication-eligibility gate. The requester may receive operator-level
   bootstrap configuration for multiple independent DHT/routing nodes, but no peer
   address, claim, per-content locator, magnet, prior peer rendezvous state or
   equivalent test injection; endpoint bind scope alone never activates discovery
   or public participation. Unsupported or central-only discovery blocks
   production qualification rather than completing this milestone.
   TASK-134/TASK-135/TASK-101 remain optional centralized tournament comparators
   that never satisfy this gate, and TASK-96 is consumed only if TASK-126
   explicitly selects Mainline. The iroh-framed global-discovery journey/gate
   tasks (TASK-132/TASK-133/TASK-136) and the iroh node/address-discovery arm
   (TASK-137/TASK-138/TASK-139/TASK-89) are superseded for discovery (Low +
   `deferred-pending-202`); they are optional iroh-transport reference material,
   not the production discovery gate.
2. **The libp2p data plane is proven; the transport tournament is deferred
   basics-first, not dropped.** libp2p store-supply and serving
   (TASK-158/TASK-193) and byte-identical end-to-end supply (TASK-194), with
   streamed NAR transfer (TASK-157), are green — the libp2p transport works from
   cold libp2p-kad discovery through fetch. Iroh remains an **optional, measured**
   `NarTransfer`/`NarServer` backend behind the seam: whether iroh's transport
   beats libp2p's own transport (request-response/stream over AutoNAT/DCUtR/relay)
   on real NATs is exactly what the transport tournament measures, under one
   libp2p-kad discovery; if it does not, the product collapses to pure libp2p.
   Per the owner's basics-first steer, TASK-156 now lands the bounded, native
   Libp2p transport tag without activating the tournament and thereby resolves
   TASK-183's tag/collision prerequisite. The actual dual-stack composition and
   measurement work (TASK-163 and later tournament tasks) remains **deferred, not
   cancelled** — iroh stays a funded measured arm and the winner is decided by
   evidence, not here.
   The LAN component (TASK-130) and LAN BatchHoldQuery slice (TASK-116) are
   likewise deferred (Low, `deferred-pending-202`) and are no longer gated behind
   an iroh global verdict.
3. **Iroh transport reference (deferred optional-transport measurement).** When
   the tournament is scheduled, exercise the production-shaped 10+ node iroh
   harness (TASK-87), measure iroh raw and compressed from cold discovery through
   real-Nix completion (TASK-88), land authenticated HTTPS upstream support
   (TASK-22/TASK-24) and negotiated, bounded iroh raw/zstd operation (TASK-99,
   raw fallback explicit), and close the fresh-host operator journey (TASK-45).
   TASK-120 makes the operator-mode mapping authoritative and is a hard
   prerequisite for the production-shaped harness. TASK-131 may later consume
   TASK-96/TASK-120 as an optional Mainline address adapter and comparison cell;
   it neither blocks nor qualifies anything. These artifacts are an iroh
   **reference, not a default-policy verdict** (TASK-87/TASK-88 are Low +
   `deferred-pending-202`).
4. **BitTorrent grounding and implementation stay far-future**, beginning only
   after the tournament evidence freezes (TASK-117, TASK-75, TASK-118, TASK-119,
   then conditional TASK-121; Low, `deferred-pending-202`).
5. After both transport backends exist and are measured, run cross-backend
   property/fuzz rigor and the preregistered sequence: diagnostic raw Stage A
   (TASK-125), real-network development/training evidence (TASK-80), Stage-B
   training (TASK-122), training-only fitting (TASK-44), sealed-A2 validation
   (TASK-129), and one later holdout (TASK-123).

The ordering above is implementation risk ordering only. Transport registries,
policy artifacts and tournament scoring contain no implicit libp2p-first,
iroh-first, BitTorrent-first, fastest-first or cheapest-first preference: libp2p
is the primary *discovery* stack by the authority above, while which *transport*
wins is decided only by the tournament's measured evidence.

### Evidence-grounded eligibility constraints

S1 and S2 remain hard constraints, never objective terms that a fast candidate
can trade away. This contract makes the numeric safety ceilings already
implemented and reviewed in the repository hard constraints now; it does not
invent absent operator budgets. The repository product owner has accepted this
split for TASK-114: the evidence-backed numbers below govern the current
contract, while the complete operator-budget artifact remains a fail-closed
TASK-120 prerequisite. For every supported arm/profile:

- **S1:** zero accepted byte/signature/NarHash deviations. Corruption must fail
  gate 1 or Nix gate 2; one violation rejects the candidate.
- **S2:** every declared dead/slow/unavailable mechanism row completes through
  upstream fallback with the correct store path. TASK-51's provisional fetch
  safety floor is the v1 bound: **10 s dial**, **10 s body idle**, and **60 s
  total per peer attempt**. The experiment observes both the bounded abort and
  final fallback success; it does not add an unevidenced aggregate full-build
  allowance. TASK-44 may replace this provisional policy only in a new frozen
  candidate/version that is at least as safe.
- **Normal full-build latency:** the retained owner-accepted Wave-1 guard is
  paired p95 at most **1.10×** upstream. p99 is reported descriptively but is
  not a v1 decision bound: the v1 cap of 100 independent clusters cannot
  support a distribution-free two-sided 95% p99 interval (which needs at least
  367); it is `METRIC_UNUSABLE` for selection rather than silently promoted.
- **Serve resources:** TASK-72's existing admission envelope is inherited by
  every sharing profile: maximum single served NarSize **256 MiB**, maximum
  aggregate in-flight served NarSize **1 GiB**, and maximum serve duration
  **120 s**. Admission happens before bytes are produced; a decline is explicit
  and cannot be reported as a peer success.
- **Persistent content and query shape:** TASK-61's selected supply model keeps
  **0 B of a second blob/content copy at rest**; separately measured metadata,
  caches and transient allocations are not mislabeled as content. TASK-91's
  batch contract admits at most **256 named keys**, **512 dictionary offers**,
  **4 offers per positive answer** with at most one per transport kind, and a
  **64 KiB encoded-message** gate. TASK-110 extends the same semantic COUNT bound
  to the frozen single-key path — a single-key `Have` now carries at most **4
  offers with one per transport kind**, applied on encode and decode against the
  raw pre-drop offer list. This closes the single-key **KNOWN-offer
  count/enumeration vector** (622 offers naming 621 unasked content identities → at
  most one KNOWN content identity per transport kind; a legitimate known-only
  answer is **330 B, 3.75×**), consistent with the batch path's
  `deny_unknown_fields`. The unknown-**KIND** enumeration vector is narrowed
  SEPARATELY by **TASK-224**, which closes its **structural/list half**: the
  shared tolerate-drop decoder now constrains an unknown offer to a whitelisted
  minimal shape (the `transport` tag plus at most one scalar string locator) and
  **REJECTS** any unknown offer whose body could name a *list* of identities (an
  array, a nested object, more than one scalar field, or a non-string tag), on the
  claim path and both hold-response paths. This is **not literal closure** of
  no-enumeration: a single opaque scalar of identity-shaped **text** can still ride
  in an accepted unknown offer through three channels — the transport **tag**
  itself (`{"transport":"blake3:…"}`), an extra **field name**
  (`{"transport":"future","blake3:…":"x"}`), and the string **value**
  (`{"transport":"future","loc":"blake3:a,blake3:b,…"}`). Each is accepted-then-
  dropped, and one accepted unasked identity is already a `claim.rs:332` defect, so
  the invariant is discharged at the *schema* level (a list is inexpressible) but
  not literally. This **TEXT residual is owned by TASK-227** — *not* TASK-223: a
  byte cap bounds volume, it does not eliminate identity naming. Per orchestrator
  arbitration this is a **format-cleanliness** gap by the repo's own rule, not an
  honest-peer-holdings leak (a hostile responder naming fake identities reveals
  nothing about any honest peer), hence Low urgency; literal closure is possible at
  a forward-compat cost (it is the arbitrary-string *contract*, not the frozen
  golden, that admits it). A plausible future *single-locator* transport still
  decodes inertly, but a future *multi-field* transport is now a hard decode error
  (a disclosed forward-compat cost). Separately, **TASK-223** adds a per-offer
  serialized-byte cap (`MAX_OFFER_WIRE_BYTES` = **2 KiB**, on every offer on the claim
  and both hold-response paths) that bounds the **DECODED offer CONTENT** a single-key
  `Have` can carry to at most `MAX_OFFERS_PER_ANSWER × 2 KiB` (≤ 8 KiB) — a fixed
  structural invariant independent of the frame — with a ~2016 B single-locator
  payload budget (2 KiB minus the ~32 B JSON wrapper), generous over every plausible
  locator (iroh ticket ~400 B, multiaddr ~150 B, typical URL ≤ ~512 B; a maximum-length
  ~2048 B URL would **not** fit and is not claimed to). This is **not** a
  wire-amplification closure: raw-JSON whitespace/escape padding normalizes away under
  the compact cap and is threat-equivalent (unknown bodies are never re-emitted), so
  the raw **wire** stays frame-bounded at ~**744×** — within the frame-bounded /
  cost-a-retry guarantee and tracked as **TASK-244**. The cap's value is what makes the
  future binary codec (where whitespace vanishes) actually per-offer-bounded; loosening
  it for a future large-locator transport is a coordinated network-wide rollout (an
  over-cap offer hard-rejects the whole response and the resolver skips that peer — no
  per-exchange self-heal). The single-key hold-query cell is supported for training on
  the same terms as the batch path.
- **Privacy:** `upstream_only` emits zero P2P publication/query/serve records;
  `consume_only` emits zero publication and serve records and reports each
  opted-in lookup recipient/exposure; `lan_share` emits zero packets/records to
  public tracker, DNS discovery, relay, DHT or Mainline infrastructure;
  `public_share` publishes zero unsigned/private-path records and uses only the
  explicitly preflighted dependencies. Any inventory-listing response or
  unrecorded recipient rejects the candidate.

TASK-42's measured 110 MiB raw-Iroh calibration cell -- holder VmHWM
**236.7 MiB**, requester VmHWM **135.9 MiB**, peers-off daemon VmHWM
**10.7 MiB**, per-peer allocated state **4096 B**, and **10--11 fds** -- is an
instrument/testbed drift reference, not a universal ceiling. A candidate is not
rejected merely for exceeding a calibration observation.

Unresolved safety surfaces are fail-closed prerequisites for Stage-B
training, not values this document may guess:

- TASK-104 must freeze bounded responder work for a 256-key batch.
- TASK-106 must freeze a total discovery deadline and concurrency bound rather
  than relying on a per-probe timeout.
- TASK-110 **(mechanism landed)** bounded the single-key offer COUNT with the same
  one-offer-per-transport-kind semantic rule as the batch path, closing the
  KNOWN-offer count/enumeration vector (legitimate answer 330 B, 3.75×).
  **TASK-224 (landed)** closes the **structural/list half** of the second vector —
  enumeration via the opaque unknown-**KIND** slot — by narrowing the shared
  tolerate-drop decoder to a whitelisted minimal shape (string tag + at most one
  scalar string locator) and rejecting any unknown offer that could name a *list*
  of identities (array/nested/multi-field/non-string-tag), on the claim path and
  both hold-response paths, with forward-compat for a single-locator transport
  preserved (a multi-field future transport is a disclosed hard-reject). The
  no-enumeration invariant is therefore discharged **at the schema level** for both
  paths (a list of identities is inexpressible), but **not literally**: a single
  identity-shaped **string** can still ride via the tag, an extra field name, or
  the value. That **TEXT residual is owned by TASK-227** — distinct from **TASK-223
  (landed)**, whose per-offer 2 KiB serialized-byte cap bounds the DECODED offer
  CONTENT (≤ 4 × 2 KiB), not the raw wire (whitespace/escape padding keeps the wire
  frame-bounded at ~744×, tracked as **TASK-244**): a byte cap does not eliminate
  identity naming, since one accepted unasked identity is already the defect
  regardless of its length. Per
  orchestrator arbitration the TEXT residual is format-cleanliness (a hostile
  responder naming fake identities is not an honest-peer-holdings leak), hence Low
  urgency but a real defect to own; literal closure is possible at a forward-compat
  cost.
- TASK-120 must freeze a hashed, typed, **complete and owner-reviewed** budget
  artifact for every profile with numeric upload bytes/rate, concurrent serves,
  transient RAM, metadata/disk, fd, discovery work/traffic/deadline and
  announcement bounds. It may tighten or recalibrate the inherited values
  above before any public-network trial.

A missing TASK-120 artifact prevents Stage-B training from starting with
`PROFILE_BUDGET_ARTIFACT_MISSING`. A missing observation or an unknown/exceeded
mandatory value after freeze yields `METRIC_UNUSABLE` (or an explicit
unsupported cell where the mechanism cannot run), never zero or “unbounded.”
Once TASK-104/106/110/120 are frozen, their hashes and values are experiment
inputs; changing one after training starts creates a new experiment version.
The only historical owner-accepted performance thresholds reused here are p95
**1.10×** and the **20 percentage point** egress bite. The profile comparison
margins below are TASK-114 preregistration choices, not claims about production
defaults.

### Exactly one primary rule per operator profile

Every rule uses the paired, familywise-95% procedure in TESTING.md: the three
selectable profiles each receive a Bonferroni-adjusted 98.333% interval, with
the worst mandatory stratum computed inside every resample. “Beats” means the
whole interval strictly clears the stated comparison margin; an interval
touching it is a tie and retains the comparator. Eligibility thresholds stated
as “at least” include equality. All hard constraints above are checked first.
Unsupported cells are never imputed, and no acceptable candidate is a valid
outcome.

No training-selected comparator is named during calibration. Before the first
calibration cluster, TASK-128 freezes the closed causal-trace schema, replay
interpreter and complete planning-contrast catalog. Each selectable profile has
at most 16 fully specified selector artifacts and the complete capable
best-static set of at most four base arms, hence at most 64 exact contrasts per
profile and 192 total. Selector families, parameter ranges and fields filled
from training are forbidden: every threshold and fallback order is already in
one hashed artifact. A dynamic artifact may consume pre-execution context and
only its own label-local observations available by the decision timestamp; it
cannot read future, other-label or post-hoc outcome fields. Four fixed-class
training replay-versus-live parity rows per dynamic artifact are predeclared,
with two independently fresh live executions on each row: A1 live is checked
only against A1 replay and A2 live only against A2 replay. Failure makes every
catalog contrast containing that artifact ineligible without changing the
catalog. The worst case is `3*16*4*2 = 384` parity live slots; with 23,680 base
Stage-B label slots the total ceiling is 24,064.

The same catalog hashes an exact integer/expression-encoded planning-injection
table before calibration. Power alternatives are consume benefit `0.075`,
egress cut `0.30`, LAN log benefit `1.5*(-log(0.95))`, public relative log
relief `1.5*log(1.10)`, public absolute log relief `log(1.10)`, and latency
guard `0` (no regression). Their null boundaries remain respectively `0.05`,
`0.20`, `-log(0.95)`, `log(1.10)`, `0`, and `log(1.10)`; every A/A power
alternative is zero with both predeclared `+/-m_aa` boundary injections. A
single linked-coordinate solver shifts fraction/byte, latency-ratio and relief
numerator/upload coordinates without splitting shared views. It never clips or
retries: inability to materialize a finite physical target makes only that
contrast ineligible.

Every supported Stage-B base arm runs indistinguishable A1/A2 labels from the
first calibration cluster through extension and the fixed holdout. TASK-122
plans every catalog contrast jointly across all four strata at authoritative
N=100, using the final 10,000-draw selector-derived candidate-versus-comparator
procedure. Planning centers away observed direction and exposes to TASK-44 only
the immutable contrast eligibility mask, global N and hashes: no raw A2,
residual, per-label effect or uncentered statistic crosses that boundary.
TASK-44 uses canonical A1 only to choose the deterministic best-static arm and
one already-enumerated artifact whose exact matching contrast is eligible. It
cannot synthesize a threshold or swap to a comparator whose contrast happened
to pass. With no eligible match the profile has no candidate. After candidate
and comparator hashes freeze, the separate TASK-129 reader replays the same
selector independently on A2 for validation and sends only its hashed
validated/no-go artifact to the TASK-123 freeze input. TASK-44 receives no A2
feedback and cannot nominate a runner-up; failure means no candidate for that
experiment version. Unsupported arms remain explicit and have no fabricated
clone metric. Every p95-dependent rule, guard or A/A below requires exactly 100
valid independent clusters per opportunity stratum and an exact planning pass
at N=100; p99 stays descriptive.

Each selectable profile always produces one hashed validation-slot artifact.
A present candidate uses `validated` or `validation_no_go` and binds its
candidate/comparator hashes. A training no-candidate result instead uses
`status=no_candidate`, explicit absent candidate/comparator references and
`a2_validation_status=not_applicable`; hash fields are forbidden rather than
fabricated. TASK-123 requires hashes only for present references and executes
only validated slots. No-go/no-candidate slots remain witnessed, are not
reassigned, and do not narrow the three-profile multiplicity family.

| Operator profile | One primary decision rule and margin |
|---|---|
| `upstream_only` | This is the fixed comparator, not a fitted P2P candidate. Its sole scalar validity rule is paired upstream A/A full-build p95 agreement within **5%**; outside that margin the profile metric is `METRIC_UNUSABLE`, not a P2P win. Provider upload is 0 B and upstream payload egress defines fraction 1.0. |
| `consume_only` | Minimize requester **upstream cache payload bytes (compressed-wire)**. A nominee displaces the training-selected best-static comparator only when its adjusted lower bound clears an absolute **5 percentage-point** reduction, and its lower bound against upstream-only must be at least **20 percentage points**. Local provider upload remains exactly 0 B; latency and privacy remain hard constraints. |
| `lan_share` | Minimize **p95 full-real-Nix build latency**. A nominee displaces best-static only when its adjusted lower bound clears a **5%** reduction. It is eligible only if its lower bound on upstream compressed-wire payload-egress reduction is at least **20 percentage points** and provider upload stays under its frozen TASK-120 profile budget. |
| `public_share` | Maximize **cache-relief efficiency** = `avoided_upstream_payload_bytes_compressed_wire / provider_upload_bytes_compressed_wire`, computed only from separately reported source fields. A nominee's adjusted lower bound must clear a **10%** improvement over best-static and its lower adjusted efficiency bound must be at least **1.00**; its lower egress-reduction bound must also reach **20 percentage points**, and it must satisfy latency/privacy/resource constraints. Zero peer delivery is ineligible, never an infinite score. |

These rules intentionally differ by operator context. The old “<20% and >10%
kills the whole P2P thesis” statement is therefore superseded: 20 percentage
points remains an eligibility bite for sharing/consuming profiles, while latency,
upload, privacy and resources can independently reject a profile. A LAN win does
not license public publication; a public loss does not erase a consume-only win.

### Decision ownership, artifacts and version changes

- The **repository product owner** retains authority to accept production
  profile intent, defaults and budgets. TASK-114 freezes the experimental
  contract and generator version without claiming that its new technical
  margins are production-approved. TASK-120 freezes the reviewed numeric
  profile-budget artifact before Stage-B training. No role may change either by
  editing a result artifact.
- TASK-88 owns the Iroh-only reference. TASK-117 owns BitTorrent identity and
  representation feasibility. TASK-125 owns diagnostic Stage A. Before
  calibration, TASK-128 owns and freezes the generic causal-trace schema, replay
  interpreter and complete exact selector/comparator contrast plus numeric
  injection catalog; it may not tune them from training. TASK-122 owns
  execution, exclusions, fixed-class replay parity and centered joint planning
  for Stage-B **training only**. It releases only the immutable eligibility
  mask/global N/hashes before selection and seals raw A2 and every directional
  value outside the TASK-44 fitting surface.
  TASK-44 owns deterministic A1-only selection: the best-static comparator and
  at most one exact eligible catalog artifact per profile. It may not create a
  parameter, substitute a comparator, receive A2 feedback or alter a selector
  after A2 validation. TASK-129 owns the post-freeze A2 reader and sends exactly
  one hashed validated/validation-no-go/no-candidate slot per selectable profile
  directly to TASK-123 without returning feedback to TASK-44. TASK-123 owns the
  freeze/execution/verdict protocol with the independent entropy witnesses
  required by TESTING.md.
- TASK-123 may begin only with frozen hashes for code, experiment contract,
  training manifest/results, causal-trace/replay interpreter, complete contrast
  catalog, centered planning artifact and eligibility mask, fixed-class parity
  results and exactly one hashed validated/validation-no-go/no-candidate slot
  artifact per selectable profile. Candidate/comparator hashes are required
  only for a present reference and forbidden for an explicit absent/not-applicable
  reference. It generates the hitherto nonexistent holdout material and runs
  each validated candidate unchanged; an absent/no-go profile stays
  no-candidate. TASK-124 alone plans a production default/rollout from the
  verdict.
- The first accepted Stage-B training run freezes
  `nix-p2p-tournament-v1`. Any later change to an objective, margin, hard
  constraint, scenario generator/distribution, or profile semantics creates a
  **new experiment version**, restarts training/fitting, and requires a fresh
  never-before-generated holdout. The old artifact and failed/no-go verdict stay
  recorded. Implementation/interpreter changes after their freeze likewise
  require new hashes and new evidence; holdout-driven tuning is forbidden.
