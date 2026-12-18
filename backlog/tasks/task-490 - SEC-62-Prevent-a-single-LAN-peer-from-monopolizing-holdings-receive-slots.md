---
id: TASK-490
title: SEC-62 Prevent a single LAN peer from monopolizing holdings receive slots
status: Done
assignee: []
created_date: '2026-12-18T09:33:00Z'
updated_date: '2026-12-18T11:23:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at fe0571e. Re-confirm against current HEAD before fixing. Four partial streams from one peer can occupy every receive permit before a certified push can be read. SEC-60 covers retained state only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-62 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Open concurrent stalled streams and admit a verified producer concurrently. Bound receive work across connections and protocols, preserve release on failure, cancellation and timeout.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD ec570ff before fixing. The same four permits guard all streams before reading or validating any proof. MR !25 tests one and four hostile identities alongside a certified push.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Regression reproduced in 27360. Holdings receive admission protects the certified peer under peer load.
<!-- SECTION:NOTES:END -->
