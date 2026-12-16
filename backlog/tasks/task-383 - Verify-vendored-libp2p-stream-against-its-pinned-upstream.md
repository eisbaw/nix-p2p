---
id: TASK-383
title: Verify vendored libp2p-stream against its pinned upstream
status: Done
assignee: []
created_date: '2026-12-14T23:40:00Z'
updated_date: '2026-12-16T14:43:00Z'
labels:
  - security
  - supply-chain
  - review-2026-12
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (GLM 5.3 P2-4). vendor/libp2p-stream carries security-relevant ConnectionId deltas; README records checksum/commit but no gate checks drift outside the deltas (mainline has scripts/check-mainline-client-only.py).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 A just guard fails when vendored code differs from the pinned upstream outside the documented delta
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at e542132 (commit c7b5bc5). scripts/check-vendored-libp2p-stream.py: verifies the crates.io checksum, extracts, hash-compares every vendored file against the pinned upstream with the four documented delta files allowed (markers required) + local-only files; wired into both CI lint matrices with a network-free --self-test (planted drift bites). Catches: upstream substitution, non-delta drift, marker-less delta edits, missing upstream files. Cannot catch: a delta file whose edit stays within its documented delta class - stated in the script.
<!-- SECTION:FINAL_SUMMARY:END -->
