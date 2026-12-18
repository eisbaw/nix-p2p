---
id: TASK-380
title: 'proc-supervisor: cancel can signal a retired process-group id'
status: Done
assignee: []
created_date: '2026-12-14T23:40:00Z'
updated_date: '2026-12-18T13:02:00Z'
labels:
  - hardening
  - review-2026-12
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 #18). proc-supervisor/src/process_group.rs:149-160, 650-664: cancel copies launch.pgid, drops the lock, then kill_process_group; the worker may reap and clear meanwhile; a reused pgid gets the signal. Race by inspection, not observed.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Signalling and retirement happen under one lifecycle owner; no bare pgid crosses retirement
- [x] #2 SEC-72 Re-confirm against current HEAD before fixing, prevent group signals after reaping even on delayed output overflow, preserve prefix and descendant cleanup
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
SEC-72 at 44c8f7d. Worker can signal a recycled group on delayed overrun after child-free, or between try_wait and cleanup. Prior fix covered cancellation from another thread.

Red at e504a1e in GitLab cargo-test job 28782. All three SEC-72 probes observed stale signals, including cleanup and a delayed overrun. The test intercepted signals without sending them.

GitLab job 28904 at a1357bc passed the normal exit, cleanup and delayed overflow retirement tests. Only the separate SEC-74 regression failed.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at e6206cc (commit d5a4380). The owning worker is the sole signaller; cancel() only sets the flag and launch.pgid is removed entirely - a retired/reused pgid cannot be signalled by construction. Cost: the kill lands on the worker's next loop poll (~1 ms). Bite: the old copy-pgid shape fails the new deterministic test.
<!-- SECTION:FINAL_SUMMARY:END -->
