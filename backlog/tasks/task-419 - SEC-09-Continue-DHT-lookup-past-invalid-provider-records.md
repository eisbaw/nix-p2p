---
id: TASK-419
title: SEC-09 Continue DHT lookup past invalid provider records
status: Done
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-18T03:45:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. fabric-libp2p/src/swarm.rs ends GetRecord on the first answer before directory.rs validates it. Check injected and cached junk at provider_value_key. TASK-184 covers corrupt record rejection only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [x] #2 If confirmed, address the root cause. Prove a valid later replica can resolve within budget after an invalid first result. Reject invalid-only responses and bound lookup work.
- [x] #3 Re-confirm SEC-09 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Seed floor 2. A cached signed sequence 1 must not hide a later 3. Preserve lookup deadline and live floor checks.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. Cached junk hid a valid replica. The lookup now continues after malformed or wrongly bound answers. Check superseded but otherwise valid signed replicas against the local replay floor separately.

SEC-09 review at 098afda. Skip superseded signed replicas. swarm.rs accepts the first signed replica before directory.rs checks its sequence against the floor.

Reconfirmed at HEAD 33e9f7a before fixing. GitLab 1349 job 22024. Signed cached 1 masked 3 behind floor 2. Got Miss.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. A stale signed replica below the live sequence floor and a corrupt cached replica both yield to the valid later answer.
<!-- SECTION:NOTES:END -->
