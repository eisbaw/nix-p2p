---
id: TASK-488
title: SEC-58 Release raw fallback decoders when compressed input produces no output
status: In Progress
assignee: []
created_date: '2026-12-18T09:30:00Z'
updated_date: '2026-12-18T09:31:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 145528d. Re-confirm against current HEAD before fixing. An upstream can trickle empty or skippable zstd frames forever, resetting transport timeouts without yielding a decoded byte and pinning all worker slots. TASK-487 bounds concurrency only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-58 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Exercise continuous empty frames and legitimate progress including continuation skips, cancellation and consumer backpressure. Prove worker capacity recovers.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD e62098b before fixing. A zstd reader processes repeated empty frames with no decoding progress deadline. MR !24 holds six such streams and checks permit recovery.
<!-- SECTION:NOTES:END -->
