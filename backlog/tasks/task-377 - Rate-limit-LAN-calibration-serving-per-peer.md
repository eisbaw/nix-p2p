---
id: TASK-377
title: Rate-limit LAN calibration serving per peer
status: To Do
assignee: []
created_date: '2026-12-14T23:40:00Z'
labels:
  - security
  - lan-share
  - review-2026-12
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (GLM 5.3 P2-2). fabric-libp2p/src/calibration.rs:31-119: each ~5-byte request yields up to 1 MB of filler egress; 2 serve slots, no per-peer interval allowance, not charged to the upload shaper.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Per-peer per-interval serve allowance and/or upload-shaper charge
- [ ] #2 Test: a peer looping requests gets at most the allowance
<!-- AC:END -->
