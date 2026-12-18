---
id: TASK-415
title: SEC-05 Enforce public allowlist on direct NAR requests
status: Done
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-18T11:22:00Z'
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
- [x] #2 If confirmed, address the root cause. Test direct requests during and after refusal with announce-after-fetch enabled. Denied data must never be served, while authorized data remains available.
- [x] #3 Re-confirm SEC-67 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Reject a same-size mismatch before constructing a live supplier. Cover correct bytes and a mixed batch.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. A refused public fetch left a directly probeable supply plan. Authorization now precedes registration. Verify concurrent direct requests with an authorized control before closure.

SEC-67 review at d82c9e4. Verify static seed digests before activating the supplier. Public preflight checks declared hash and length before serving but actual bytes are indexed by BLAKE3 before the announce-time SHA256 check. LAN has the same gap. Related to TASK-415 dynamic registrations and TASK-56.

Reconfirmed at HEAD f2bbb36 before fixing. build_provider_supply indexes bytes before actual SHA256 verification and the serve gate precedes announce. MR !30 substitutes an equal-length file and checks the supplier.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Regression reproduced in 27609. Concurrent refusal and admission controls passed. Static seed validation rejects a wrong same-size payload before any shared supplier registration.
<!-- SECTION:NOTES:END -->
