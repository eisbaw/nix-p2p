---
id: TASK-370
title: Bound prefetch admission before spawning; single-flight without a disk cache
status: To Do
assignee: []
created_date: '2026-12-14T23:40:00Z'
updated_date: '2026-12-14T23:45:00Z'
labels:
  - performance
  - hardening
  - review-2026-12
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Kimi 3.1 P1, Astra 6.2 #11). daemon-core/src/prefetch.rs:102-223, run.rs:127-151: each reference gets a detached tokio::spawn + spawn_blocking existence check before one of 16 permits; a ~2 MiB narinfo (~60k refs) queues ~60k tasks; seen.clear() lets repeats pile on. A foreground request may wait 30 s on a prefetch, then fetch again (with --no-narinfo-cache, as nix-p2p-upstream runs, a second network fetch; the unit test expects two calls). Docs promise 'never queued without bound'.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Queued + active prefetch work has a fixed ceiling (test with wide and repeated narinfos)
- [ ] #2 A foreground request waiting on a prefetch gets its result, not a second fetch; the wait is charged to its own deadline
- [ ] #3 Prefetch is off when no cache can be warmed
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Overlaps TASK-336 AC#2 (prefetch bounded, never delays its trigger); TASK-336 is In Progress, land this as its bound.
<!-- SECTION:NOTES:END -->
