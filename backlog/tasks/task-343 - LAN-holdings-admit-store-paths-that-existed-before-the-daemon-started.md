---
id: TASK-343
title: 'LAN holdings: admit store paths that existed before the daemon started'
status: To Do
assignee: []
created_date: '2026-12-04T18:12:00Z'
labels:
  - lan-share
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
TASK-335: paths present in /nix/store before the daemon started are admitted to the servable index (signed, verified) only on their first LAN request; only paths that appear later are admitted in the background. So after a restart a peer lists few of its paths, and the first request per path pays the slow produce (~100 ms+, which loses to upstream). Admit existing valid paths in the background at startup, rate-limited (peer CPU measured at ~235 ms per path for verification on texlive), most useful first.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 After a daemon restart, existing valid store paths become listed in holdings without a LAN request, within a documented time
- [ ] #2 Startup admission is rate-limited and its CPU cost measured
- [ ] #3 Test: a path present before start is listed after start
<!-- AC:END -->
