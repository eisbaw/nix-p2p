---
id: TASK-497
title: SEC-70 Bound multicast response generation for repeated mDNS queries
status: Done
assignee: []
created_date: '2026-12-18T10:14:00Z'
updated_date: '2026-12-18T11:24:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at f39d1d4. Re-confirm against current HEAD before fixing. Both mDNS query kinds generate replies to every request before incoming discovery admission. A LAN sender can trigger repeated multicast on all participating peers.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-70 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Flood service and meta queries under controlled time, bound per-interface response generation before packet construction and verify refill and ordinary discovery.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD ed09c89 before fixing. The per-poll work bound yields but both query paths enqueue multicast replies without admission. Added 512 mixed questions with a recovery control.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Regression reproduced in 27731. Ordinary and service queries share a per-interface 32 packet burst with 8 packets per second refill.
<!-- SECTION:NOTES:END -->
