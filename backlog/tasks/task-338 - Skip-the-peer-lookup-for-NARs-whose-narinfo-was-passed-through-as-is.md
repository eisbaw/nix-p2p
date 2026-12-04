---
id: TASK-338
title: Skip the peer lookup for NARs whose narinfo was passed through as-is
status: Done
assignee: []
created_date: '2026-12-04T08:51:00Z'
updated_date: '2026-12-04T09:47:00Z'
labels:
  - performance
  - lan-share
  - correctness
dependencies: []
references:
  - figures/warm-frozen-peer-nar-path.svg
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Terms. When Nix asks the daemon for a narinfo, the daemon gets it (LAN or upstream) and asks "does a usable peer hold this NarHash?" (will_serve_raw) BEFORE answering Nix:
- Peer chosen: the daemon rewrites only the narinfo's TRANSPORT lines to describe the raw NAR (rewrite::to_raw): URL nar/<narhash>.nar, Compression: none, FileHash = NarHash, FileSize = NarSize. Signed lines (StorePath, NarHash, NarSize, References) and Sig are untouched, so the signature still verifies. Nix then requests that raw URL and the daemon fetches the bytes from the peer by NarHash.
- No peer: the daemon passes upstream's narinfo through as-is (e.g. URL: nar/1xyz.nar.xz, Compression: xz, upstream FileHash). Nix then requests upstream's exact xz file, which only upstream has; a peer holds the uncompressed NAR, and raw bytes under Compression: xz fail Nix's FileHash/Compression check.

Problem. Warm fetch with a frozen LAN peer is 19% slower than direct (lan-overhead 20261204T080742Z: 402 vs 337 ms). With Nix's narinfos warm, every NAR request still goes through PeerFabricNarSource first (kad get_providers + get_record, ~10-15 ms) before FallbackNarSource falls back to upstream, paid once per closure level. Logs: 88x 'discovered provider record(s) ... no usable offer', 102x 'directory miss'. For a narinfo that was passed through as-is this second lookup can never help, because Nix is asking for upstream's xz file. Worse, PeerFabricNarSource ignores the key's transport: if a peer appeared between the narinfo and the NAR request it would stream raw bytes under an xz URL, which Nix rejects before retrying upstream.

Fix. For a NarKey whose transport is not raw (narinfo passed through as-is), go straight to the upstream source; only NARs whose narinfo transport lines were rewritten to the raw NAR use the peer source. Figure: figures/warm-frozen-peer-nar-path.svg.

Not addressed. Nix caches narinfos (narinfo-cache-positive-ttl, default 30 days), so a path first resolved while no peer was usable keeps its upstream narinfo, and its NAR keeps coming from upstream, until that entry expires.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Unit test: a compressed-transport key never reaches the peer source (and so cannot get raw bytes under an xz URL)
- [x] #2 lan-overhead: unreachable warm realise within the gate margin of direct; full warm still serves its NARs from the peer (up=0/99) and does not regress
- [x] #3 A NAR request whose narinfo was passed through as-is (compressed transport) makes no p2p lookup and goes to upstream; one whose narinfo transport lines were rewritten to the raw NAR still uses the peer source
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Routing lives in PeerFabricNarSource::resolve: a SignedNarHash key whose transport compression is not Raw (Compressed or Unknown) returns Unreachable before any kad lookup, so FallbackNarSource goes straight upstream. Placed in the peer source (the only producer of raw peer bytes), not in FallbackNarSource, so 'raw bytes only under a raw narinfo' holds for any composition. UpstreamPath unchanged. An upstream narinfo that is already Compression: none is Raw and still tries the peer (raw bytes match it).

Test: peer_source::shipped_path_tests::only_a_raw_transport_key_reaches_the_peer_directory (mutation: guard removed -> red on the no-lookup assertion). libp2p_nar_source / libp2p_production_path fixtures switched to raw narinfos (they served raw peer bytes under Compression: xz); libp2p_provider_path key uses the raw transport.

lan-overhead (quick grid, RTT 50 ms, 20 MiB/s; margin max(5%,10ms)):
run 20261204T093055Z (load 3.1/9.9 at start, own build tail): direct cold 694 warm 321; control 698/327; full 213/102 up=0/99; healthy 541/254 up=51/99; unreachable 5665/332 (warm within margin). narinfo c16 p50: direct 62, control 73, full 80, healthy 92, unreachable 5343.
run 20261204T093740Z (load 1.7): direct 645/301; control 700/379; full 236/105 warm up=0/99 (cold 1 nix 404); healthy 615/231 (cold 2 nix 404s); unreachable 5644/301 (warm = direct; was 402 vs 337). narinfo c16 p50: direct 56, control 69, full 90, healthy 71, unreachable 5311.
Unreachable arm markers: no provider_discovered / directory_miss (was 88x / 102x). The 404s in run 2 are TASK-310 (raw-key peer transfer 'connection is closed' then upstream 404 on the raw URL), not this change.
e2e libp2p-lan-custom-build 37/37, libp2p-lan-custom-private-bootstrap 38/38 PASS.
<!-- SECTION:NOTES:END -->
