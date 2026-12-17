---
id: TASK-415
title: SEC-05 Enforce public allowlist on direct NAR requests
status: In Progress
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-17T14:35:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. daemon-libp2p/src/lib.rs eligible_provisions verifies into the live catalog before public approval. Check fabric-libp2p/src/nar.rs admit_plan for a peer knowing the digest after public-share rejects announcement. Related TASK-102.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Test direct requests during and after refusal with announce-after-fetch enabled. Denied data must never be served, while authorized data remains available.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. A refused public fetch left a directly probeable supply plan. Authorization now precedes registration. Verify concurrent direct requests with an authorized control before closure.
<!-- SECTION:NOTES:END -->
