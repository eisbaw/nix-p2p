---
id: TASK-374
title: Release InflightMeter charges when a NAR stream is dropped
status: Done
assignee: []
created_date: '2026-12-14T23:40:00Z'
updated_date: '2026-12-16T10:16:00Z'
labels:
  - lan-share
  - hardening
  - review-2026-12
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Kimi 3.1). peer-fabric/src/stream.rs:44-58, fabric-libp2p/src/nar.rs:842-849: dropping a stream aborts its driver without releasing charges; current() returns to 0 only after a clean drain; HEAD/disconnect release oracle deferred. Candidate root cause of TASK-311 (peers decline as Busy under ordinary Nix parallelism).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Drop guard releases outstanding charges
- [ ] #2 Tests: HEAD, downstream disconnect, peer abort -> current()==0
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Overlaps TASK-62 AC#7 (teardown releases every accounting permit); do it here, then tick TASK-62 AC#7.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at f580f9a. Every verified leaf rides the fetch->HTTP handoff as a per-leaf drop guard (MeteredLeaf): charges release on dequeue and on every teardown path (channel drop, aborted driver). meter.current()==0 after clean drain AND after teardown; contract docs in peer-fabric/stream.rs and daemon-core/peer_source.rs rewritten. All 4 oracles (drain, drop, HEAD, peer-abort) fail on the old code (Elapsed after 10 s). NOTE (lane analysis): this meter is FETCH-side, created per transfer and feeding no admission gate - it does NOT explain TASK-311's Busy declines; the serve-side byte ceiling already had Drop guards, and the most plausible 311 cause is the 128 MiB/1s upload-rate shaper window (repeat-run variance 0/41, 22/41, 39/39 matches window timing). TASK-311 AC#1 remains the way to observe it.
<!-- SECTION:FINAL_SUMMARY:END -->
