---
id: TASK-338
title: Skip the peer lookup for NARs whose narinfo was passed through as-is
status: In Progress
assignee: []
created_date: '2026-12-04T08:51:00Z'
updated_date: '2026-12-04T09:19:00Z'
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
- [ ] #1 Unit test: a compressed-transport key never reaches the peer source (and so cannot get raw bytes under an xz URL)
- [ ] #2 lan-overhead: unreachable warm realise within the gate margin of direct; full warm still serves its NARs from the peer (up=0/99) and does not regress
- [ ] #3 A NAR request whose narinfo was passed through as-is (compressed transport) makes no p2p lookup and goes to upstream; one whose narinfo transport lines were rewritten to the raw NAR still uses the peer source
<!-- AC:END -->
