---
id: TASK-414
title: SEC-04 Bound signature verification work per narinfo response
status: In Progress
assignee: []
created_date: '2026-12-17T13:35:00Z'
updated_date: '2026-12-17T14:34:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. public_allowlist.rs prove_public attempts repeated Sig lines naming a trusted key synchronously via lan_metadata.rs ask_peers. Check many well-formed invalid signatures within 64 KiB.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Bound verification attempts and concurrent work. Test hostile responses and legitimate multi-signed narinfos with strict verification.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. A repeated invalid trusted signature exceeded eight verification attempts. The response-wide bound now passes the regression.
<!-- SECTION:NOTES:END -->
