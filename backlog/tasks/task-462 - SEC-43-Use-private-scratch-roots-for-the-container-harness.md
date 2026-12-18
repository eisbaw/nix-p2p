---
id: TASK-462
title: SEC-43 Use private scratch roots for the container harness
status: Done
assignee: []
created_date: '2026-12-18T00:49:00Z'
updated_date: '2026-12-18T05:29:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 77d9387. Re-confirm against current HEAD before fixing. scripts/e2e_harness.py, journey.py, measure.py, scale_sweep.py and profile_p2p.py reuse predictable PID directories under TMPDIR. A planted nested link can redirect an allowlist chmod and writable mount.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-43 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Use a disposable TMPDIR with a precreated directory and sentinel symlink. Verify fresh private roots and unchanged sentinel without running containers.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 33e9f7a before fixing. GitLab 1349 job 22032 observed redirected chmod of the disposable 0700 sentinel via the planted allowlist symlink. Confirmed five PID roots are reused with exist_ok.

GitLab 1359 passed all scheduled jobs at e77163e. measure --self-test preserved the preplanted sentinel and verified private scratch roots.
<!-- SECTION:NOTES:END -->
