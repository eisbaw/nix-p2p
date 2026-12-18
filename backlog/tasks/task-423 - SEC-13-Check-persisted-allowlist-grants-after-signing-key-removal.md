---
id: TASK-423
title: SEC-13 Check persisted allowlist grants after signing key removal
status: Done
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-18T09:12:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. daemon-core/src/public_allowlist.rs persists hash and size under an identity-derived MAC. Confirm intended revocation semantics and whether removed authorities still authorize public sharing. Related TASK-102.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [x] #2 If confirmed, address the root cause. Learn under A, remove A while retaining B, then restart with unchanged state and identity. Verify A-only grants lose authorization and B grants remain valid. Document policy and migration.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. Removing A left its persisted grants usable. The restart regression now rejects A-only grants and retains a co-signed grant via B. Legacy grants need a fresh signed narinfo.

GitLab 1332 job 20125 and 1371 job 24409 passed. Restart with only B trusted rejects A and preserves the co-signed grant. FileAllowlistStore documents the legacy three-column relearning policy and downgrade restriction.
<!-- SECTION:NOTES:END -->
