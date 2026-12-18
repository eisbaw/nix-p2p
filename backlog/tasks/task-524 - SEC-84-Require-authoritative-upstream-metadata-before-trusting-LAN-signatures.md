---
id: TASK-524
title: SEC-84 Require authoritative upstream metadata before trusting LAN signatures
status: Done
assignee: []
created_date: '2026-12-18T19:16:00Z'
updated_date: '2026-12-18T21:06:00Z'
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
- [x] #2 Test authoritative signatures, timeouts, origin failures, warm cache bypass, original signature preservation and custom fallback with GitLab VM and e2e.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 0b639af. Certified custom holdings can bypass the upstream entirely. Existing signatures can be discarded or replaced.

GitLab 31205 at 679439e failed all six authority tests and both original-signature and malformed-signature producer tests. Owner permits any configured LAN signer after a definitive upstream 404. Disclosure of metadata hashes is intentional.

GitLab 1429 at 48f54e0 passed all 121 jobs including workspace 31326, Kani proofs 31328, real custom origin 404 and 503 checks 31363, VM signature preservation 31409. Pipeline 1432 repeated these checks with PERF-58. The upstream sees custom store hashes, Nix can reuse its own URL cache, and any configured custom signer may attest after a 404.
<!-- SECTION:NOTES:END -->
