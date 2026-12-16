---
id: TASK-405
title: 'Bandwidth stats decay: the 64-sample max pins stale peak rates'
status: To Do
assignee: []
created_date: '2026-12-16T12:11:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Panel (Kimi) 2026-12-16: transfer_stats.rs:387-391 takes .max() over 64 bulk samples - a link degraded from 100 MB/s to 2 MB/s stays rated 100 MB/s for 63 transfers. Also the cold estimated_wire_bytes default is 1.0x where the zstd/xz prior is ~1/3x.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Aged/decayed bandwidth with a test: degrade the link, assert the estimate follows within N samples
- [ ] #2 Cold compression-ratio prior from the codec family until upstream narinfos are observed
<!-- AC:END -->
