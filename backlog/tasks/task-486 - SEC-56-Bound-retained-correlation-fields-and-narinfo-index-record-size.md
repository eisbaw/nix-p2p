---
id: TASK-486
title: SEC-56 Bound retained correlation fields and narinfo index record size
status: Done
assignee: []
created_date: '2026-12-18T09:15:00Z'
updated_date: '2026-12-18T11:22:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at d740002. Re-confirm against current HEAD before fixing. Large upstream URL tokens, hashes and store paths are retained without a byte limit. The replay limit assumes a maximum 512 byte record. TASK-373 bounds counts only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-56 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Prove upper bounds for retained fields, compacted and appended record size and restart. Preserve private URL fail-closed behavior and valid public controls.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD d9972b7 before fixing. parse_correlation owns fields without lengths and install serializes them into an index assuming 512 bytes per record. MR !22 uses a scaled cache with 64 KiB fields and restart.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Job 27234 failed all three catalog retention, replay and repeated rebuild controls. Size properties and fixed rejection cases passed.
<!-- SECTION:NOTES:END -->
