---
id: TASK-502
title: PERF-48 Bound and offload store catalog probes on inbound NAR requests
status: Done
assignee: []
created_date: '2026-12-18T12:37:00Z'
updated_date: '2026-12-18T13:02:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
serve_stream calls catalog.probe synchronously before admission, reaching symlink_metadata. TASK-363 moved the later dump only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm against current HEAD before fixing
- [x] #2 Test and move blocking catalog probes off async workers with bounded outstanding work across timeouts
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 44c8f7d in serve_stream calling gate.admit and CatalogProbe synchronously.

Red at e504a1e in GitLab cargo-test job 28782. Catalog probe ran on the async worker.

GitLab job 28904 at a1357bc passed the inline memory and bounded off-worker stalled catalog regressions. Only the separate SEC-74 regression failed.
<!-- SECTION:NOTES:END -->
