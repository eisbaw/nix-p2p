# Capability status

The detailed inventory of what nix-p2p does and does not do today. The README keeps
a one-screen summary; this is the long form, moved here so the README stays a pitch.

Verify claims here against the gates in `TESTING.md` — where this document and the
code disagree, the code wins and this document is the defect.

## Summary

The decentralized path works end to end across containers and VMs: kad discovery, address
resolution with nothing injected, Bao-authenticated transfer, byte-identical delivery to a
real `nix build`, multi-provider fail-over, and a clean upstream fallback on a miss.

**Works today**

- **Decentralized discovery** — libp2p-kad `get_providers`; nothing injected; no holdings enumeration on the DHT, by construction.
- **Hash-verified peer transfer** — raw `RawNarV1` NAR, BLAKE3/bao-checked on arrival, then Nix's own signature + NarHash check.
- **Streaming serve** — the shipped libp2p `/nar` path streams peer bytes straight to Nix with no whole-NAR RAM collector; each chunk is Bao-verified before it leaves the node, and a mid-transfer peer failure still yields a correct build via Nix's fallback to another substituter (proven against a real Nix client).
- **Transparent substituter** — additive, with the configured client fallback policy and cache.nixos.org as a second cache; serves by regenerating NARs from `/nix/store` on demand, nothing held at rest.
- **Zero-config org/LAN same-pin sharing** — mDNS bootstrap, cross-host serving, and a LAN↔public isolation guarantee.
- **LAN pool decisions without a round trip** — `lan-share` peers push each other what they hold (`/lan-holdings/3`, accepting `/lan-holdings/2` legacy peers, with a `store_quiet` bit so absent paths delegate straight to Nix's upstream substituter from RAM), measure each other's bandwidth, and pick peer or upstream per NAR; a frozen peer stops being a candidate within about a second of missed pings. Plain key-less `lan-share` peers also push store holdings and offload compressed public NARs.
- **Sharing profiles** — the `upstream-only` default gives nothing away; `consume-only` / `lan-share` / `public-share` / `router` opt in; a profile that contradicts a flag fails closed at startup.
- **Durable seeding** — a node advertising a path stays discoverable across the record TTL (periodic re-sign), not just for the first hour.
- **Opt-in internet bootstrap** — a Mainline (BitTorrent DHT) rendezvous, strictly client, membership-only, refused under `lan-share`.
- **Robustness** — multi-provider fail-over; replay/rollback-rejecting signed provider records; restart-durable identity + anti-rollback sequence floor; a supply-integrity floor that re-verifies a path's NarHash before advertising it.
- **Packaging** — a NixOS module and NixOS VM tests.

**In progress**

- **Streaming measurement oracles** — the shipped `/nar` path already streams (see *Works today*); what remains is the biting client-TTFB and backpressure / RSS-slope proofs. The functionality landed; this tightens its test coverage.
- **Real public network** — NAT hole-punching / relay for residential peers, proven only on containerized NAT so far.
- **Operator-contract hardening** — the last resource-control acceptance criteria.

**Not yet / out of scope**

- **A public internet swarm at scale** — real residential uplinks and a real-cache deployment are unproven.
- **Proactive whole-store publication** — there is no inventory broadcast beyond a `lan-share` pool's holdings list. Opt-in custom sharing resolves a named local path on demand, including outputs built after daemon startup; static provisions and announce-after-fetch remain available.
- **Authenticated private pools** — LAN custom signing adds an explicit metadata authority, not pool membership or a confidentiality boundary against other LAN peers.
- **A compressed-NAR cache** (compress once, serve many) — the lever that would push peer transport bytes below on-the-fly zstd-3, toward the CDN's ratio; measured-but-deferred.
- **A settled public-WAN speed thesis** — on a local LAN (`lan-share`), speed is measured and gated on real NixOS VM closures (`mpv`, 182 paths: 48–59% of direct with a full peer, 99–102% with no/frozen peer). The transport-**bytes** half is measured (peers supplement at near-parity; see [Does this help?](overview.md#does-this-help)); **public-WAN** speed still needs nix's *parallel* CDN throughput and stays caveated.

The full inventory follows.

## What works

**Decentralized content discovery.** A node announces a signed provider record under a
NarHash-derived key; another node resolves "who has this NAR?" through the libp2p-kad
DHT with no injected answer. The *found / miss / unavailable* outcomes are distinct,
and on the public DHT there is no "list my holdings" call at all — no enumeration, by
construction. The one exception is the LAN-confined lan-share pool, whose members push
each other the fingerprints of what they can serve (TASK-335, docs/lan-holdings.md).

**Decentralized address discovery — nothing injected.** A discovered provider's dial
address is resolved through libp2p-kad peer-routing; the shipped path is never handed
the address. Proven *load-bearing* on isolated container network namespaces: break only
the address resolution while the provider stays alive and reachable, and the fetch
correctly falls back to upstream — so a peer-served result genuinely required the
decentralized resolution.

**End-to-end across real containers.** Separate daemon containers — a bootstrap kad
router that holds no content, a serving provider, and a consumer told only the
bootstrap — let the consumer discover the provider via kad, resolve its address, fetch,
verify, and serve a byte-identical NAR to a real `nix build`: zero upstream NAR egress
on a hit, a clean upstream fallback on a miss.

**Opt-in LAN custom builds.** `daemon-libp2p` can resolve a requested store hash
locally, sign its Nix metadata with an explicitly configured LAN key, and supply
the output through the existing peer transfer. This includes builds completed
after daemon startup and absent from public caches. Producers must enable custom
sharing; consumers explicitly configure trust. Nix still verifies signatures and
content. Trusting a LAN key alone does not enable re-sharing fetched custom
outputs. Beyond the pool's LAN-confined holdings list there is no inventory broadcast,
and there is no public publication.
See [configuration and trust boundaries](lan-custom-builds.md) and the
`libp2p-lan-custom-build` multi-store regression in `TESTING.md`.

**Peer transfer, BLAKE3/bao-verified on arrival.** Bao-authenticated libp2p raw
substreams run over the same swarm as discovery. Only `/nar/4` is registered: an
older-protocol peer is an availability failure, never a downgrade. A corrupt peer fails
gate 1 and a dead peer falls back to the next holder or the upstream.

**The backend is the binary.** The serving core is a stack-neutral crate; the binary
(`daemon-libp2p`, the only one) links only libp2p, guaranteed by a crate-graph guard
(`daemon-libp2p/tests/no_iroh_closure_guard.rs`) that walks the normal-edge `cargo tree`
and asserts no iroh crate appears, with an explicit non-vacuity check. The choice of
backend is a compile-time fact, not a runtime flag, so tests can never conflate the two
stacks.

**Multi-provider robustness.** Several holders per NAR with fail-over to the next when
one is dead; at least 3 independent bootstrap nodes with resolution surviving the loss
of any one; signed provider records with monotonic-sequence replay/rollback rejection
and signed-withdrawal tombstones; and a bounded provider index an attacker cannot grow
without limit by announcing arbitrary keys. The bounded fan-out selection is salted per
query, so a PeerId-grinding attacker cannot permanently evict a chosen key's legitimate
provider — an out-competed lookup self-heals on retry (a bounded probabilistic
degradation, never permanent denial; integrity is untouched throughout).

**A transparent substituter proxy.** `nix-cache-info` semantics, a persistent narinfo
disk cache on by default, the NAR correlation catalog, correct serving of a raw NAR
under a compressed upstream narinfo (the hit is rewritten to match the bytes it
serves), multi-daemon chains, the additive-invariant crash behaviour (daemon dead or
killed mid-transfer, `nix build` still succeeds via fallback, the store never
corrupted), a NixOS module and VM test.

**A supply-integrity floor.** Before a node will advertise that it holds a NAR it
verifies that `sha256(nix-store --dump <path>)` equals the signed NarHash — at the index
and again at the shipped announce site — so a mis-registered path is quarantined rather
than announced as a false claim; and produced bytes are BLAKE3-rechecked against the
announced content before they leave the node.

**Fronts the real cache.nixos.org over verified TLS.** The daemon speaks HTTPS to the
upstream cache with full certificate-chain and hostname verification and no skip-verify
path in a production build; the test fixture fronts it too, over a deliberately disjoint
TLS stack so the product and the fixture stay independent witnesses of wire behaviour.

**Regenerate-on-demand supply from a live `/nix/store`.** The shipped provider (with
`--libp2p-provide-store`) serves an announced store path by regenerating its raw NAR
from `/nix/store` on demand — a supervised, cancellation-safe process group
(`proc-supervisor`), nothing held at rest, no enumeration — and the announce is gated by
the supply-integrity floor above. A dump that writes past its declared size has its whole
process group killed where the overrun is seen; the bytes up to the limit are still
delivered, so the consumer sees a size failure, not a hang. Production runs off the swarm
poll loop, so a large serve never stalls discovery.

**Scope limit — coverage depends on the profile.** Outside a lan-share pool with custom
builds on, `--libp2p-provide-store` takes one `narhash=storepath` pair per occurrence,
with the operator supplying the pre-computed NarHash, and `--libp2p-announce-after-fetch`
covers only paths fetched through the daemon. Nothing there enumerates or
eligibility-checks an existing `/nix/store`, so a freshly installed public node
contributes nothing until paths are named or re-fetched. This is PRD risk 4 (supply lags
demand) in its most acute form. A `lan-share` node with `--lan-share-custom-builds` is the
exception: it keeps an index of its store, signs, verifies and announces every path that
appears while it runs, admits older paths on demand, and lists its servable set to LAN
peers (bounded by `--libp2p-announce-budget`, at most 4096 paths; see
[lan-holdings.md](lan-holdings.md)).

**Bao-authenticated bounded transfer pipeline.** `/nar/4` declares exact RawNarV1 size,
then carries full-range Bao proofs for fixed 64-KiB leaves with raw or independently
bounded per-leaf zstd. A fetcher exposes a leaf only after authenticating it against the
requested BLAKE3; COMPLETE plus a clean FIN gates final completion. Process supply
regenerates twice — ephemeral outboard/root verification, then authenticated delivery —
without a whole-NAR serve buffer. This does not claim lower absolute TTFB: proof
preparation remains and process serves perform a second dump.

**End-to-end streaming on the shipped serve path.** The shipped daemon-libp2p `/nar`
path streams verified leaves straight into the HTTP body as they authenticate — the
in-RAM whole-NAR collector is gone (`daemon-core/src/peer_source.rs` `NarStreamBody`
over `fabric-libp2p`'s `open_nar_response_stream` / `NarTransfer::fetch_stream`), so a
consumer serving a peer-fetched NAR to a real `nix build` never buffers the whole NAR
at the seam. Every byte is Bao-verified before it is emitted, and an absolute transfer
deadline bounds a slow-loris peer against the already-committed response. A committed-head
mid-body abort forwards a terminal body error, so Nix sees a truncated NAR under its
already-committed `200` and retries the next substituter — the additive invariant proven
deterministically against a real Nix client (`nix-midbody-abort-retry`, with a bite). The
*biting measurement* oracles for it
(client-observed TTFB, backpressure RSS ceiling, RSS-slope across sizes) are deferred
hardening — see "What does not work yet".

**Leech / consume-only mode (`--libp2p-leech`).** An affirmative opt-out for anyone who
cannot or will not contribute uplink: a leech still fetches from peers, but its fabric
is wrapped in a transport-agnostic `LeechFabric` that masks the *serve* and *announce*
axes at the capability seam, so peers can obtain nothing from it — verified from the
peer side, not self-reported. It is honest about its limits: a leech hides what it
serves and announces, not what it *looks up* (it still sends discovery queries), and it
refuses fail-fast to be combined with any give-side provider flag.

**An operator contract — one setting governs what a node gives.** A node's role is a
single sharing profile (upstream-only, consume-only, LAN-share, public-share, or
router), and its runtime behaviour derives from that contract: whether it serves,
whether it announces, its DHT mode, and its relay use are computed from the profile,
not wired from ad-hoc booleans — and a profile that disagrees with an explicit flag
fails closed at startup. The fresh-install default is upstream-only. Consume-only and
router both ride the same capability-seam `LeechFabric` mask, so the give-side is masked
by construction, verified peer-side. A live, loopback-only, off-by-default `--status` /
`--metrics` surface reports the node's real state — bootstrap health, holder counts, the
announce and responder-derivation budgets — with every identifier privacy-redacted by
default.

**Restart-durable state, gated on a state dir.** With `--libp2p-state-dir <dir>` the
daemon runs in durable mode: the directory is the single anchor for both the node's
identity (a state-dir-only restart returns as the same NodeId, so it can still supersede
and withdraw its own records) and its sequence floor — it reloads the anti-rollback
floor on restart and allocates provider-record sequences durably, persisting the
sequence fail-closed before publishing (save-before-publish, parent-dir fsynced).
Without the flag a node is session-scoped by choice (fresh identity, re-earned floor)
and providers say so loudly.

**Zero-config org/LAN same-pin sharing.** `--profile lan-share` makes the node a same-pin
LAN pool member with no further config: it auto-enables LAN mDNS (default-on under this
profile only), so same-pin peers discover each other by multicast with no bootstrap; it
serves cross-host on a private-LAN listen (loopback/link-local/RFC1918/ULA admitted by a
positive-grammar guard; global/wildcard/DNS/relay refused before bind), proven across
separate container network namespaces — a peer fetches a byte-identical NAR from a bare
`lan-share` node with zero upstream egress; and its supply is additive: static seeds
(`--libp2p-seed-nar`), named store paths (`--libp2p-provide-store`), and
announce-after-fetch coexist under one node with an honest served-set report. The static
seed leg's provider records are periodically RE-SIGNED (a background task at half the record
TTL) so a box left seeding stays discoverable for its seeded NarHashes indefinitely — a
continuously-running seed does not go dark one signed-TTL after boot (kad's native republish
re-provides the same bytes but cannot extend the signed expiry). Each re-sign supersedes at
the next monotonic sequence through the same anti-rollback + save-before-publish path, never a
rollback or tombstone; `--libp2p-record-ttl-secs` sets the TTL (default 1h). Whenever mDNS is
active the host multicasts its presence, NodeId, and listen multiaddrs to the LAN — a disclosed
presence exposure; opt out with `--libp2p-no-mdns`.

**LAN pool: holdings, liveness, peer or upstream per NAR.** Inside a `lan-share` pool
(LAN-confined connections only) nodes push each other the fingerprints of what they can
serve over `/nix-p2p/<scope>/lan-holdings/2`, with a bit that marks a path custom (no
upstream signature). So "which LAN peer holds X?" is a memory lookup, not a round trip.
Every LAN peer is pinged each second; a peer that misses two pings in a row is down
(dropped from kad, dials to it refused for 30 s), and one whose last answer is overdue is
no candidate. Each node pulls 1 MB from every LAN peer every 60 s
(`/nix-p2p/<scope>/lan-bandwidth/1`) so bandwidth is known before the first narinfo. A
public path goes to the upstream only when every holder is known slower for that NAR; a
custom path is never asked of the upstream first, and with `--lan-min-peer-bandwidth` it is
answered 404 (Nix builds it) when every holder is below the minimum. With
`--libp2p-state-dir` the upstream estimate and compression ratio survive restarts in
`<state>/link-memory`. The narinfo race is logged as `NARINFO-RACE` (a `debug` event,
target `narinfo_race`). Details and known gaps: [lan-holdings.md](lan-holdings.md).

**Opt-in internet bootstrap via Mainline rendezvous.** mDNS only reaches the LAN, and the kad DHT
cannot self-bootstrap across the internet (there are no default nodes). `--libp2p-mainline-rendezvous`
(default OFF) fills that gap with zero infrastructure we own: the node joins the BitTorrent Mainline
DHT strictly as a **client** (never promoted to a serving node — enforced by a vendored `mainline`
patch that disables stock v8's adaptive promotion; see `vendor/mainline/README.md`), announces its membership under one
hardcoded well-known infohash, and `get_peers`-es that infohash to learn peer *addresses* it dials
into the libp2p swarm. Content discovery stays kad-exclusive — no infohash is derived from any Nix
content hash. The privacy cost is disclosed at startup and is load-bearing: anyone who knows the
public infohash can enumerate node **membership** (which IPs speak nix-p2p), **not** content
holdings. Because joining Mainline would bridge a private pool onto the public swarm, it is **refused
under `lan-share`** (and `upstream-only`) and permitted only for `consume-only` / `public-share` /
`router`. It has no default bootstrap (we never contact `router.bittorrent.com`), so it requires at
least one `--libp2p-mainline-bootstrap <host:port>`, and its announce/lookup traffic is bounded (a
short *bounded* cold-start burst so a fresh node converges quickly, then a gentle steady re-announce
cadence; each lookup is deadline- and count-bounded) so it is not abusive to the shared DHT.
Its central limit — the reason it is a *rendezvous*, not a reachability solution: the address it
announces is a node's public source IP plus its libp2p listen *port*, and that port carries no NAT
mapping (the DHT and the libp2p transport use different UDP/TCP sockets). For a peer behind home NAT
the announced address is therefore **undialable** from outside, so enabling `--libp2p-mainline-rendezvous`
as a **provider** on a NAT'd connection makes the node *discoverable but unreachable* — it is a usable
provider bootstrap only for a node with a genuinely reachable (public or port-forwarded) libp2p listen.
Reaching NAT'd members needs the hole-punch/relay work below, which Mainline rendezvous does not provide.

## What does not work yet

**A public network.** Cross-host serving now works on a *local* network — a bare
`lan-share` node serves same-pin peers over a private-LAN listen, proven across separate
container network namespaces. But NAT hole-punching and relay for residential peers are
proven only on containerized NAT, and running against the real cache.nixos.org over the
public internet is future work. This is also why Mainline rendezvous (above) cannot yet make a
home-NAT provider reachable: it can advertise membership, but the announced libp2p address has no
NAT mapping, so a residential provider stays undialable until that hole-punch/relay path lands.

**Deeper LAN↔public isolation bites.** A no-allowlist `lan-share` node is confined by an
egress dial veto, per-connection serve provenance, and a distinct `lan-share.v1` protocol
scope with identify rejection (PRD risk #13), and the `libp2p-lan-share-isolation-bridge`
e2e proves a dual-homed bridge cannot relay its records or content. The dial veto and the
identify rejection are proven by unit tests only; still missing are system-level bites for
them and a system RED that needs several mitigations reverted together. Out of scope by design: an operator who deliberately
bridges the pool on the same scope.

**The value thesis — BYTES measured (near-parity supplement); SPEED still caveated.**
TASK-298 (`docs/task-282-value-thesis.md`) resolved the honest UNPROVEN left by TASK-282
AC#3. It measured the peer's **actual** `/nar/4` `response_protocol_bytes` (per-leaf zstd-3
+ Bao proof) for **three identical real `cache.nixos.org` paths** served over a real
three-node KVM LAN link, and joined them to the real cache's `.nar.zst` download by store
hash. Result: the peer moves **1.02×–1.15×** the CDN's compressed bytes (aggregate ~1.02×)
— comparable to slightly more, **never fewer** — so peers **supplement** (locality, offload,
CDN-independence), they do **not** beat the CDN on transport bytes (`verdict.json`
`peer_vs_cdn_transport.measured = true`, `SUPPLEMENT_NOT_FEWER_BYTES`). The byte count is a
deterministic function of content (an independent host re-encode matched the VM to ~0.15%), so
this is link-independent; the hermetic-LAN limit bears only on the wall clocks. cache.nixos.org
now serves **zstd** (not xz) for this nixpkgs generation. **Still open:** the *speed* half —
it must be measured against nix's **parallel** CDN download path, not a single-stream sample
(a single-stream ~16 Mbps baseline flatters peers); until then no peer-vs-CDN speed sign is
made. Byte-identity across a real NAT relay circuit stays deep-gated by `nixos/nat-vm-test.nix`.

**Streaming measurement oracles and the second backend.** The shipped serve path now
streams end to end — the final O(N) `Vec` collector is gone (see "What works") — but the
*biting* measurement oracles that would prove its streaming properties are deferred to
TASK-301: a client-observed TTFB bound, a backpressure RSS ceiling under a slow reader,
and an RSS-slope-across-sizes check. The test `FakeFabric` adapter still uses the
buffering default seam. The AC#4 cold-start chunked-framing path (unreachable through the shipped router)
is also untested. Hedged/prefetch fetches and deeper eclipse/sybil bounds also remain.

**Record-lifecycle hardening.** The durable floor still needs a fail-closed eviction
bound, consumer-side TTL-cap enforcement, a durable-reload sweep/cap, a shared-state-dir
advisory lock, save-before-publish for withdrawals, and per-line persistence integrity.
The floor's own I/O now fails closed in durable mode (an unreadable floor file, or a persist
that repeatedly fails, disables admission rather than silently degrading to a fresh floor;
per-line skip of a malformed line stays — that costs one slot, not the whole floor).

**Swarm-level profiling.** `just bench-criterion` / `bench-hyperfine` / `profile-cpu` / `profile-ram` cover the claim
wire codec only, and `just profile` runs only `--discovery-only`: its swarm, speedup and
size arms ran on the removed iroh topology and are not ported to libp2p yet
(`docs/profiling.md`).

**A LAN pool that is reliably faster than direct.** `just vm-tournament` times real
closures through nix-p2p against direct fetching in KVM. On a 1 ms LAN with the peer
holding the whole graphviz closure, a cold realise took about 59% of direct; with no peer
holdings the lan-share daemon costs 108-120% of direct, and over 20 ms and 100 ms LANs the
nix-p2p arms were slower than direct (medians of 3 on one loaded host,
`evidence/task-341/RESULTS.md`). `just lan-overhead` fails when a lan-share arm is slower
than direct beyond the run's noise floor; it has both passed and failed on the same code.
