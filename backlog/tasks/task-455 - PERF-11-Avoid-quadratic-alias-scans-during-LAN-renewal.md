---
id: TASK-455
title: PERF-11 Avoid quadratic alias scans during LAN renewal
status: To Do
assignee: []
created_date: '2026-12-17T23:47:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. LanAliases::reconcile in daemon-libp2p/src/lan_metadata.rs traverses and clones the full alias map for each key during refresh. Distinct from PERF-03 and PERF-08. GitLab jobs 20814 and 20815 also show recovery failures but causation is unconfirmed.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm PERF-11 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Measure work for an unchanged renewal over many live keys. Require linear visits and no full copies per key. Preserve verification, withdrawal and alternate-backing recovery.
<!-- AC:END -->
