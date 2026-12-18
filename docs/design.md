# Design: how nix-p2p works

Architecture, discovery, serving and the trust model. Moved verbatim from the README; the durable design record is [PRD.md](../PRD.md), the seam design [peer-fabric-seam.md](peer-fabric-seam.md).

## How it works

![nix-p2p architecture: the three seams, the libp2p backend behind the PeerFabric seam, the trust boundary, and the crate topology](../figures/fig-arch-5-peer-fabric.svg)

**Three seams.** Serving sits behind `NarinfoSource` (narinfo lookup) and `NarSource`
(resolve a signed NarHash to a verified byte stream). All P2P sits behind the
intention-level `PeerFabric` seam — *find providers · announce · locate · fetch · serve
· hold-query · LAN* — so the serving core holds **zero** p2p types.

**The backend is the binary,** not a runtime flag: `daemon-libp2p` links libp2p and
nothing of iroh, enforced by a crate-graph guard that walks `cargo tree` and bites if an
iroh crate ever appears.

**Discovery is libp2p-kad.** iroh is a strong *connectivity* substrate ("dial an
`EndpointId`, get authenticated QUIC bytes") but has no content-provider routing — it
answers "*where is this node?*", never "*who has hash X?*". So discovery uses
libp2p-kad's `get_providers`, adopted from a mainnet-proven library rather than
hand-rolled. (An iroh backend existed and was removed as unused; it is recoverable
from git commit 6868d31.) Kad keeps a provider index (`get_providers`) and, per provider,
a signed record in its value store (`get_record`).

**Bootstrapping the first peer.** A DHT can't start from nothing. On a **LAN** this is
zero-config: mDNS finds neighbours by multicast and hands their addresses to the kad
bootstrap path — never to content discovery (on by default only under `lan-share`, with the
presence disclosure described under Quick start above). Across the **internet**, the
zero-infrastructure entry point is an opt-in rendezvous over the BitTorrent Mainline DHT
(`--libp2p-mainline-rendezvous`, default off): the node joins Mainline strictly as a
**client**, announces membership under one well-known infohash, and `get_peers`-es it to
learn peer *addresses* for the libp2p dial path. Content routing stays kad-exclusive — no
infohash is ever derived from a Nix content hash — and the disclosed, load-bearing cost is
that anyone who knows the infohash can enumerate node **membership** (which IPs run nix-p2p),
never content holdings. Because it would bridge a private pool onto the public swarm, it is
refused under `lan-share` / `upstream-only`.

*Caveat:* a home-NAT node announces a listen port with no NAT mapping (the DHT and the libp2p
transport use different sockets), so it is **discoverable but unreachable** this way — a
usable provider bootstrap only for a genuinely reachable (public or forwarded) listen.
Residential NAT hole-punching / relay is separate, unfinished work.

**Serving costs no disk.** A node holds no second copy of anything: it regenerates a
path's raw NAR from `/nix/store` on demand via `nix-store --dump`, so there is no blob
store, no retention policy, and nothing at rest. *Which* paths a node offers depends on
the profile. Outside a LAN pool it is per-path: named explicitly with
`--libp2p-provide-store`, or picked up for paths fetched through the daemon
(`--libp2p-announce-after-fetch`). A `lan-share` node with
[custom-build sharing](lan-custom-builds.md) enabled admits local paths,
preserves existing signatures, signs unsigned builds and pushes its LAN peers the list of
what it can serve ([LAN holdings](lan-holdings.md)). Offering a whole store to the
public DHT is not wired up.

**Peer or upstream, per NAR.** In a `lan-share` pool the consumer measures each peer
(ping RTT, a 1 MB bandwidth probe per peer per minute, real transfers) and the upstream.
These measurements guide the public NAR transfer. With LAN trust enabled every
daemon narinfo request discloses the store hash to the configured upstream.
Only a 404 permits a trusted LAN signer to supply custom metadata. A peer
that stops answering pings becomes temporarily ineligible for transfers.
See [LAN holdings](lan-holdings.md).

Crates: `peer-fabric/` (the seam, zero p2p deps) · `fabric-libp2p/` (the backend) ·
`daemon-core/` (stack-neutral frontend) · `daemon-libp2p/` (the binary) ·
`proc-supervisor/` (supervised subprocess groups for `nix-store --dump`) ·
`mainline-rendezvous/` (the opt-in Mainline bootstrap) · `testproxy/` (permanent test
fixture owning all fault injection). Design: `docs/peer-fabric-seam.md`.

## Trust and verification

![what the ed25519 signature covers (the uncompressed NAR), which narinfo fields are rewritable, where each hash is taken in the pipeline, and the raw-versus-compressed wire cost](../figures/fig-arch-4-signing-and-compression.svg)

Trust stays where it is. cache.nixos.org signs narinfos; an unmodified Nix client
re-verifies the ed25519 signature and the NarHash; the daemon and every peer are outside
the TCB. A peer serves the **raw** NAR — the addressed unit, `RawNarV1`, the exact
`nix-store --dump` bytes keyed by plain BLAKE3 — verified BLAKE3/bao on arrival and again
by Nix's own signature and NarHash check.

**No enumeration outside the LAN pool, by construction.** Peers answer yes/no about a
NarHash you already name. On the DHT and over `public-share` / `consume-only` there is no
call that lists a node's holdings, so an outsider cannot discover which private paths you
hold. The one exception is a `lan-share` pool: on LAN-confined connections its members push
each other fingerprints of what they can serve, so the pool is trusted with that list.

**Frozen surfaces** (deep-reviewed because changing them splits the network, and pinned
in bytes by golden vectors): the addressed unit; the claim wire schema; and the discovery
key + provider record — a `ContentKey` derived from the signed NarHash and an
ed25519-signed `ProviderRecord` stored as an **opaque value**, so the DHT substrate's own
wire format can churn without touching the freeze.
