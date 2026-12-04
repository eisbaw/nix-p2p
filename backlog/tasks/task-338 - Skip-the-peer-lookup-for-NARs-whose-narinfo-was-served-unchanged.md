---
id: TASK-338
title: Skip the peer lookup for NARs whose narinfo was served unchanged
status: To Do
assignee: []
created_date: '2026-12-04T08:51:00Z'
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
Warm fetch with a frozen LAN peer is 19% slower than direct (lan-overhead 20261204T080742Z: 402 vs 337 ms). With Nix's narinfos warm, every NAR request still goes through PeerFabricNarSource first (kad get_providers + get_record, ~10-15 ms) before FallbackNarSource falls back to upstream, paid once per closure level. Logs: 88x 'discovered provider record(s) ... no usable offer', 102x 'directory miss'.

That lookup can never help: when the daemon served this path's narinfo it decided 'no peer' and passed upstream's narinfo through unchanged (Compression: xz, upstream FileHash), and a peer only serves the raw NAR. PeerFabricNarSource ignores the key's transport, so if a peer appears between narinfo and NAR it would stream raw bytes under an xz URL, which Nix rejects (see the PeerFabricRawServe doc) before retrying upstream.

Fix: for a NarKey whose transport is not raw (narinfo served verbatim), go straight to the upstream source; only raw-rewritten NARs use the peer source. Figure: figures/warm-frozen-peer-nar-path.svg. Not addressed: Nix caches narinfos (narinfo-cache-positive-ttl, default 30 days), so a path first resolved while no peer was usable keeps coming from upstream until that entry expires.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 A NAR request for a non-raw (verbatim) narinfo makes no p2p lookup and goes to upstream; a raw-rewritten one still uses the peer source
- [ ] #2 Unit test: a compressed-transport key never reaches the peer source (and so cannot get raw bytes under an xz URL)
- [ ] #3 lan-overhead: unreachable warm realise within the gate margin of direct; full warm still serves its NARs from the peer (up=0/99) and does not regress
<!-- AC:END -->
