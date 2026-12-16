---
id: TASK-397
title: >-
  Cut the per-hash delegation probe cost (batch asks or a holdings-freshness
  signal)
status: To Do
assignee: []
created_date: '2026-12-16T03:13:00Z'
updated_date: '2026-12-16T09:30:00Z'
labels:
  - deferred
  - owner-decision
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

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-16: candidates snapshot cache (250ms) + serve slots 4->32 landed at 47ee6a1 - measured NEUTRAL on the paired tournament (102% [101,102,103,103,101], evidence/task-397b). The cost is the 182 per-hash libp2p stream asks themselves, serialized through the swarm actors on both sides. Remaining options: batch asks (one stream, many hashes - a wire change) or a per-peer holdings-freshness signal (skip the ask when the peer's last push provably covers its current store scan). Both are protocol changes.

OWNER DECISION (2026-12-16): the exception was ACCEPTED (PRD.md) instead of funding this protocol change now; TASK-397 stays filed as the optional path to a literal 100% (batch asks or a holdings-freshness signal).

RE-SCOPED (owner, 2026-12-16): NOT required for the invariant - the owner accepted the documented PRD exception (cold no-peer ~2% once per path per hour, the load-bearing custom-lag probe) over funding this protocol change. Status: optional, blocked on owner interest. Do not pick it up in the normal loop; if funded, the design is batch metadata asks (one stream, many hashes) or a per-peer holdings-freshness signal, with the custom-lag e2e as the guard.
<!-- SECTION:NOTES:END -->
