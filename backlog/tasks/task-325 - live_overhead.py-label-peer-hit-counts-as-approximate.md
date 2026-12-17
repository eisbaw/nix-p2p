---
id: TASK-325
title: 'live_overhead.py: label peer-hit counts as approximate'
status: Done
assignee: []
created_date: '2026-12-03T19:12:00Z'
updated_date: '2026-12-17T04:09:00Z'
labels:
  - tooling
dependencies:
  - TASK-308.7
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
scripts/live_overhead.py:266-269, 374-389 counts every raw-NAR 'substitution-aborted' line as a peer hit, including truly failed peer transfers that fell back to the CDN. Until TASK-308.7 provides authoritative completion/source reporting, the output should say 'peer-selected/attempted (approximate)'. Source: 2026-12-03 multi-model review (gpt/argon/opus) of uncommitted TASK-303 follow-up changes on top of 9bf30c8. (gpt).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Output and docs/profiling.md label the figure as approximate peer-selected transfers
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Superseded/resolved by TASK-308.7 (d02d0de / b8d5ec3): scripts/live_overhead.py::provenance() and cmd_hitrate() now count authoritative completed peer substitutions (daemon: substituted ... source=peer...) and exclude substitution-aborted and upstream lines (verified by test_provenance_counts_completed_peer_substitutions_only in scripts/test_live_overhead.py).
<!-- SECTION:FINAL_SUMMARY:END -->
