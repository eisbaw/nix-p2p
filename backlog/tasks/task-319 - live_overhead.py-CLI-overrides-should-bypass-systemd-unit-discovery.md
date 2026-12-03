---
id: TASK-319
title: 'live_overhead.py: CLI overrides should bypass systemd unit discovery'
status: To Do
assignee: []
created_date: '2026-12-03T19:12:00Z'
labels:
  - tooling
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
scripts/live_overhead.py:450 calls deployed(a.unit) for every non-hitrate run even when --daemon/--control-upstream/--control-bin are all given, so its own error advice ('pass --daemon/...') cannot work on a host without the unit or with an --opt=value ExecStart. Also journal() sys.exit()s when a window has no lines. Source: 2026-12-03 multi-model review (gpt/argon/opus) of uncommitted TASK-303 follow-up changes on top of 9bf30c8. (all 3, verified).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 deployed() is consulted only for values not supplied on the command line
- [ ] #2 An empty journal window yields a warning and zero counts instead of aborting the run
<!-- AC:END -->
