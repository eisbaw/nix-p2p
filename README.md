# nix-p2p

A decentralized Nix binary cache. A localhost substituter daemon speaks the standard
binary-cache HTTP API. It passes signed metadata through from cache.nixos.org and, once
you opt into sharing, fetches NAR payloads from peers it discovers over a DHT. Every
payload is hash-verified against the signed NarHash.

**Why.** cache.nixos.org is a single point of failure for the Nix ecosystem's
*bandwidth*. Signing narinfos (its trust role) is cheap and easy to replicate; serving the
bytes is not. For public-cache outputs, nix-p2p decentralizes the bytes and preserves
upstream trust. An unmodified Nix client still re-verifies the signature and NarHash,
so transport peers stay outside the trusted computing base. Opt-in LAN custom builds
add an explicitly trusted builder signing key; they retain the same content checks.

The same mechanism covers three uses:

1. **Trustless CDN offload.** Take bandwidth load off cache.nixos.org without trusting any
   peer.
2. **A LAN cache with no server.** Machines on a LAN discover and serve store paths for each
   other, zero-config, with no central storage server. The first fetch comes from the CDN;
   the rest come from a neighbour.
3. **A decentralized p2p cachix.** A trusted pool (an org, a team, a CI fleet) shares NARs
   that *aren't on cache.nixos.org at all* — private forks, custom builds, CI artifacts —
   trusted through the pool's own signing key instead of a hosted cachix. One machine builds
   it once; the rest fetch it from a peer. Explicit opt-in
   [LAN custom-build sharing](docs/lan-custom-builds.md) supplies signed peer
   narinfos for this case. Producers need a signing key and consumers must trust
   its public key. Custom sharing defaults off; Nix signature checking stays on.

> **Research prototype.** There is no production deployment and no real public *peer*
> network. NAT and relay are proven only on containerized/VM NAT, with no residential
> uplinks. The daemon's routine correctness tests front cache.nixos.org through a
> disjoint-TLS *fixture* (`testproxy`), not the live CDN. (One exception: the value-thesis
> measurement fetched real narinfos and NARs from the **live cache.nixos.org over verified
> TLS**, see [Does this help?](#does-this-help).) Otherwise it runs on loopback, in-process,
> and single-host rootless-podman containers. Within that scope the decentralized path is
> real end to end. On transport **bytes** the thesis is measured: peers **supplement** the
> CDN at near-parity, they do not beat it. On **speed** it stays a caveated open question,
> not a premise.

## Quick start

```sh
nix develop          # pinned toolchain; the Justfile refuses any other
just e2e-scenario s7-libp2p  # see it work: containers discover a peer and serve a real nix build
```

That scenario stands up separate daemon containers — a bootstrap router holding no content,
a provider, and a consumer told *only* the bootstrap — and drives a real `nix build`
whose NAR is discovered over the DHT, resolved, fetched, and served from the peer, with
no injected addresses and upstream untouched on a hit.

**Run it as your substituter.** The daemon is additive: it advertises priority 30, so Nix
prefers it over cache.nixos.org (40). Configure a second cache and the client error-fallback policy
below so a failed preferred cache does not strand older Nix clients.

```sh
nix run .#daemon-libp2p -- --listen 127.0.0.1:8082 --upstream https://cache.nixos.org
```

```
# /etc/nix/nix.conf  — nix-p2p first, the real cache as fallback
substituters = http://127.0.0.1:8082 https://cache.nixos.org
fallback = true
```

Nix 2.31.2 can abort on a narinfo 502/503 before trying the second cache when
`fallback` is false; Nix 2.34.8 already continues to the next cache. The NixOS
module sets `nix.settings.fallback = lib.mkDefault true` for compatibility. An
explicit `nix.settings.fallback = false` overrides that policy. This setting
also permits building from source after substitution failures; it never disables
signature or content verification. A real upstream 404 remains 404, while
transport failures remain 502 and received upstream 503 responses remain 503.

On NixOS, use the module instead:

```nix
services.nix-p2p = {
  enable = true;
  port = 8082;                        # loopback only; it is a substituter, not a service
  libp2p.enable = true;
  libp2p.profile = "lan-share";       # serve your LAN peers and discover theirs (mDNS on)
};                                    # profiles: upstream-only (default) | consume-only
                                      #           | lan-share | public-share | router
```

**A fresh install gives nothing away.** The default profile is `upstream-only`: no
serving, no announcing, no DHT participation, no discovery traffic at all. Sharing is
an explicit opt-in, and a profile that contradicts an explicit flag fails closed at
startup. Opting into `lan-share` additionally turns on LAN mDNS by default: the node then
multicasts its presence, NodeId, and libp2p listen multiaddrs to the local link so same-pin
peers find it with zero config — decline that LAN presence disclosure with
`services.nix-p2p.libp2p.mdns = false` (`--libp2p-no-mdns`).

## How it works

![nix-p2p architecture: the three seams, the libp2p backend behind the PeerFabric seam, the trust boundary, and the crate topology](figures/fig-arch-5-peer-fabric.svg)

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
[custom-build sharing](docs/lan-custom-builds.md) on signs and admits every path that
appears in its store, answers older paths on demand, and pushes its LAN peers the list of
what it can serve ([LAN holdings](docs/lan-holdings.md)). Offering a whole store to the
public DHT is not wired up.

**Peer or upstream, per NAR.** In a `lan-share` pool the consumer measures each peer
(ping RTT, a 1 MB bandwidth probe per peer per minute, real transfers) and the upstream.
A public path goes to the upstream only when every holder is known slower for that NAR; a
custom path is never asked of the upstream first. A peer that stops answering pings is
not a candidate, and dials to it are refused for a while. Details: `docs/lan-holdings.md`.

Crates: `peer-fabric/` (the seam, zero p2p deps) · `fabric-libp2p/` (the backend) ·
`daemon-core/` (stack-neutral frontend) · `daemon-libp2p/` (the binary) ·
`proc-supervisor/` (supervised subprocess groups for `nix-store --dump`) ·
`mainline-rendezvous/` (the opt-in Mainline bootstrap) · `testproxy/` (permanent test
fixture owning all fault injection). Design: `docs/peer-fabric-seam.md`.

## Trust and verification

![what the ed25519 signature covers (the uncompressed NAR), which narinfo fields are rewritable, where each hash is taken in the pipeline, and the raw-versus-compressed wire cost](figures/fig-arch-4-signing-and-compression.svg)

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

## Does this help?

**Bytes — measured: near-parity, a supplement not a win (sample of 3).** On **three
identical real `cache.nixos.org` paths** (reference-free, cached, size/compressibility-spread
— a sample, not a fetch-weighted draw), the shipped peer `/nar/4` **application-response** bytes
(per-64-KiB-leaf **zstd-3** plus a Bao proof) come to **1.02×–1.15× as many bytes** as the CDN's
compressed `.nar.zst` object — *comparable to slightly more, never fewer* (byte-weighted
aggregate ~1.02×). A peer therefore does **not** beat the CDN on transport bytes; it
**supplements** it. Its value is the shorter hop (a LAN peer), bandwidth **offload**, and not
depending on the CDN — not a smaller transfer. The small excess is the price of compressing
**on the fly, per serve** with a cheap codec on independent leaves (plus per-leaf proof/framing)
versus the cache's once-off whole-NAR zstd. This is an **application-layer** comparison — the
peer figure excludes TCP/Noise/yamux framing and the request, the CDN figure is the HTTP object
body — **not** NIC/link traffic. Measured over a **real three-node KVM LAN link**, joined to the
live cache by store hash; the `/nar/4` byte count is a deterministic function of content, so it
is **link-independent** (an independent host re-encode matched the VM to within **~0.15%**).
Details: `docs/task-282-value-thesis.md`; numbers in `evidence/task-282/verdict.json`.

| store path | NarSize | peer `/nar/4` zstd-3 response | CDN `.nar.zst` object | peer : CDN |
| --- | ---: | ---: | ---: | ---: |
| `hicolor-icon-theme` | 175,688 | 6,820 | 5,944 | **~1.15×** |
| `publicsuffix-list` | 337,752 | 96,382 | 93,902 | **~1.03×** |
| `miscfiles` | 5,599,296 | 1,662,811 | 1,625,672 | **~1.02×** |

**Speed — not settled, and deliberately not claimed.** Whether a peer is *faster* hinges on
the CDN's real throughput, which we have **not** measured the way nix actually fetches. An
earlier baseline put `cache.nixos.org` at ~16 Mbps on a 1 Gbps line — but that is a
**single-stream** sample, and nix downloads from substituters with **parallel connections +
keep-alive**, so its real effective throughput is likely higher (a distant Fastly edge caps
*one* stream by the bandwidth-delay-product; several streams aggregate). A single-stream
number **flatters** a peer that already moves ~parity bytes, so we make **no** peer-beats-CDN
speed claim until nix's parallel CDN path is measured. `verdict.json` records the peer and CDN
wall clocks as separate magnitudes (`wall_clock_comparison.comparable = false`), never a sign.
The shaped-link crossover *model* in `docs/profiling.md` is a model, not a measurement, and
inherits this single-stream caveat — read it as such.

**Hit-rate — same-pin only.** An offline overlap probe measured the other half. Machines on
the **same nixpkgs pin** (a LAN, or an org) share almost all of a cold build's closure:
overlap warms to ~95% of paths. Machines on **different** nixpkgs revisions share essentially
nothing — store paths are input-addressed, so a different stdenv rehashes everything
downstream, and cross-revision overlap is structurally zero. So the honest first product is
the **org / LAN same-pin pool**; a global permissionless swarm across arbitrary revisions
offloads nothing unless it is segmented into same-pin cohorts. The long tail — rarely-fetched
paths — is exactly where a CDN is strong and a swarm is weak. The project treats all of this
as a thesis to falsify, not a premise.

## Status

The decentralized path works end to end across containers and VMs: kad discovery, address
resolution with nothing injected, Bao-authenticated transfer, byte-identical delivery to a
real `nix build`, multi-provider fail-over, and a clean upstream fallback on a miss.

**Works today**

- **Decentralized discovery** — libp2p-kad `get_providers`; nothing injected; no holdings enumeration on the DHT, by construction.
- **Hash-verified peer transfer** — raw `RawNarV1` NAR, BLAKE3/bao-checked on arrival, then Nix's own signature + NarHash check.
- **Streaming serve** — the shipped libp2p `/nar` path streams peer bytes straight to Nix with no whole-NAR RAM collector; each chunk is Bao-verified before it leaves the node, and a mid-transfer peer failure still yields a correct build via Nix's fallback to another substituter (proven against a real Nix client).
- **Transparent substituter** — additive, with the configured client fallback policy and cache.nixos.org as a second cache; serves by regenerating NARs from `/nix/store` on demand, nothing held at rest.
- **Zero-config org/LAN same-pin sharing** — mDNS bootstrap, cross-host serving, and a LAN↔public isolation guarantee.
- **LAN pool decisions without a round trip** — `lan-share` peers push each other what they hold (`/lan-holdings/2`), measure each other's bandwidth, and pick peer or upstream per NAR; a frozen peer stops being a candidate within about a second of missed pings.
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
- **A settled speed thesis** — the transport-**bytes** half is measured (peers supplement at near-parity; see [Does this help?](#does-this-help)); the **speed** half needs nix's *parallel* CDN throughput, not a single-stream sample, and stays caveated.

Full inventory: **`docs/status.md`**.

## Development

```sh
just                    # list recipes
just build              # cargo build, all targets
just clippy fmt-check   # clippy -D warnings; rustfmt drift
just ruff-check ruff-format-check  # the same for scripts/
just cargo-test         # cargo test incl. multi-node discovery/transfer + Rust property
                        # tests at a FIXED seed
just script check-no-floats      # one source-policy guard or container-free check
just script measure --self-test  # (the full list is the CI matrix in .gitlab-ci.yml)
just prop               # the Rust property tests at a FREE seed — exploration, run deliberately
```

Each recipe runs one check. CI runs each as its own job, in parallel, and
`.gitlab-ci.yml` is the list of what gates a change.

Slow tier (containers / VMs):

```sh
just e2e-list    # e2e scenario names
just e2e-scenario s1-byte-and-counts  # one rootless-podman scenario
just e2e-vm      # NixOS VM test (needs /dev/kvm)
just e2e-nat-vm  # relay circuit over real NAT, NixOS VMs
just lan-overhead  # lan-share cost vs direct in podman; fails if slower than direct beyond the noise
just vm-tournament # nix-p2p vs direct on a real closure, NixOS VMs (variants: wg, small, large, bloom, ...)
just measure     # egress / latency / gap report
just profile --discovery-only  # discovery arm; the swarm/size/speedup arms are not ported to libp2p yet
just bench-criterion  # criterion microbenchmark
just bench-hyperfine  # hyperfine wall-clock A/B
just profile-cpu # flamegraph (or callgrind) CPU attribution
just profile-ram # dhat allocation profile
```

`nix flake check` re-runs build, clippy, rustfmt, ruff, the source guards and cargo
tests in the Nix sandbox. CI runs `nix develop -c just <recipe>` jobs on a self-hosted
GitLab (`.gitlab-ci.yml`, mirrored in `.github/workflows/ci.yml`): every lint, test and
e2e-scenario job, the commit-message policy and an upstream-routing VM test block;
`just audit` is informational.

## Testing

Correctness is gated, not asserted — the suite spans several kinds of test:

- **Unit + property tests** — per-crate, with focused coverage of the security-critical
  surfaces (multiaddr LAN-provenance grammar, per-connection serve provenance, the identify
  scope gate, dial veto, scope-as-audience). Property tests run at a **fixed** seed in
  `just cargo-test`, and at a **free** seed in `just prop` for exploration.
- **Integration / multi-node** — subprocess and in-process multi-daemon discovery and
  transfer.
- **End-to-end (rootless podman)** — real `nix build`s served across separate daemon
  containers: discovery, transfer, the LAN↔public isolation bridge, and adversarial negative
  controls (dead-holder fail-over, a bounded concurrency soak). `just e2e-scenario <name>`,
  one CI job per scenario.
- **NixOS VM tests** (`just e2e-vm`, needs `/dev/kvm`) — a real multi-host / NAT topology,
  beyond container netns.
- **Fuzzing** — structured (proptest) fuzzing of the wire/parse surfaces: the multiaddr
  classifier, `/nar/4` bao decode, signed provider records, narinfo. Run BROAD via
  `just fuzz-smoke` with a persisted crash corpus — never the fast loop.
- **Mutation-bite discipline** — a security oracle counts only if reverting the *production*
  guard turns it RED; a test that stays green regardless is treated as a defect.
- **Frozen-wire golden vectors** — the addressed unit, the claim schema, and the discovery
  key / provider record are pinned in bytes.
- **Guards (`just clippy`, `just script <guard>`)** — clippy `-D warnings`, rustfmt, a no-float rule on every
  gate/decision field, daemon/testproxy independence, and discovery / DHT-isolation source
  scans.
- **Cross-model review** — security- and measurement-critical changes are gated by an
  independent build/test runner, an architecture review, *and* a separate cross-model
  reviewer, because same-model self-review repeatedly passes real defects.
- **Measurement** — egress / latency / throughput and CPU / RAM profiling (`just measure` ·
  `just profile` · `just bench-criterion` · `just profile-cpu` · `just profile-ram`), the lan-share
  overhead gate (`just lan-overhead`) and the VM tournament (`just vm-tournament`); see
  `docs/profiling.md`.

The `testproxy/` crate is a permanent fixture over a deliberately disjoint TLS stack, owning
all fault injection so the product and the fixture stay independent witnesses. `TESTING.md`
defines what "good" and "bad" observably mean.

## Documents

- **`PRD.md`** — the durable design record: decisions, the irreversibility map, risks.
- **`docs/status.md`** — the full capability inventory.
- **`docs/peer-fabric-seam.md`** — the `PeerFabric` seam design.
- **`docs/lan-custom-builds.md`** — sharing locally built outputs in a LAN pool: keys, config, trust.
- **`docs/lan-holdings.md`** — the lan-share holdings exchange, liveness, and the per-NAR peer-or-upstream rule.
- **`docs/profiling.md`** — benchmarks, profiling, and the overhead and tournament measurements.
- **`docs/task-282-value-thesis.md`** — the peer-vs-CDN bytes measurement.
- **`TESTING.md`** — what "good" and "bad" observably mean; the oracles the gates enforce.
- **`backlog/`** — the task tracker (use the `backlog` CLI, not direct edits).

## References

- [Peer-to-peer binary cache RFC / working-group poll](https://discourse.nixos.org/t/peer-to-peer-binary-cache-rfc-working-group-poll/29568)
  (NixOS Discourse) — polls the community on a decentralized binary cache motivated by
  CDN bandwidth cost; the availability / untrusted-peer / sharding objections raised
  there are the ones this design answers rather than assumes away.
- [Migration of S3 bucket payments to the Foundation](https://github.com/NixOS/foundation/issues/86)
  (NixOS/foundation) — the storage-cost side of the same problem.

Where this differs from most such proposals: it decentralizes the **bytes only** and
leaves trust exactly where it is, and it targets *bandwidth* rather than storage.

## AI assistance

This project's code and documentation were developed with substantial assistance from an
AI coding agent (Anthropic's Claude). By project convention individual commits do **not**
carry AI co-author trailers — the disclosure lives here instead. Design decisions, the
trust model, and every merge remain human-owned; the AI implemented against a
human-reviewed backlog under gated, test-grounded review.

## License

MIT — see `LICENSE`.
