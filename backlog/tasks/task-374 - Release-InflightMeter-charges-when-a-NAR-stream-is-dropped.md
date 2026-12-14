---
id: TASK-374
title: Release InflightMeter charges when a NAR stream is dropped
status: To Do
assignee: []
created_date: '2026-12-14T23:40:00Z'
updated_date: '2026-12-14T23:45:00Z'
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
