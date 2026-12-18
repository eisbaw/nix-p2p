---
id: TASK-336
title: Prefetch the next closure level's narinfos from References
status: In Progress
assignee: []
created_date: '2026-12-03T22:44:00Z'
updated_date: '2026-12-18T11:24:00Z'
labels:
  - performance
dependencies:
  - TASK-332
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Nix resolves a closure level by level, paying one round trip per level. The daemon sees each narinfo's References line and can fetch the referenced narinfos in parallel before Nix asks, so a closure resolves faster through nix-p2p than direct. Bounded fan-out and budget; prefetched entries go to the narinfo disk cache.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Closure realise through the daemon is faster than direct in the lan-overhead gate's absent-peer arm
- [ ] #2 Prefetch is bounded (fan-out, depth, bytes) and never delays the request that triggered it
- [x] #3 Re-confirm SEC-31 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Drive a generated chain, cycle and malformed metadata. Bound total speculative fetches and stop expanding invalid answers.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Implemented in daemon-core/src/prefetch.rs (b4368d0, later fixes): references prefetched through the source chain, single-flight, skips local /nix/store paths, warms MemoRawServe. Control arm (no LAN) now equals direct (702 vs 717) instead of +27%; not yet clearly faster. lan-overhead 20261204T014733Z (testproxy RTT 50 ms, 20 MiB/s; closure 33 paths, j16; realise = median of 3): direct 717 ms; control 702; full peer 251 (2.9x faster); healthy peer 541 (25% faster); unreachable (SIGSTOP) 31991.

TASK-370 (ec5df53) bounded prefetch admission and made it single-flight (AC#2's bound).

TASK-395 landed the prefetch side of this (in-flight shared both directions).

SEC-31 review at 2a51d95. Bound recursive prefetch per root. daemon-core/src/prefetch.rs follows references from malformed 200 responses and long chains despite the concurrency limit.

Reconfirmed at HEAD 9ba5837. Run just cargo-test and inspect sec31. All new regression cases failed in GitLab pipeline 1337 job 20665 before remediation.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Bounded generated chain, malformed input and explicit three-node cycles passed. Original red job 20665.
<!-- SECTION:NOTES:END -->
