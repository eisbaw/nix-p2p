---
id: TASK-335
title: LAN holdings exchange, RTT-based timeouts and a precomputed peer side
status: In Progress
assignee: []
created_date: '2026-12-03T22:44:00Z'
updated_date: '2026-12-04T15:11:00Z'
labels:
  - performance
  - lan-share
  - design
dependencies:
  - TASK-332
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
OWNER DECISION 2026-12-03: exchanging a holdings list is allowed WITHIN the trusted lan-share pool (LAN-confined, trusted keys) only; it remains forbidden for public-share (no-enumeration rule unchanged there). Each pool peer pushes a compact set of the store hashes it can serve (exact sorted truncated hashes, or a binary-fuse/Bloom filter), then deltas; lookups become local memory probes, and a false positive or a GC'd path only costs a confirmed fetch that falls back. Per-peer timeouts become max(20 ms, 4 x smoothed RTT), with the existing backoff. Peer side answers from an incrementally maintained index with pre-signed narinfos and per-path locks instead of a store scan under the global lock (covers TASK-309 AC#3).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Decision recorded in PRD.md and docs (lan-share only; no_enumeration still holds for public-share)
- [ ] #2 Lookup for 'which LAN peer has X' is a local probe; no per-request network round trip
- [ ] #3 Peer answers a metadata request without scanning /nix/store or verifying a NAR per request
- [ ] #4 Timeouts derived from measured RTT; a WireGuard peer at 20-100 ms RTT is not cut off
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
WIP (agent, 2026-12-04): implemented holdings exchange (fabric-libp2p/src/holdings.rs, exact + Bloom), store index + pre-signed answers + per-path/per-key locks + background admission of new store paths (daemon-libp2p/src/lan_metadata.rs), probes in LanNarinfoSource and PeerFabricRawServe/resolve via PeerFabric::known_holders, RTT head start max(20ms, 4 srtt). Harness: vm-tournament small (graphviz, 28 fetched) / mpv / large (texliveSmall), bloom variants, --lan-holdings-encoding. Baselines in evidence/task-335/baseline (small, mpv at 79da1a8; large at tag t335-baseline-harness). Experiments in progress.

Finding (intermediate run ee114ff, evidence/task-335/intermediate-ee114ff): with holdings the consumer trusted a SIGSTOPped holder at once; ping liveness only marks it down after the libp2p ping negotiation timeout (~15-17 s in the VM), so frozen cold went 9.6 s -> 23.4 s (small closure). Fix 6a7d3fd: a peer whose last ping answer is older than PING_INTERVAL + max(20 ms, 4 srtt) + 100 ms is not a candidate (cleared on the next answer; reset on disconnect). Also found: nix path-info --json returns null for a not-yet-valid path, so 5 of 14 background admissions were silently lost; now re-queued (<= 10 attempts).

Finding (466c4d8 smoke): background admission saw only 9 new names for 14 half-arm paths: 5 directories already existed (present, not valid) in the VM store image before the daemon started, so re-substitution created no new name. Fix 3c8ca93: the store index keys entries by name + inode (d_ino from readdir, no extra stat); a replaced entry counts as new and its old answer is dropped. Also: NAR resolve and stream open now give up once every listed holder is unusable (polled every 50 ms), so a frozen holder costs ~1.1 s instead of the 5 s kad deadline.

Gate: NIX_P2P_E2E_HOST_PORT_BASE=28080 just e2e '--only libp2p-lan-custom-build --only libp2p-lan-custom-private-bootstrap' at efcab5a: PASS 37/37 and 38/38 (host load 8-14).
<!-- SECTION:NOTES:END -->
