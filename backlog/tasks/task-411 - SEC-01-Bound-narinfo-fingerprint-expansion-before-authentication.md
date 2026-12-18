---
id: TASK-411
title: SEC-01 Bound narinfo fingerprint expansion before authentication
status: Done
assignee: []
created_date: '2026-12-17T13:35:00Z'
updated_date: '2026-12-18T09:12:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. public_allowlist.rs fingerprint repeats an unchecked StorePath directory for every reference. A 64 KiB LAN reply can imply 488 MiB of paths before signature checks. Check upstream learn with disabled keys too.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [x] #2 If confirmed, address the root cause. Reject malformed or oversized expansion before allocation. Test scaled hostile inputs and valid signed fixtures.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. An amplified reference list expanded before rejection. The regression and a valid-basename control now enforce the preallocation budget.

GitLab 1332 job 20125 and 1371 job 24409 passed. Hostile and valid-basename 1024-reference inputs reject within the fingerprint budget. Signed fixture control passed.
<!-- SECTION:NOTES:END -->
