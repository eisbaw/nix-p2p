---
id: TASK-492
title: SEC-65 Bound raw narinfo rewrite expansion on ambiguous transport fields
status: Done
assignee: []
created_date: '2026-12-18T09:37:00Z'
updated_date: '2026-12-18T11:23:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at fb9f898. Re-confirm against current HEAD before fixing. Different whitespace normalization between proof and rewrite lets long signed hash fields be repeated into duplicate FileHash lines. SEC-01 covers fingerprint generation and SEC-56 covers retained fields only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-65 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Use a scaled real signed fixture, check bounded output or rejection for duplicate transport fields and Unicode whitespace, property and fuzz coverage including valid multiple signatures.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 1bfeb38 before fixing. Proof trims Unicode while rewrite uses ASCII and replaces every duplicate FileHash. MR !26 uses a signed fixture with 1 KiB of padding and 128 duplicate fields.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Regression reproduced in 27362. Duplicate transport fields and Unicode whitespace in signed metadata cannot multiply the rewrite output.
<!-- SECTION:NOTES:END -->
