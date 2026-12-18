---
id: TASK-417
title: SEC-07 Preserve provider replay protection across shorter refresh and restart
status: Done
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-18T03:46:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. fabric-libp2p/src/floor_store.rs persists the latest assertion via peer-fabric/src/record_store.rs but may lose guard_until. Related TASK-188 and TASK-379.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [x] #2 If confirmed, address the root cause. Persist sequence 1 expiring at 600 then sequence 2 expiring at 60. Restart at 90 and reject replay of sequence 1. Check safe eventual eviction.
- [x] #3 Re-confirm expiry recovery on current HEAD. After the longest observed guard lapses, a restarted provider can serve an existing consumer again. Before then, reject every rollback, including for shorter refreshes and tombstones.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. A shorter refresh allowed replay of sequence 1 after restart. A persisted guard now survives the shorter TTL.

Recovery follow-up at 8168098. GitLab job 21166 published the target after 0.37s. Five queries found the provider but directory admission returned a miss. Provider sequence loading drops expired entries while consumers retain expired sequence guards until a restart or capacity sweep. Re-confirm against current HEAD with an expired same-slot regression before editing production.

Reconfirmed at HEAD 13b8500 before further changes. GitLab 1345 job 21559 failed both the running consumer fresh record at t=600 and provider 40/600 followed by 41/60. Consumer restart regression remained green.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Confirmed overlapping expiry, expiry reclamation, replay and restart, including the two LAN realization scenarios.
<!-- SECTION:NOTES:END -->
