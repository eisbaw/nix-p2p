---
id: TASK-444
title: SEC-28 Bound aggregate inbound calibration bandwidth and identity state
status: To Do
assignee: []
created_date: '2026-12-17T23:02:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. fabric-libp2p/src/calibration.rs inserts rotating identities before admission. TASK-377 covers same-peer cooldown and TASK-436 outbound work.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm SEC-28 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Saturate slots and rotate identities in a minute. Check bounded uploads and state, no charge on refusal and recovery after cooldown.
<!-- AC:END -->
