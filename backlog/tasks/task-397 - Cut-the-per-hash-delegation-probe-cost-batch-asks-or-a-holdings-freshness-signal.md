---
id: TASK-397
title: >-
  Cut the per-hash delegation probe cost (batch asks or a holdings-freshness
  signal)
status: To Do
assignee: []
created_date: '2026-12-16T03:13:00Z'
labels:
  - performance
  - lan-share
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
The cold no-peer residual is now fully isolated: a trivial nginx 404 first substituter runs at 100% of direct (stub experiment, evidence/exp-stub), the daemon runs at 102% [101-103], and the difference is the per-hash LAN probe the delegation runs before answering 404 (an actor RPC for candidates + a libp2p stream ask per narinfo, serialized through the swarm task). The probe is PROVEN load-bearing: with it disabled, the tournament's own reachability canary (a peer-only path) fails - it IS the holdings-lag recovery. Removing the ~1-2% needs a protocol change: batch metadata asks (one stream, many hashes) or a per-peer holdings-freshness signal (its push covers its current store scan) so the ask can be skipped when provably fresh. Do NOT simply drop the probe.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Cold no-peer paired tournament at or below 100% with the custom-lag e2e still green
<!-- AC:END -->
