# Overview: why nix-p2p, and does it help

The long form of the README's pitch, moved here verbatim so the README stays short.

## What it is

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
   [LAN custom-build sharing](lan-custom-builds.md) supplies signed peer
   narinfos for this case. Producers need a signing key and consumers must trust
   its public key. Custom sharing defaults off; Nix signature checking stays on.

> **Research prototype.** There is no production deployment and no real public *peer*
> network. NAT and relay are proven only on containerized/VM NAT, with no residential
> uplinks. The daemon's routine correctness tests front cache.nixos.org through a
> disjoint-TLS *fixture* (`testproxy`), not the live CDN. (One exception: the value-thesis
> measurement fetched real narinfos and NARs from the **live cache.nixos.org over verified
> TLS**, see [Does this help?](overview.md#does-this-help).) Otherwise it runs on loopback, in-process,
> and single-host rootless-podman containers. Within that scope the decentralized path is
> real end to end. On transport **bytes** the thesis is measured: peers **supplement** the
> CDN at near-parity, they do not beat it. On **speed** it stays a caveated open question,
> not a premise.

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

**Public-WAN speed remains open.** See the [LAN measurements](../README.md#lan-performance) for the shaped VM comparison. Whether a peer is *faster* hinges on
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

## References

- [Peer-to-peer binary cache RFC / working-group poll](https://discourse.nixos.org/t/peer-to-peer-binary-cache-rfc-working-group-poll/29568)
  (NixOS Discourse) — polls the community on a decentralized binary cache motivated by
  CDN bandwidth cost; the availability / untrusted-peer / sharding objections raised
  there are the ones this design answers rather than assumes away.
- [Migration of S3 bucket payments to the Foundation](https://github.com/NixOS/foundation/issues/86)
  (NixOS/foundation) — the storage-cost side of the same problem.

Where this differs from most such proposals: it decentralizes the **bytes only** and
leaves trust exactly where it is, and it targets *bandwidth* rather than storage.
