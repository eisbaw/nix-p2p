---
id: TASK-491
title: SEC-63 Reserve LAN metadata capacity across peer identities
status: Done
assignee: []
created_date: '2026-12-18T09:36:00Z'
updated_date: '2026-12-18T11:23:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at fb9f898. Re-confirm against current HEAD before fixing. One LAN peer can hold all 32 receive slots with partial requests before validation. Healthy metadata lookups then fail and incur backoff. TASK-348 measures parallel NAR downloads only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-63 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Occupy partial request streams from one identity and show an unrelated peer can retrieve metadata. Preserve Nix parallelism, global limits and cancellation.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 1bfeb38 before fixing. All 32 metadata permits are taken before reading a request, without identity quotas. MR !26 uses 32 partial streams and a healthy peer.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Regression reproduced in 27362. Partial LAN metadata streams are bounded by identity and deadline.
<!-- SECTION:NOTES:END -->
