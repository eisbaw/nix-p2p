---
id: TASK-524
title: SEC-84 Require authoritative upstream metadata before trusting LAN signatures
status: In Progress
assignee: []
created_date: '2026-12-18T19:16:00Z'
updated_date: '2026-12-18T19:25:00Z'
labels:
  - security
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Owner requested upstream-first public and custom classification. Supersedes the metadata privacy bypass in TASK-305. Keep peer payload delivery, preserve original signatures, allow configured custom keys only after a real upstream 404.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [ ] #2 Test authoritative signatures, timeouts, origin failures, warm cache bypass, original signature preservation and custom fallback with GitLab VM and e2e.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 0b639af. Certified custom holdings can bypass the upstream entirely. Existing signatures can be discarded or replaced.

GitLab 31205 at 679439e failed all six authority tests and both original-signature and malformed-signature producer tests. Owner permits any configured LAN signer after a definitive upstream 404. Disclosure of metadata hashes is intentional.
<!-- SECTION:NOTES:END -->
