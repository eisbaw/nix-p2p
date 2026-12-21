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

* Holdings let the daemon identify likely LAN holders in memory. When LAN
  keys are configured, each daemon narinfo request still requires an upstream
  check, even on a disk hit. The upstream learns the requested store hash.
* A positive entry is a routing hint. A signed upstream answer determines the
  public metadata. Only an upstream 404 permits a trusted LAN signer to supply
  custom metadata. The consumer verifies peer bytes against the signed
  provider record with Bao, and Nix independently checks the output.
* Down peers (ping liveness) and backed-off peers are never candidates; the
  raw-serve decision also leaves a path to the upstream when every listed holder
  is known slower (see "Peer or upstream per NAR").
* Ping liveness (`fabric-libp2p/src/liveness.rs`): every LAN-connected peer is
  pinged every 1 s with a 500 ms timeout. Two misses in a row make it *down*: it is
  removed from the kad routing table, is not a provider candidate, and dials to it
  are refused for 30 s (a frozen peer's kernel still accepts TCP, so a dial would
  otherwise hang), after which one dial may re-probe it. One answered ping makes it
  up again.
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
* NAR bytes received from a peer count as a ping answer (`PeerLiveness::data_received`):
  a holder busy serving Nix's 16 parallel downloads answers pings late (they queue
  behind its data and its CPU) and must not turn overdue while its data flows. A
  frozen peer sends nothing, so it is still caught. Bytes do not clear *suspect*
  (they say nothing about its metadata service) and do not touch a DOWN peer: only
  an answered ping brings it back, together with its kad address.
* Serving under Nix's parallelism (TASK-348): a peer at smallest ping RTT <= 5 ms is asked for
  raw NARs (zstd level 3 was the holder's CPU bottleneck at a 1 ms LAN); a slower or
  unpinged one is offered zstd. The RTTs are forgotten on disconnect and when the peer's
  remote host changes, so a peer that moves to a slower path is measured again. A node never fetches from its own provider record
  (left behind when its store loses a path). The serve amplification cap allows 8 GiB
  of regeneration per peer and minute (16 GiB global), ~68 MiB/s of raw NARs above
  the 4 MiB in-process size; at 1 GiB it declined a second mpv realise Busy.
* Out of scope: authenticated pool membership (any host on the confined LAN that
  speaks the protocol receives the list), hiding the holdings from pool members.

## Protocol

Signing peers use `/nix-p2p/<scope>/lan-holdings/3/certified/1`.
Each stream starts with the 32-byte LAN public key and its 64-byte Ed25519
signature over `nix-p2p/holdings/peer/v1`, a zero byte and the binary libp2p
PeerId. The receiver checks the identity of the authenticated connection and
its configured LAN keys. The certificate binds the reporting identity to a
trusted key. The normal framed v3 message follows. Neither a certified report
nor a legacy unsigned snapshot can establish upstream absence, authorize a
narinfo or prevent the consumer from querying the upstream.

`/nix-p2p/<scope>/lan-holdings/3` (version 3 added the `store_quiet` freshness bit;
version 2 added the custom set, TASK-341), installed only on a LAN-confined node and
accepted only on a LAN-provenance connection (the same gate as the LAN metadata
protocol). The publisher pushes one message per stream; the receiver answers with
the generation it now holds:

```
message := version:u8=3 kind:u8 generation:u64 store_quiet:u8 body
  full  := set(store hashes) set(NarHashes) set(custom store hashes)
  delta := base:u64 list(store+) list(store-) list(nar+) list(nar-) list(custom+) list(custom-)
set     := exact (sorted u64 fingerprints) | bloom (hashes:u8, u64 words)
ack     := generation:u64   (0: nothing held, send a full set)
```

Mixed versions: the receive side still accepts `/lan-holdings/2`, and a version 2
message (no quiet byte) decodes with `store_quiet` false, so a legacy peer's sets are
used for positive routing but never trusted for absence — the ask still runs. A
version 3 sender gets `Unsupported` from an old receiver and is retried as any peer
that does not speak the protocol (one retry after 2 s during startup, then every 60 s); the old receiver keeps working with its own
logic until it upgrades.

Items are 64-bit fingerprints, `blake3(domain || item)[..8]` with domain `s` for
the 32-character store hash and `n` for the 32 raw NarHash bytes. The custom set
holds the store fingerprints of held paths whose narinfo carries no upstream signature
(below). Publishers encode custom fingerprints exactly even in Bloom mode. The publisher
diffs its servable set every 200 ms, sends a delta to a peer whose ack is within
the last 64 generations and a full set otherwise (new connection, restarted
receiver, Bloom filter stale after churn), and probes in-sync peers every 10 s
with an empty delta. At most four pushes run concurrently. A failed exchange or mismatched acknowledgement delays resynchronization by 10 seconds. A receiver drops a peer's holdings when it is no longer
LAN-connected. Code: `fabric-libp2p/src/holdings.rs` (pure encodings, publisher
and receiver state, then the stream IO).

`store_quiet` is true iff the sender's `/nix/store` was unchanged (one stat per push
tick) since the scan the pushed store set reflects. A quiet flip with unchanged sets is
pushed as an empty delta, and the 10 s keepalive carries the current bit too, so a
receiver holds the sender's freshness within one push tick (~200 ms).

What a node advertises: its FULL store index — every `/nix/store` entry name the
index knows, admitted or not (the store hash is the filename's 32-char prefix, so the
fingerprint needs only the name; no `nix path-info`) — plus the admitted paths' NarHash
and custom fingerprints, derived on each tick from `LocalLanMetadata`'s index and
answer map, never stored twice. Covering the whole store is what makes a peer's
"not held" trustworthy for ABSENCE once its store is quiet.

With announce-after-fetch enabled, a keyless LAN provider uses the same
bounded store scan, verification and renewal as a signing provider. A public
path needs a valid upstream signature. Relaying existing custom signatures
requires an explicit [relay opt-in](lan-custom-builds.md). Keyless peers
cannot certify holdings as builders. The consumer checks the authority's
metadata and uses the signed NarHash to verify bytes. Static-only providers
continue to advertise their explicitly configured store provisions.

A receiver bounds what it retains: one peer's stored sets at
`MAX_HOLDINGS_BYTES_PER_PEER` (4 MiB: sized for a desktop store of ~150k servable
paths across all three sets — 150k `store` x 8 B = 1.2 MB, plus up to 150k `nar`
and up to 150k `custom` = 3.6 MB Exact, or ~1.50 MiB Bloom — with headroom) and all
peers together at `MAX_HOLDINGS_BYTES_TOTAL` (256 MiB at 64 peers). A push whose
stored result would pass a ceiling is refused whole — nothing is applied and the
ack is 0, the sender's existing "resend a full set" signal — so a peer cannot grow
the receiver's memory without limit, and the receiver is never left with a
half-applied delta.

## Where the probe is used

* `LanNarinfoSource` checks the configured upstream (default
  `https://cache.nixos.org`) with a 20-second deadline capped by the caller's
  remaining budget. A peer responding within 60 ms cannot bypass the check.
  This also applies when all peers report a path as custom or absent.
* The store fingerprints and `store_quiet` bit help avoid unnecessary **peer**
  requests. A missing or stale snapshot can leave a peer eligible for a query.
  No holdings report can veto a valid upstream answer.
* Nix may reuse its own cached URL without requesting a narinfo from the daemon.
  See [trust and disclosure](lan-custom-builds.md#trust-and-disclosure) for
  offline behavior, key configuration and the limits of hash privacy.
* `PeerFabricRawServe::will_serve_raw_sized` decides through the same
  `PeerFabric::known_holders` view as the NAR fetch: while every live LAN peer has
  pushed, the pushed lists answer locally (a NAR nobody lists is a known absence: no
  kad query, and a "no" is always safe - the verbatim narinfo and the upstream NAR).
  A peer that never pushed, e.g. a content-free router or an older node, is UNKNOWN,
  not absent, so the decision asks kad as before: that peer may hold the path and have
  announced it, and treating unknown as absent would serve the verbatim compressed
  narinfo and never offload its raw NAR.
* `PeerFabricNarSource::resolve`, through `PeerFabric::known_holders` (only when
  every live LAN peer has pushed): a NAR nobody lists falls back at once instead
  of waiting out the discovery deadline. The NAR
  fetch itself still finds the holder's signed provider record through kad.

## Peer or upstream per NAR (TASK-341)

The peer serves the raw NAR, the upstream the compressed file (2.5-3.3x smaller on
cache.nixos.org), so a peer on a slow or distant link can lose even when it holds the
path. Bandwidth estimates guide payload selection after metadata authorization.

* **Public path.** A verified upstream 200 must match the requested store hash.
  The consumer keeps the upstream signature even if it selects raw transfer
  from a peer. If every available holder is known slower, the consumer uses
  the upstream file.
* **Custom path.** After a 404, any configured LAN signer can attest a matching
  path. A timeout, server error or invalid upstream answer leaves the path
  unauthorized. Custom NAR requests stay in the pool. With
  `--lan-min-peer-bandwidth <B/s>` (NixOS `libp2p.lanMinPeerBandwidth`,
  default off), a custom path held only by peers measured below the threshold
  is declined so Nix can build it or try another substituter.

"Known slower" (`peer_fabric::transfer_stats::peer_known_slower`, pure): both sides
have a measured bandwidth and

```
latency_p + NarSize / bandwidth_p  >=  latency_u + FileSize / bandwidth_u
```

* Peer: median NAR TTFB and the aged/decayed peak rate (`5/8` per newer bulk transfer)
  among its bulk transfers (at least 512 KiB; smaller bodies arrive from socket buffers in
  one burst) in its last 64 transfers; before any, its calibration bandwidth and 3 x its
  ping RTT (provider lookup, request, first chunk). RTT alone never makes a peer known
  slower (it is no measure of bandwidth).
* Calibration (`/nix-p2p/<scope>/lan-bandwidth/1`, `fabric-libp2p/src/calibration.rs`):
  each lan-share node pulls 1 MB of pseudo-random bytes from every LAN peer within
  250 ms of connecting and then every 60 s, so the bandwidth is known before the first
  narinfo. Cost: 1 MB per peer per minute and direction (~17 KB/s), logged as
  `LAN-CALIBRATION`. LAN-confined and LAN-provenance only, like this exchange.
* Upstream: median TTFB and aged/decayed peak bulk rate of real NAR fetches. With
  `--libp2p-state-dir`, that estimate and the FileSize/NarSize ratio are written to
  `<state>/link-memory` (checked every 2 s, written when changed) and restored at
  startup, because a restarted daemon decides a closure's narinfos before its first
  NAR arrives.
* FileSize: the upstream narinfo's, remembered per NarHash from every compressed
  upstream narinfo served or prefetched (at most 65 536, then cleared); otherwise NarSize
  x the running FileSize/NarSize ratio of those narinfos; before any upstream narinfo is
  observed, the cold codec-family prior (`NarSize / 3` for compressed codecs, `NarSize`
  for raw).

`PeerFabricRawServe::will_serve_raw_sized` uses this estimate when deciding
whether to rewrite an upstream narinfo for raw transfer. A holder relaying a
signed path preserves the original `Sig:` lines from `nix path-info`. It may
sign unsigned local paths with its LAN key. The custom bit in the holdings
message cannot change which signature the consumer requires.

## Logs

Use `RUST_LOG=info,narinfo_race=debug` for metadata diagnostics and
`LAN-CALIBRATION` events. Measure metadata requests separately from NAR
transfers. An upstream narinfo check can accompany a successful peer transfer.

## Peer side

`LocalLanMetadata` keeps an index of the store directory (store hash -> name and
inode), listed at startup and again only when the directory's mtime changes
(spaced to 20x the last listing's duration), and a map of signed narinfos for
servable paths. Every path that appears while the daemon runs (a new name, or a
known name with a new inode: deleted and substituted again, or an invalid leftover
made valid) is checked for existing signatures, verified, registered and
announced in the background once
the store has been quiet for 2 s (so verification never competes with a running
realise, and its dumps do not pin paths a GC is deleting), two at a time, with
per-path and per-NarHash locks instead of one global lock. A path `nix path-info`
does not report valid yet (it returns `null`) is retried up to 10 times. So a
holder serves what it holds without a first slow lookup.

Set `libp2p.stateDir` for fast restarts. A keyless supplier checks persisted
aliases against the current store and trusted signatures before opening the
network service. It retains the original signatures. Without persistent state
the supplier must rebuild its index.

Pre-existing valid store paths missing from the alias registry are backfilled in the background
after the initial scan: ordered newest-mtime first (skipping `.drv` and invalid
entries), strictly one verification at a time (always leaving one of the two work
slots open for live LAN requests), yielding when fresh store arrivals are queued,
stopping once the configured `path_limit` is reached (never evicting persisted or
freshly built paths), and aborting cleanly on drop. Between consecutive pre-existing
paths the task sleeps `max(100 ms, 3 * verify_elapsed)`, bounding startup admission
CPU to at most 25% of one core (~9.5 paths/s for typical 5 ms verifications, ~1
path/s for heavy ~235 ms verifications). A metadata request never scans the store:
an index miss lists it again only if it changed.

## Encodings: exact vs Bloom

`cargo run --release -p fabric-libp2p --example holdings_bench`; results and the
VM tournament comparison are in `evidence/task-335/` and the TASK-335 notes. The
default is **exact**: probes cost the same, a Bloom false positive on the raw-serve
path costs a failed peer fetch plus a Nix retry, and even at 150k servable paths an
exact full snapshot is 2.40 MB (3.60 MB if all 150k are custom) once per connection
while steady-state deltas stay ~100 B (Bloom is 375 kB / 1.58 MB at 150k). The
knob (`--lan-holdings-encoding exact|bloom`, NixOS
`services.nix-p2p.libp2p.lanHoldingsEncoding`).

## Servable cap and eviction

* The servable set is bounded by `--libp2p-announce-budget` (default 256, clamped to
  `MAX_LAN_SERVABLE_PATHS` = 150,000). When full, valid new admissions deterministically
  evict the least-recently-used path from both the durable alias registry and the
  in-memory answer map (and unregister orphaned NarHashes), after verifying the new
  candidate so a corrupt path never evicts a healthy backing.

## Known gaps

* Background admission verifies every new store path (one NAR dump each); on a
  desktop that builds a lot this is real IO. It is not charged to the peer derive
  ledger (it is not peer-induced).
* Candidate selection still takes at most eight LAN peers per lookup before the
  holdings filter.
* The peer-or-upstream rule compares one NAR in isolation: it does not model two links
  used in parallel (a closure is fastest when both finish together), and per-transfer
  bandwidth medians are measured under whatever concurrency ran, while a calibration
  runs alone on the link.
* Calibration bytes are not authenticated: a peer can claim to be fast (it is then
  measured on real NARs) or slow (it is then skipped for public paths).
