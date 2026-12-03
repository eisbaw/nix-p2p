---
id: TASK-335
title: LAN holdings exchange, RTT-based timeouts and a precomputed peer side
status: To Do
assignee: []
created_date: '2026-12-03T22:44:00Z'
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
