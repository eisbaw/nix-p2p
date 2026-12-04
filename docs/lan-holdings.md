# LAN holdings exchange (lan-share only)

TASK-335. Owner decision 2026-12-03: inside the trusted, LAN-confined `lan_share`
pool a node may tell its peers what it holds. `public_share`, `consume_only` and
the public DHT keep the no-enumeration rule (PRD "Privacy invariant").

## Why

A peer used to become findable for a path only after a consumer's first LAN
metadata lookup made it scan `/nix/store`, run `nix path-info`, sign, verify the
NAR and announce it. That took longer than the 46 ms upstream narinfo, so most
narinfos were decided "no peer": in the TASK-340 VM tournament a peer holding the
whole mpv closure (182 paths) served 31-62 of them.

## Contract

* "Which live LAN peer holds X?" is a local memory probe: no network round trip
  per narinfo or per raw-serve decision.
* A positive is a hint, never trust. The narinfo is still LAN-signature verified,
  the NAR still Bao-verified against the holder's signed provider record and then
  checked by Nix. A false positive (Bloom) or a garbage-collected path costs one
  "not held" answer or one failed peer fetch, which falls back to the upstream.
* Down peers (ping liveness) and backed-off peers are never candidates; the
  raw-serve decision still requires `peer_beats_upstream` (transfer stats).
* A listed holder must be alive when we bet on it. A frozen (SIGSTOPped, asleep)
  peer keeps its TCP connection, and libp2p ping only reports a failure after its
  stream negotiation timeout (~15 s in the VM tournament). So a peer whose last
  ping answer is older than one ping interval (1 s) + its RTT timeout + 100 ms
  slack is *overdue*: not a candidate for narinfo lookups, raw-serve or NAR
  resolve until it answers again (`PeerLiveness::overdue`). A NAR resolve or
  stream open that is already waiting on a holder gives up when every listed
  holder becomes unusable (checked every 50 ms) instead of waiting out the 5 s
  discovery deadline. A LAN metadata request still unanswered after the peer's
  RTT timeout marks it *suspect* (unusable) while the request keeps running; any
  answer (metadata or ping) clears it. That catches a peer frozen milliseconds
  ago, before ping liveness can.
* Out of scope: authenticated pool membership (any host on the confined LAN that
  speaks the protocol receives the list), hiding the holdings from pool members.

## Protocol

`/nix-p2p/<scope>/lan-holdings/1`, installed only on a LAN-confined node and
accepted only on a LAN-provenance connection (the same gate as the LAN metadata
protocol). The publisher pushes one message per stream; the receiver answers with
the generation it now holds:

```
message := version:u8=1 kind:u8 generation:u64 body
  full  := set(store hashes) set(NarHashes)
  delta := base:u64 list(store+) list(store-) list(nar+) list(nar-)
set     := exact (sorted u64 fingerprints) | bloom (hashes:u8, u64 words)
ack     := generation:u64   (0: nothing held, send a full set)
```

Items are 64-bit fingerprints, `blake3(domain || item)[..8]` with domain `s` for
the 32-character store hash and `n` for the 32 raw NarHash bytes. The publisher
diffs its servable set every 200 ms, sends a delta to a peer whose ack is within
the last 64 generations and a full set otherwise (new connection, restarted
receiver, Bloom filter stale after churn), and probes in-sync peers every 10 s
with an empty delta. A receiver drops a peer's holdings when it is no longer
LAN-connected. Code: `fabric-libp2p/src/holdings.rs` (pure encodings, publisher
and receiver state, then the stream IO).

What a node advertises is exactly its pre-signed, servable map in
`LocalLanMetadata` (admitted aliases plus static supply), derived on each tick,
never stored twice.

## Where the probe is used

* `LanNarinfoSource`: only peers whose holdings contain the store hash are asked
  (peers that never pushed are asked as before). The LAN head start before the
  upstream is also asked is the slowest candidate's `max(20 ms, 4 x smoothed
  ping RTT)` (250 ms for an unmeasured peer, 0 with no candidate). The LAN request
  itself keeps running to its 20 s limit, so a 20-100 ms WireGuard peer or a busy
  one is never cut off or backed off by the RTT timeout; it races the upstream.
* Which answer is used (TASK-341): a valid LAN answer commits the NAR to a LAN holder
  (it is a raw narinfo), so it is kept only if some holder asked is predicted faster
  than the upstream for that NAR (`peer_fabric::transfer_stats::peer_is_faster`, below),
  or if it is not provably public. Otherwise the upstream is asked (if it was not yet)
  and its 200 is used; an upstream miss still returns the LAN answer.
* `PeerFabricRawServe::will_serve_raw_sized` decides from the pushed lists alone
  (`PeerFabric::listed_holders`; a peer that never pushed, e.g. a content-free
  router or an older node, counts as not holding): no kad query on the lan-share
  narinfo path. A "no" is always safe (the verbatim narinfo and the upstream NAR).
* `PeerFabricNarSource::resolve`, through `PeerFabric::known_holders` (only when
  every live LAN peer has pushed): a NAR nobody lists falls back at once instead
  of waiting out the discovery deadline. The NAR
  fetch itself still finds the holder's signed provider record through kad.

## Peer or upstream per NAR (TASK-341)

The peer serves the raw NAR, the upstream the compressed file (2.5-3.3x smaller on
cache.nixos.org), so a peer on a slower link, or far away, can lose even when its link
is faster per byte. The rule, in `peer_fabric::transfer_stats` (pure,
`peer_is_faster`), applied to every listed holder in both decisions above:

```
peer:     latency_p + NarSize  / bandwidth_p
upstream: latency_u + FileSize / bandwidth_u        peer only if strictly smaller
```

* `latency_p`: the peer's median TTFB over its last 64 transfers; before any transfer,
  3 round trips (provider lookup, request, first verified chunk) x its smoothed LAN ping
  RTT. `latency_u`: the upstream's median NAR TTFB, 50 ms before any.
* Bandwidths: median body bytes/s per source (raw for the peer, compressed for the
  upstream). While either side has none, latency alone decides: a 1 ms LAN peer is
  tried (3 vs 50 ms) and so measured; a 20-100 ms WireGuard peer (60-300 ms) is not
  used until measurements show it faster. A peer with neither an RTT nor a sample (a
  non-LAN provider) is tried, as before.
* `FileSize`: the upstream narinfo's, remembered per NarHash from every compressed
  upstream narinfo the daemon served or prefetched (at most 65 536, then cleared);
  otherwise NarSize x the running FileSize/NarSize ratio of those narinfos; NarSize
  before any.

Privacy: the head start is unchanged (the upstream is not asked before it expires or the
LAN answers), and a LAN answer is given up for the upstream only when it carries a
signature by an upstream key (`--libp2p-trusted-public-key`s, else cache.nixos.org's).
The holder carries its own `nix path-info` signatures as extra `Sig:` lines in the LAN
narinfo for that (same fingerprint; Nix accepts several). A custom build carries no
upstream signature, so its hash still reaches the upstream only when the LAN does not
answer within the head start, as before. A forged signature does not verify; a LAN host
that relays a real one only makes the consumer ask the upstream for a public path.

Cost: for a public path whose holders are all predicted slower, the narinfo takes the
LAN answer's time plus an upstream fetch (one LAN round trip more than direct).

## Peer side

`LocalLanMetadata` keeps an index of the store directory (store hash -> name and
inode), listed at startup and again only when the directory's mtime changes
(spaced to 20x the last listing's duration), and a map of pre-signed narinfos for
servable paths. Every path that appears while the daemon runs (a new name, or a
known name with a new inode: deleted and substituted again, or an invalid leftover
made valid) is signed, verified, registered and announced in the background once
the store has been quiet for 2 s (so verification never competes with a running
realise, and its dumps do not pin paths a GC is deleting), two at a time, with
per-path and per-NarHash locks instead of one global lock. A path `nix path-info`
does not report valid yet (it returns `null`) is retried up to 10 times. So a
holder serves what it holds without a first slow lookup. A path present before startup is admitted on demand; persisted
aliases are re-signed at startup and servable at once. A metadata request never
scans the store: an index miss lists it again only if it changed.

## Encodings: exact vs Bloom

`cargo run --release -p fabric-libp2p --example holdings_bench`; results and the
VM tournament comparison are in `evidence/task-335/` and the TASK-335 notes. The
default is **exact**: the servable set is bounded by the announce budget (at most
4096 paths, a 64 KiB full set once per connection), probes cost the same, and a
Bloom false positive on the raw-serve path costs a failed peer fetch plus a Nix
retry. The knob (`--lan-holdings-encoding exact|bloom`, NixOS
`services.nix-p2p.libp2p.lanHoldingsEncoding`).

## Known gaps

* The servable set is bounded by `--libp2p-announce-budget` (default 256, at most
  4096) with no eviction: past the budget new paths are not admitted.
* Background admission verifies every new store path (one NAR dump each); on a
  desktop that builds a lot this is real IO. It is not charged to the peer derive
  ledger (it is not peer-induced).
* Candidate selection still takes at most eight LAN peers per lookup before the
  holdings filter.
* The peer-or-upstream rule compares one NAR in isolation: it does not model two links
  used in parallel (a closure is fastest when both finish together), and per-transfer
  bandwidth medians are measured under whatever concurrency ran. Measurements live in
  memory only, so a restarted daemon decides from RTT alone until it has new samples.
* A high-RTT peer with much more bandwidth than the upstream is never tried before it
  was measured (latency decides while bandwidth is unknown).
